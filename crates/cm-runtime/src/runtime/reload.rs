// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! 对话持有读租约。仅在没有进行中的对话时，工作线程才能换代。
use super::*;
use std::{collections::BTreeSet, path::PathBuf};
use tokio::sync::{OwnedRwLockReadGuard, RwLock as AsyncLock};

#[must_use]
pub struct Conversation(#[allow(dead_code)] OwnedRwLockReadGuard<()>);

#[derive(Clone)]
pub(super) struct Revision {
    pub order: Vec<String>,
    fingerprints: BTreeMap<String, (String, String)>,
    edges: Vec<(String, String)>,
    state: BTreeSet<String>,
    restart: BTreeSet<String>,
    dev: BTreeSet<String>,
}

impl Revision {
    pub fn of(p: &plan::PreparedPlan) -> Self {
        let mut fingerprints = BTreeMap::new();
        for (id, m) in &p.selected {
            fingerprints.insert(
                id.clone(),
                (
                    m.content_sha256.clone(),
                    loader::hash(p.config_bytes.get(id).map_or(&[], Vec::as_slice)),
                ),
            );
        }
        let mut restart: BTreeSet<_> = p
            .selected
            .iter()
            .filter(|(_, m)| m.manifest.reload == crate::manifest::Reload::Restart)
            .map(|(id, _)| id.clone())
            .collect();
        restart.extend(
            p.plan()
                .extensions
                .bindings
                .iter()
                .filter(|b| b.active && matches!(b.point, "security.sandbox" | "security.approval"))
                .map(|b| b.owner.clone()),
        );
        let dev = p
            .selected
            .iter()
            .filter(|(_, m)| m.path.starts_with(p.home.join("dev")))
            .map(|(id, _)| id.clone())
            .collect();
        Self {
            order: p.plan().initialization_order.clone(),
            fingerprints,
            restart,
            dev,
            edges: p.plan().dependency_edges.clone(),
            state: p.state_contracts().keys().cloned().collect(),
        }
    }

    fn restart_reason<'a>(&self, next: &Self, dirty: &'a BTreeSet<String>) -> Option<&'a String> {
        dirty
            .iter()
            .find(|id| self.restart.contains(*id) || next.restart.contains(*id))
    }

    fn changed(&self, next: &Self, pending: bool) -> BTreeSet<String> {
        let mut dirty: BTreeSet<_> = self
            .order
            .iter()
            .chain(&next.order)
            .filter(|id| self.fingerprints.get(*id) != next.fingerprints.get(*id))
            .cloned()
            .collect();
        if pending {
            dirty.extend(self.state.iter().cloned());
        }
        // 服务通过弱引用绑定到提供者，提供者换代时消费者也必须重新绑定。
        loop {
            let count = dirty.len();
            for (dependency, owner) in self.edges.iter().chain(&next.edges) {
                if dirty.contains(dependency) {
                    dirty.insert(owner.clone());
                }
            }
            if dirty.len() == count {
                return dirty;
            }
        }
    }
}

pub(super) struct Lifecycle {
    home: PathBuf,
    options: config::Options,
    pub live: RwLock<Live>,
    pub ui: arc_swap::ArcSwap<crate::ui::Surface>,
    manual: AtomicBool,
    retired: std::sync::atomic::AtomicUsize,
    notice: RwLock<String>,
    pub gate: Arc<AsyncLock<()>>,
}

pub(super) fn preserve_startup(
    old: &plan::Extensions,
    ext: &mut plan::Extensions,
) -> Vec<&'static str> {
    let mut restart = Vec::new();
    for module in crate::modules::MODULES
        .iter()
        .filter(|m| m.timing == crate::modules::Timing::Restart)
    {
        let before = old.disabled.get(module.id);
        if before != ext.disabled.get(module.id) {
            restart.push(module.id);
            ext.disabled.remove(module.id);
            if let Some(owners) = before {
                ext.disabled.insert(module.id.to_owned(), owners.clone());
            }
        }
    }
    restart
}
impl Lifecycle {
    pub fn new(home: &Path, options: &config::Options, live: Live) -> Self {
        Self {
            manual: AtomicBool::new(false),
            retired: Default::default(),
            notice: Default::default(),
            home: home.to_owned(),
            options: options.clone(),
            ui: arc_swap::ArcSwap::from_pointee(live.surface()),
            live: RwLock::new(live),
            gate: Arc::new(AsyncLock::new(())),
        }
    }

    async fn prepare(&self, apply: bool) -> Result<(plan::PreparedPlan, bool), LoadError> {
        let home = self.home.clone();
        let options = self.options.clone();
        WORKERS
            .spawn_blocking(move || {
                profile::validate_environment(&home)?;
                if apply {
                    profile::apply_pending(&home, &options)?;
                } else if let Some(p) = profile::pending_plan(&home, &options)? {
                    validate_load(&p)?;
                    return Ok((p, true));
                }
                let p = plan::build(&home, &options, plan::Source::Latest)?;
                validate_load(&p)?;
                Ok((p, false))
            })
            .await
            .map_err(worker_error)?
    }

