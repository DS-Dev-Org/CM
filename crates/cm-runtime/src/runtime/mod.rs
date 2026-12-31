// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! 实例、Thread、Turn 和 Request 共用一套调度与取消机制。
mod native;
#[cfg(feature = "shared-host")]
#[path = "../bin/cm-mod-host/protocol.rs"]
#[doc(hidden)]
pub mod protocol;
#[cfg(feature = "mod-host-prototype")]
mod ready;
mod reload;
#[cfg(feature = "shared-host")]
mod shared;
#[cfg(feature = "shared-host")]
#[path = "../bin/cm-mod-host/wire.rs"]
#[doc(hidden)]
pub mod wire;
pub use reload::Conversation;
#[cfg(feature = "shared-host")]
pub(crate) use shared::push_row;
#[cfg(feature = "shared-host")]
pub use shared::{VERSION as SHARED_VERSION, serve_shared};
mod worker;

use std::collections::BTreeMap;
use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, RwLock, Weak};
use std::task::{Context, Poll};
use std::time::Duration;

use cm_abi::{Event, Status};
use tokio::runtime::{Builder, Runtime};
use tokio::sync::oneshot;

use crate::{LoadError, config, fs::Directory, loader, mod_lock, plan, profile, state};
use worker::Instance;

const BLOCKING_THREADS: usize = 4;

enum Startup {
    Host,
    #[cfg(feature = "mod-host-prototype")]
    Worker(Vec<(String, String)>),
}

static WORKERS: LazyLock<Runtime> = LazyLock::new(|| {
    Builder::new_multi_thread()
        .worker_threads(2)
        .max_blocking_threads(BLOCKING_THREADS)
        .thread_name("cm-worker")
        .enable_time()
        .build()
        .expect("create CM worker pool")
});

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DispatchError {
    Cancelled,
    Timeout,
    Busy,
    UnknownTarget,
    InvalidReply,
    Mod(Status),
}

#[cfg(feature = "mod-host-prototype")]
pub struct WorkerTimer {
    pub owner: String,
    pub handle: u64,
    pub millis: u64,
    pub complete: oneshot::Sender<()>,
}

#[cfg(feature = "mod-host-prototype")]
static TIMERS: std::sync::OnceLock<tokio::sync::mpsc::Sender<WorkerTimer>> =
    std::sync::OnceLock::new();

/// 仅独立工作进程调用。普通 Hub 沿用原有本地计时器。
#[cfg(feature = "mod-host-prototype")]
pub fn worker_timers() -> tokio::sync::mpsc::Receiver<WorkerTimer> {
    let (tx, rx) = tokio::sync::mpsc::channel(32);
    assert!(TIMERS.set(tx).is_ok());
    rx
}

pub type Response = Result<Vec<u8>, DispatchError>;

/// 一次请求的异步结果。丢弃接收端会取消仍在进行的请求。
pub struct Request {
    target: Target,
    handle: u64,
    reply: oneshot::Receiver<Response>,
}

enum Target {
    Local(Weak<Instance>),
    #[cfg(feature = "shared-host")]
    Remote(Weak<shared::Client>),
}

impl Request {
    pub fn cancel(&self) {
        match &self.target {
            Target::Local(weak) => {
                if let Some(instance) = weak.upgrade() {
                    instance.finish(self.handle, Err(DispatchError::Cancelled));
                }
            }
            #[cfg(feature = "shared-host")]
            Target::Remote(weak) => {
                if let Some(client) = weak.upgrade() {
                    client.cancel(self.handle, DispatchError::Cancelled);
                }
            }
        }
    }
}

impl Future for Request {
    type Output = Response;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Response> {
        Pin::new(&mut self.reply)
            .poll(cx)
            .map(|reply| reply.unwrap_or(Err(DispatchError::Cancelled)))
    }
}

impl Drop for Request {
    fn drop(&mut self) {
        self.cancel();
    }
}

type Instances = BTreeMap<String, Arc<Instance>>;

/// 创建供 .cmod 本地加载使用的私有目录。
pub fn create_home(home: &Path) -> Result<(), LoadError> {
    let private = |err: String| LoadError::input("private_directory", "", &err);
    Directory::create_home(home)
        .map_err(private)?
        .child("mods")
        .map_err(private)?;
    Ok(())
}

pub struct Hub {
    lifecycle: Arc<reload::Lifecycle>,
}

#[derive(Clone)]
struct Live {
    #[cfg(feature = "shared-host")]
    remote: Option<Arc<shared::Client>>,
    session: Arc<crate::crash::Session>,
    revision: reload::Revision,
    inputs: Arc<plan::PreparedPlan>,
    choices: Option<Arc<plan::Choices>>,
    extensions: Arc<plan::Extensions>,
    instances: Arc<Instances>,
}

#[derive(Clone)]
struct Scope {
    #[cfg(feature = "shared-host")]
    id: u64,
    thread: Arc<AtomicBool>,
    turn: Arc<AtomicBool>,
}

impl Scope {
    fn closed(&self) -> bool {
        self.thread.load(Ordering::Acquire) || self.turn.load(Ordering::Acquire)
    }
}

pub struct Thread {
    #[cfg(feature = "shared-host")]
    remote: Weak<shared::Client>,
    session: Arc<crate::crash::Session>,
    extensions: Arc<plan::Extensions>,
    instances: Weak<Instances>,
    closed: Arc<AtomicBool>,
}

pub struct Turn {
    #[cfg(feature = "shared-host")]
    remote: Weak<shared::Client>,
    session: Arc<crate::crash::Session>,
    extensions: Arc<plan::Extensions>,
    instances: Weak<Instances>,
    scope: Scope,
}

fn cancel_scope(instances: &Weak<Instances>, closed: &AtomicBool) {
    if !closed.swap(true, Ordering::AcqRel)
        && let Some(instances) = instances.upgrade()
    {
        for instance in instances.values() {
            instance.cancel_closed();
        }
    }
}

impl Thread {
    pub fn turn(&self) -> Turn {
        Turn {
            #[cfg(feature = "shared-host")]
            remote: self.remote.clone(),
            session: self.session.clone(),
            extensions: self.extensions.clone(),
            instances: self.instances.clone(),
            scope: Scope {
                #[cfg(feature = "shared-host")]
                id: shared::next_turn(),
                thread: self.closed.clone(),
                turn: Arc::new(AtomicBool::new(false)),
            },
        }
    }

    pub fn cancel(&self) {
        cancel_scope(&self.instances, &self.closed);
        #[cfg(feature = "shared-host")]
        if let Some(client) = self.remote.upgrade() {
            client.cancel_closed();
        }
    }
}

impl Drop for Thread {
    fn drop(&mut self) {
        self.cancel();
    }
}

impl Turn {
    pub(crate) fn disabled(&self, owner: &str) -> bool {
        self.session.disabled(owner)
    }
    pub(crate) fn extensions(&self) -> &plan::Extensions {
        &self.extensions
    }
    pub async fn invoke<T: serde::de::DeserializeOwned>(
        &self,
        b: &plan::Binding,
        data: serde_json::Value,
    ) -> Result<T, String> {
        let map = |e: DispatchError| format!("{}: {} failed: {e:?}", b.owner, b.point);
        let reply = self
            .dispatch(
                &b.owner,
                &b.contribution.id,
                data.to_string().into_bytes(),
                Duration::from_secs(30),
            )
            .map_err(map)?
            .await
            .map_err(map)?;
        serde_json::from_slice(&reply)
            .map_err(|_| format!("{}: invalid {} response", b.owner, b.point))
    }
    /// 将请求送到已声明的贡献。调用方可以继续处理输入，在需要结果时再 await。
    pub fn dispatch(
        &self,
        owner: &str,
        contribution: &str,
        data: Vec<u8>,
        timeout: Duration,
    ) -> Result<Request, DispatchError> {
        if !self.extensions.active(owner, contribution) {
            return Err(DispatchError::UnknownTarget);
        }
        #[cfg(feature = "shared-host")]
        if let Some(client) = self.remote.upgrade() {
            return client.submit(
                self.scope.clone(),
                owner,
                contribution,
                "call",
                data,
                timeout,
            );
        }
        let instances = self.instances.upgrade().ok_or(DispatchError::Cancelled)?;
        let instance = instances.get(owner).ok_or(DispatchError::UnknownTarget)?;
        let point = instance
            .targets
            .get(contribution)
            .ok_or(DispatchError::UnknownTarget)?;
        instance.submit(
            Some(self.scope.clone()),
            point.event,
            format!("{owner}/{contribution}"),
            data,
            timeout,
        )
    }