    async fn switch(&self) -> Result<(), LoadError> {
        let manual = self.manual.swap(false, Ordering::AcqRel);
        let old = self.live.read().unwrap().clone();
        let inputs = old.inputs.clone();
        let unchanged = WORKERS
            .spawn_blocking(move || {
                !inputs.home.join(".cm-pending.json").exists() && inputs.revalidate_inputs().is_ok()
            })
            .await
            .map_err(worker_error)?;
        if unchanged
            && !old
                .instances
                .values()
                .any(|i| i.closed.load(Ordering::Acquire))
        {
            return Ok(());
        }
        let (plan, pending) = self.prepare(false).await?;
        let next = Revision::of(&plan);
        let mut dirty = old.revision.changed(&next, pending);
        dirty.extend(
            old.instances
                .iter()
                .filter(|(_, i)| i.closed.load(Ordering::Acquire))
                .map(|(id, _)| id.clone()),
        );
        if let Some(id) = old.revision.restart_reason(&next, &dirty) {
            *self.notice.write().unwrap() = format!("{id}: restart required");
            return Ok(());
        }
        if !manual
            && let Some(id) = dirty
                .iter()
                .find(|id| old.revision.dev.contains(*id) || next.dev.contains(*id))
        {
            *self.notice.write().unwrap() = format!("{id}: update available /cm reload");
            return Ok(());
        }
        #[cfg(feature = "shared-host")]
        let (mut next, restored) = self.replace_worker(&old, plan, pending).await?;
        #[cfg(not(feature = "shared-host"))]
        let (mut next, restored) = {
            let mut plan = plan;
            let mut keep = (*old.instances).clone();
            for id in old
                .revision
                .order
                .iter()
                .rev()
                .filter(|id| dirty.contains(*id))
            {
                if let Some(instance) = keep.remove(id) {
                    if !instance.closed.load(Ordering::Acquire) {
                        self.retired.fetch_add(1, Ordering::Relaxed);
                    }
                    let result = instance.retire().await;
                    if old.session.disabled(id) {
                        continue;
                    }
                    result.map_err(|e| {
                        LoadError::new("on_unload", true, &format!("on_unload: {e:?}"))
                            .owner(id, None)
                    })?;
                }
            }
            if pending {
                let expected = plan.plan().sha256();
                plan = self.prepare(true).await?.0;
                if plan.plan().sha256() != expected {
                    return Err(profile::failure("turn-boundary plan changed"));
                }
            }
            (
                Live::build(plan, keep, old.session.clone(), Startup::Host).await?,
                false,
            )
        };
        #[cfg(feature = "shared-host")]
        {
            next.session.retain_panics(&old.session);
            next.extensions = next.session.filter(&next.extensions);
        }
        let ext = Arc::make_mut(&mut next.extensions);
        let restart = preserve_startup(&old.extensions, ext);
        *self.notice.write().unwrap() = if restored {
            "Reload failed; previous checkpoint restored".into()
        } else if restart.is_empty() {
            String::new()
        } else {
            format!("{}: restart required", restart.join(", "))
        };
        self.ui.store(Arc::new(next.surface()));
        *self.live.write().unwrap() = next;
        Ok(())
    }
}

#[cfg(feature = "shared-host")]
impl Lifecycle {
    async fn replace_worker(
        &self,
        old: &Live,
        mut plan: plan::PreparedPlan,
        pending: bool,
    ) -> Result<(Live, bool), LoadError> {
        let before = old.inputs.plan().sha256();
        let expected = plan.plan().sha256();
        let store = crate::store::Store::open(crate::store::OpenOptions {
            home: &self.home,
            config: &self.options,
        })?;
        let change = if pending {
            let change = store.worker_change(&before)?;
            if change.plan().sha256() != expected {
                return Err(profile::failure("pending worker plan changed"));
            }
            Some(change)
        } else {
            None
        };
        // 必须等旧进程退出，交还写租约后再发布新代。旧连接不能复用。
        if let Some(client) = &old.remote {
            client.stop().await?;
        }
        let receipt = if let Some(change) = change {
            Some(change.commit()?)
        } else {
            None
        };
        let result = async {
            if pending {
                plan = self.prepare(false).await?.0;
                if plan.plan().sha256() != expected {
                    return Err(profile::failure("committed worker plan changed"));
                }
            }
            let next = shared::parent(plan).await?;
            if pending && !next.session.status().is_empty() {
                if let Some(client) = &next.remote {
                    client.stop().await?;
                }
                return Err(profile::failure("worker activation incomplete"));
            }
            Ok(next)
        }
        .await;
        match (result, receipt) {
            (Ok(next), _) => Ok((next, false)),
            (Err(error), None) => Err(error),
            (Err(error), Some(receipt)) => {
                let Some(base) = &old.inputs.managed else {
                    return Err(error);
                };
                let Some(failed) = receipt["generation"].as_str() else {
                    return Err(error);
                };
                let Some(checkpoint) = receipt["state_checkpoint"].as_str() else {
                    return Err(error);
                };
                store.restore_worker(failed, &base.generation_id, checkpoint)?;
                let restored = self.prepare(false).await?.0;
                if restored.plan().sha256() != before {
                    return Err(profile::failure("restored worker plan changed"));
                }
                Ok((shared::parent(restored).await?, true))
            }
        }
    }
}

#[cfg(feature = "mod-host-prototype")]
impl Revision {
    fn check_reload(
        &self,
        old: &plan::Extensions,
        plan: &plan::PreparedPlan,
        pending: bool,
    ) -> Result<(), LoadError> {
        validate_load(plan)?;
        let next = Self::of(plan);
        let dirty = self.changed(&next, pending);
        if let Some(id) = self.restart_reason(&next, &dirty) {
            return Err(LoadError::input("restart_required", id, "restart required"));
        }
        let mut extensions = plan.plan().extensions.clone();
        if !preserve_startup(old, &mut extensions).is_empty() {
            return Err(LoadError::input("restart_required", "", "restart required"));
        }
        if !cfg!(feature = "shared-host")
            && !plan
                .plan()
                .mods
                .values()
                .any(|m| m.payload_sha256.is_some())
        {
            return Err(profile::failure("empty worker plan"));
        }
        Ok(())
    }
}

#[cfg(feature = "mod-host-prototype")]
impl plan::PreparedPlan {
    pub(crate) fn check_handoff(&self, next: &Self) -> Result<(), LoadError> {
        validate_load(self)?;
        Revision::of(self).check_reload(&self.plan().extensions, next, true)
    }
}

impl Hub {
    #[cfg(feature = "mod-host-prototype")]
    pub fn check_worker_reload(&self, expected: &str, managed: bool) -> Result<(), LoadError> {
        let live = self.lifecycle.live.read().unwrap().clone();
        if !loader::digest(expected) || managed != live.inputs.managed.is_some() {
            return Err(profile::failure("worker reload scope mismatch"));
        }
        if managed {
            // 父进程持有待提交事务，工作进程只核对仍在使用的基线。
            return live.inputs.revalidate();
        }
        let next = plan::prepare(&self.lifecycle.home)?;
        if next.plan().sha256() != expected {
            return Err(profile::failure("worker reload plan changed"));
        }
        live.revision.check_reload(&live.extensions, &next, false)
    }

    #[cfg(feature = "mod-host-prototype")]
    pub fn worker_ready(&self) -> bool {
        let live = self.lifecycle.live.read().unwrap();
        live.inputs.plan().mods.iter().all(|(id, m)| {
            m.payload_sha256.is_none()
                || (live.instances.contains_key(id) && !live.session.disabled(id))
        })
    }

    pub async fn finish(&self) {
        let _ = self.retire_all().await;
    }

    #[cfg(feature = "mod-host-prototype")]
    pub async fn release_worker(&self) -> Result<(), LoadError> {
        self.retire_all().await
    }

    async fn retire_all(&self) -> Result<(), LoadError> {
        let _gate = self.lifecycle.gate.write().await;
        let live = self.lifecycle.live.read().unwrap().clone();
        let mut result = Ok(());
        #[cfg(feature = "shared-host")]
        if let Some(client) = &live.remote {
            client.stop().await?;
        }
        for id in live.revision.order.iter().rev() {
            if let Some(instance) = live.instances.get(id)
                && let Err(e) = instance.retire().await
            {
                tracing::warn!(?e, "on_unload failed");
                result = Err(LoadError::input("on_unload", id, "worker unload failed"));
            }
        }
        live.session.clean();
        result
    }
    pub fn request_reload(&self) {
        self.lifecycle.manual.store(true, Ordering::Release)
    }
    pub fn retired_count(&self) -> usize {
        self.lifecycle.retired.load(Ordering::Relaxed)
    }
    pub fn lifecycle_status(&self) -> String {
        let mut parts = self.lifecycle.live.read().unwrap().session.status();
        let count = self.retired_count();
        if count != 0 {
            parts.push(format!("{count} old version(s) resident"))
        }
        let note = self.lifecycle.notice.read().unwrap().clone();
        if !note.is_empty() {
            parts.push(note)
        }
        parts.join(" | ")
    }
    /// 同一时刻的多个对话共享当前版本。切换操作即使调用方取消也会完成。
    pub async fn begin_turn(&self) -> Conversation {
        let lifecycle = self.lifecycle.clone();
        let Ok(writer) = lifecycle.gate.clone().try_write_owned() else {
            return Conversation(lifecycle.gate.clone().read_owned().await);
        };
        let lease = WORKERS
            .spawn(async move {
                if let Err(error) = lifecycle.switch().await {
                    *lifecycle.notice.write().unwrap() = format!("Reload failed ({})", error.code);
                    tracing::warn!("CM reload: {error}");
                }
                writer.downgrade()
            })
            .await
            .expect("CM turn worker");
        Conversation(lease)
    }
}