    pub fn cancel(&self) {
        cancel_scope(&self.instances, &self.scope.turn);
        #[cfg(feature = "shared-host")]
        if let Some(client) = self.remote.upgrade() {
            client.cancel_closed();
        }
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        self.cancel();
    }
}

impl Hub {
    /// 先完成整组静态检查，然后在 worker 上装载实例。
    pub async fn load(home: &Path, options: &config::Options) -> Result<Self, LoadError> {
        Self::initialize(home, options, false).await
    }

    /// 正式接线必须启用 shared-host。未编入父进程通道时不能降级到本地入口。
    #[cfg(feature = "shared-host")]
    pub async fn start_shared(home: &Path, options: &config::Options) -> Result<Self, LoadError> {
        if crate::package::in_worker() {
            return Err(profile::failure("nested worker launch"));
        }
        Self::start(home, options).await
    }

    pub async fn start(home: &Path, options: &config::Options) -> Result<Self, LoadError> {
        Self::initialize(home, options, true).await
    }
    async fn initialize(
        home: &Path,
        options: &config::Options,
        startup: bool,
    ) -> Result<Self, LoadError> {
        crate::init_logging()?;
        let root = home.to_path_buf();
        let opts = options.clone();
        let prepared = WORKERS
            .spawn_blocking(move || {
                profile::validate_environment(&root)?;
                if std::env::var_os("CM_MANAGED_GENERATION").is_none() {
                    profile::apply_pending(&root, &opts)?;
                }
                let prepared = plan::build(
                    &root,
                    &opts,
                    if startup {
                        plan::Source::Startup
                    } else {
                        plan::Source::Load
                    },
                )?;
                validate_load(&prepared)?;
                Ok::<_, LoadError>(prepared)
            })
            .await
            .map_err(worker_error)??;
        Self::activate(home, options, prepared, Startup::Host).await
    }

    /// 只加载与父进程计划完全一致的快照。后续重验和原生入口共用正常路径。
    #[cfg(feature = "mod-host-prototype")]
    pub async fn load_worker(
        home: &Path,
        generation: &str,
    ) -> Result<(Self, plan::RuntimePlan), LoadError> {
        if !crate::package::in_worker() {
            return Err(profile::failure("worker package is not bound"));
        }
        crate::init_logging()?;
        profile::validate_environment(home)?;
        let prepared = plan::prepare(home)?;
        if prepared.plan().sha256() != generation
            || !prepared
                .plan()
                .mods
                .values()
                .any(|m| m.payload_sha256.is_some())
        {
            return Err(LoadError::input(
                "worker_plan",
                "",
                "stale or empty worker plan",
            ));
        }
        validate_load(&prepared)?;
        let snapshot = prepared.plan().clone();
        let startup = Startup::Worker(snapshot.dependency_edges.clone());
        let hub = Self::activate(home, &config::Options::default(), prepared, startup).await?;
        Ok((hub, snapshot))
    }

    async fn activate(
        home: &Path,
        options: &config::Options,
        prepared: plan::PreparedPlan,
        startup: Startup,
    ) -> Result<Self, LoadError> {
        let live = Live::build(prepared, BTreeMap::new(), Arc::default(), startup).await?;
        Ok(Self {
            lifecycle: Arc::new(reload::Lifecycle::new(home, options, live)),
        })
    }

    pub fn extensions(&self) -> Arc<plan::Extensions> {
        let live = self.lifecycle.live.read().unwrap();
        live.session.filter(&live.extensions)
    }

    pub fn ui(&self) -> arc_swap::Guard<Arc<crate::ui::Surface>> {
        self.lifecycle.ui.load()
    }

    /// 独占项的选择可在步骤边界更新。实例仅在整轮之间切换。
    pub async fn refresh(&self) -> Result<(), String> {
        let _guard = self.lifecycle.gate.read().await;
        let Some(choices) = self.lifecycle.live.read().unwrap().choices.clone() else {
            return Ok(());
        };
        let mut next = WORKERS
            .spawn_blocking(move || choices.read())
            .await
            .map_err(|e| e.to_string())??;
        let mut live = self.lifecycle.live.write().unwrap();
        reload::preserve_startup(&live.extensions, &mut next);
        live.extensions = Arc::new(next);
        self.lifecycle.ui.store(Arc::new(live.surface()));
        Ok(())
    }

    pub fn thread(&self) -> Thread {
        let live = self.lifecycle.live.read().unwrap();
        Thread {
            #[cfg(feature = "shared-host")]
            remote: live.remote.as_ref().map(Arc::downgrade).unwrap_or_default(),
            session: live.session.clone(),
            extensions: live.session.filter(&live.extensions),
            instances: Arc::downgrade(&live.instances),
            closed: Arc::new(AtomicBool::new(false)),
        }
    }
}

impl Live {
    fn surface(&self) -> crate::ui::Surface {
        let ext = self.session.filter(&self.extensions);
        let mut ui = crate::ui::Surface::from_extensions(&ext);
        let region = |point: &str| {
            let b = ext.at(point, point).next()?;
            #[cfg(feature = "shared-host")]
            if let Some(client) = &self.remote {
                return client.regions.get(&b.owner).cloned();
            }
            self.instances.get(&b.owner)?.canvas.clone()
        };
        ui.right = region("ui.slot.statusbar.right");
        ui.replacement = region("ui.statusbar.replace");
        ui
    }

    async fn build(
        prepared: plan::PreparedPlan,
        mut instances: Instances,
        session: Arc<crate::crash::Session>,
        startup: Startup,
    ) -> Result<Self, LoadError> {
        #[cfg(feature = "shared-host")]
        if matches!(startup, Startup::Host) {
            return shared::parent(prepared).await;
        }
        let guard = session.clone();
        let existing: std::collections::BTreeSet<_> = instances.keys().cloned().collect();
        let (mut prepared, state) = WORKERS
            .spawn_blocking(move || {
                prepared.revalidate()?;
                if !prepared.selected.is_empty() || prepared.home.join("crash").exists() {
                    guard.prepare(&prepared.home, &prepared.plan().initialization_order)?;
                }
                let load: Vec<_> = prepared
                    .plan()
                    .initialization_order
                    .iter()
                    .filter(|id| !existing.contains(*id) && !guard.disabled(id))
                    .cloned()
                    .collect();
                #[cfg(windows)]
                if load
                    .iter()
                    .any(|id| prepared.plan().mods[id].payload_sha256.is_some())
                {
                    loader::dl::prepare_snapshots(&prepared.home)
                        .map_err(|err| LoadError::input("private_directory", "", &err))?;
                }
                let state = state::acquire_runtime(
                    &prepared.home,
                    prepared.managed.as_ref(),
                    prepared.state_contracts(),
                    &load,
                )?
                .map(Arc::new);
                Ok::<_, LoadError>((prepared, state))
            })
            .await
            .map_err(worker_error)??;
        let generation = prepared
            .managed
            .as_ref()
            .map_or_else(|| prepared.plan().sha256(), |s| s.generation_id.clone());
        let revision = reload::Revision::of(&prepared);
        let choices = plan::Choices::new(&prepared)?.map(Arc::new);
        let extensions = Arc::new(prepared.plan().extensions.clone());
        let order = prepared.plan().initialization_order.clone();
        let initialize = |id: String, instances: &Instances| {
            let candidate = prepared.selected.remove(&id).expect("selected mod");
            let path = candidate.manifest.binary.as_ref()?.path.clone();
            let state_dir = match (
                &state,
                prepared
                    .managed
                    .as_ref()
                    .and_then(|snapshot| snapshot.generation.state.as_ref()),
            ) {
                (Some(lease), Some(view)) if prepared.state_contracts().contains_key(&id) => {
                    lease.state_dir(view, &id)
                }
                _ => Ok(None),
            };
            let config = prepared.config_bytes.remove(&id).unwrap_or_default();
            let home = prepared.home.clone();
            let lease = state.clone();
            let services = extensions
                .bindings
                .iter()
                .filter(|b| {
                    b.active
                        && b.point == "service"
                        && candidate
                            .manifest
                            .dependencies
                            .iter()
                            .any(|dep| dep.id == b.owner)
                })
                .filter_map(|b| {
                    let provider = instances.get(&b.owner)?;
                    Some((
                        b.resource().to_owned(),
                        (
                            Arc::downgrade(provider),
                            format!("{}/{}", b.owner, b.contribution.id),
                        ),
                    ))
                })
                .collect();
            let context = crate::crash::Context {
                session: session.clone(),
                id: id.clone(),
                generation: generation.clone(),
                range: (0, 0),
            };
            let session = session.clone();
            let started = !instances.is_empty();
            Some(async move {
                tracing::debug!(owner = %id, "Initializing native mod");
                let package = candidate.path.clone();
                let root = home.clone();
                let state_dir = state_dir?;
                let lease = state_dir.as_ref().and(lease);
                let instance = WORKERS
                    .spawn_blocking(move || {
                        native::initialize(
                            context,
                            &home,
                            candidate,
                            &config,
                            state_dir.as_deref(),
                            lease,
                            services,
                        )
                    })
                    .await
                    .map_err(worker_error)?
                    .map_err(|mut err| {
                        err.resource = Some(path);
                        err.already_native_executed |= started;
                        err.at(&root, &package)
                    });
                if session.disabled(&id) {
                    return Ok(None);
                }
                let instance = instance?;
                if instance.has_load() {
                    let result = instance.lifecycle(Event::Load).await;
                    if session.disabled(&id) {
                        return Ok(None);
                    }
                    result.map_err(|error| {
                        LoadError::new("on_load", true, &format!("on_load: {error:?}"))
                            .owner(&id, None)
                            .at(&root, &package)
                    })?;
                }
                Ok::<_, LoadError>(Some(instance))
            })
        };
        match startup {
            #[cfg(feature = "shared-host")]
            Startup::Host => unreachable!(),
            #[cfg(not(feature = "shared-host"))]
            Startup::Host => {
                let mut initialize = initialize;
                for id in order {
                    if instances.contains_key(&id) || session.disabled(&id) {
                        continue;
                    }
                    if let Some(work) = initialize(id.clone(), &instances)
                        && let Some(instance) = work.await?
                    {
                        instances.insert(id, instance);
                    }
                }
            }
            #[cfg(feature = "mod-host-prototype")]
            Startup::Worker(edges) => {
                ready::activate(order, edges, &session, &mut instances, initialize).await?;
            }
        }
        prepared.selected.clear();
        Ok(Live {
            #[cfg(feature = "shared-host")]
            remote: None,
            session,
            choices,
            extensions,
            instances: Arc::new(instances),
            revision,
            inputs: Arc::new(prepared),
        })
    }
}

fn worker_error(error: tokio::task::JoinError) -> LoadError {
    LoadError::new("runtime", false, &error.to_string())
}

fn validate_load(prepared: &plan::PreparedPlan) -> Result<(), LoadError> {
    if !prepared.selected.is_empty() {
        let private = |err: String| LoadError::input("private_directory", "", &err);
        Directory::open(&prepared.home).map_err(private)?;
        if prepared.managed.is_none() {
            for dir in ["mods", "dev"] {
                let path = prepared.home.join(dir);
                if prepared
                    .selected
                    .values()
                    .any(|m| m.path.starts_with(&path))
                {
                    Directory::open(&path).map_err(private)?;
                }
            }
        } else {
            for module in prepared.selected.values() {
                Directory::open(&profile::object_path(
                    &prepared.home,
                    &module.content_sha256,
                ))
                .map_err(private)?;
            }
        }
        for (id, module) in &prepared.selected {
            if module.manifest.format_version != crate::manifest::FORMAT {
                return Err(LoadError::input(
                    "abi",
                    id,
                    "mod.toml: native loading requires format 4 and cm_api",
                )
                .at(&prepared.home, &module.path));
            }
        }
    }
    if let Some(snapshot) = &prepared.managed {
        if prepared
            .baseline_lock
            .clone()
            .unwrap_or_else(|| loader::hash(&mod_lock::canonical(prepared.plan())))
            != snapshot.generation.lock_sha256
        {
            return Err(LoadError::input(
                "mod_lock",
                "",
                "managed generation lock is stale",
            ));
        }
    } else if mod_lock::present(&prepared.home)? {
        mod_lock::check(&prepared.home, prepared.plan())?;
    }
    prepared.revalidate()
}

impl Drop for reload::Lifecycle {
    fn drop(&mut self) {
        let live = self.live.get_mut().unwrap();
        for id in live.revision.order.iter().rev() {
            if let Some(instance) = live.instances.get(id) {
                instance.shutdown();
            }
        }
    }
}
