// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant};

use cm_abi::{Event, Status};
use tokio::sync::{Semaphore, mpsc, oneshot};
use tokio::task::AbortHandle;

use super::native::Callbacks;
use super::{DispatchError, Request, Response, Scope, WORKERS};
use crate::manifest::Contribution;

const MAX_REQUESTS: usize = 1024;

struct Pending {
    event: Event,
    scope: Option<Scope>,
    reply: oneshot::Sender<Response>,
    terminal: oneshot::Sender<bool>,
    deadline: Instant,
    timer: AbortHandle,
    started: bool,
}

struct Job {
    handle: u64,
    event: Event,
    target: String,
    data: Vec<u8>,
    terminal: oneshot::Receiver<bool>,
}

pub(super) type Services = BTreeMap<String, (Weak<Instance>, String)>;

pub(super) struct Instance {
    pub context: crate::crash::Context,
    pub services: Services,
    pub targets: BTreeMap<String, &'static crate::ext::ExtPoint>,
    pub callbacks: OnceLock<Callbacks>,
    pub registration: Mutex<Option<Result<Vec<Contribution>, String>>>,
    pub host_tasks: Mutex<BTreeSet<u64>>,
    pub closed: AtomicBool,
    pub canvas: Option<Arc<crate::ui::Region>>,
    counter: AtomicU64,
    pending: Mutex<BTreeMap<u64, Pending>>,
    queue: mpsc::Sender<Job>,
    gate: Semaphore,
    parallelism: u32,
    state: Mutex<Option<Arc<crate::state::Guard>>>,
    state_dir: Option<std::path::PathBuf>,
}

impl Instance {
    pub fn new(
        context: crate::crash::Context,
        declarations: &[Contribution],
        reentrant: bool,
        state: Option<Arc<crate::state::Guard>>,
        services: Services,
        state_dir: Option<&std::path::Path>,
    ) -> Arc<Self> {
        let (queue, mut receiver) = mpsc::channel(MAX_REQUESTS);
        let canvas = declarations
            .iter()
            .find(|c| crate::ext::point(&c.kind).event == Event::Canvas)
            .map(|c| (c, crate::ui::Region::new(&context.id)));
        let instance = Arc::new(Self {
            canvas: canvas.as_ref().map(|(_, (region, _))| region.clone()),
            context,
            services,
            targets: declarations
                .iter()
                .map(|c| (c.id.clone(), crate::ext::point(&c.kind)))
                .collect(),
            callbacks: OnceLock::new(),
            registration: Mutex::new(None),
            host_tasks: Mutex::new(BTreeSet::new()),
            closed: AtomicBool::new(false),
            counter: AtomicU64::new(1),
            pending: Mutex::new(BTreeMap::new()),
            queue,
            gate: Semaphore::new(if reentrant { 4 } else { 1 }),
            parallelism: if reentrant { 4 } else { 1 },
            state: Mutex::new(state),
            state_dir: state_dir.map(ToOwned::to_owned),
        });
        if let Some((entry, (_, mut events))) = canvas {
            let target = format!("{}/{}", instance.context.id, entry.id);
            let weak = Arc::downgrade(&instance);
            WORKERS.spawn(async move {
                while let Some(event) = events.recv().await {
                    let Some(instance) = weak.upgrade() else {
                        break;
                    };
                    let Some(columns) = instance.canvas.as_ref().and_then(|r| r.width()) else {
                        continue;
                    };
                    let body = match event {
                        crate::ui::Input::Resize => {
                            serde_json::json!({"event":"resize","columns":columns,"rows":1})
                        }
                        crate::ui::Input::Key(key) => {
                            serde_json::json!({"event":"key","key":key,"columns":columns,"rows":1})
                        }
                    };
                    if let Ok(request) = instance.submit(
                        None,
                        Event::Canvas,
                        target.clone(),
                        body.to_string().into_bytes(),
                        Duration::from_secs(30),
                    ) {
                        drop(instance);
                        let _ = request.await;
                    }
                }
            });
        }
        let weak = Arc::downgrade(&instance);
        WORKERS.spawn(async move {
            while let Some(job) = receiver.recv().await {
                let Some(instance) = weak.upgrade() else {
                    break;
                };
                if reentrant {
                    WORKERS.spawn(instance.process(job));
                } else {
                    instance.process(job).await;
                }
            }
        });
        instance
    }

    pub fn panic(&self) {
        self.context.panic();
        self.closed.store(true, Ordering::Release);
        self.cancel_closed();
    }

    pub fn has_load(&self) -> bool {
        self.callbacks
            .get()
            .is_some_and(|table| table.on_load.is_some())
    }

    pub async fn lifecycle(self: &Arc<Self>, event: Event) -> Result<(), DispatchError> {
        self.submit(
            None,
            event,
            String::new(),
            Vec::new(),
            Duration::from_secs(30),
        )?
        .await
        .map(|_| ())
    }

    pub fn submit(
        self: &Arc<Self>,
        scope: Option<Scope>,
        event: Event,
        target: String,
        data: Vec<u8>,
        timeout: Duration,
    ) -> Result<Request, DispatchError> {
        let deadline = Instant::now()
            .checked_add(timeout)
            .ok_or(DispatchError::Timeout)?;
        let mut pending = self.pending.lock().unwrap();
        if (event != Event::Unload && self.closed.load(Ordering::Acquire))
            || scope.as_ref().is_some_and(Scope::closed)
        {
            return Err(DispatchError::Cancelled);
        }
        if pending.len() >= MAX_REQUESTS || data.len() > crate::loader::MAX_RESOURCE as usize {
            return Err(DispatchError::Busy);
        }
        let permit = self.queue.try_reserve().map_err(|_| DispatchError::Busy)?;
        let handle = self
            .counter
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
            .map_err(|_| DispatchError::Busy)?;
        let (reply, receive) = oneshot::channel();
        let (terminal, done) = oneshot::channel();
        let weak = Arc::downgrade(self);
        let timer = WORKERS
            .spawn(async move {
                tokio::time::sleep_until(deadline.into()).await;
                if let Some(instance) = weak.upgrade() {
                    instance.finish(handle, Err(DispatchError::Timeout));
                }
            })
            .abort_handle();
        pending.insert(
            handle,
            Pending {
                event,
                scope,
                reply,
                terminal,
                deadline,
                timer,
                started: false,
            },
        );
        permit.send(Job {
            handle,
            event,
            target,
            data,
            terminal: done,
        });
        Ok(Request {
            instance: Arc::downgrade(self),
            handle,
            reply: receive,
        })
    }

    pub fn finish(&self, handle: u64, mut result: Response) -> bool {
        let Some(pending) = self.pending.lock().unwrap().remove(&handle) else {
            return false;
        };
        pending.timer.abort();
        if pending.scope.as_ref().is_some_and(Scope::closed) {
            result = Err(DispatchError::Cancelled);
        } else if Instant::now() >= pending.deadline {
            result = Err(DispatchError::Timeout);
        }
        let cancel = matches!(
            result,
            Err(DispatchError::Cancelled | DispatchError::Timeout)
        );
        let _ = pending.reply.send(result);
        let _ = pending.terminal.send(pending.started && cancel);
        true
    }

    pub fn cancel_closed(&self) {
        let handles: Vec<_> = self
            .pending
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, request)| {
                self.closed.load(Ordering::Acquire)
                    || request.scope.as_ref().is_some_and(Scope::closed)
            })
            .map(|(&handle, _)| handle)
            .collect();
        for handle in handles {
            self.finish(handle, Err(DispatchError::Cancelled));
        }
    }

    /// 先停止接单，等所有已进入原生代码的回调退出，再传递写租约。
    pub async fn retire(self: &Arc<Self>) -> Result<(), DispatchError> {
        if self.closed.swap(true, Ordering::AcqRel) {
            return Ok(());
        }
        self.cancel_closed();
        let drain = || async {
            let _all = self
                .gate
                .acquire_many(self.parallelism)
                .await
                .expect("instance gate");
        };
        drain().await;
        let result = if self
            .callbacks
            .get()
            .is_some_and(|table| table.on_unload.is_some())
        {
            self.lifecycle(Event::Unload).await
        } else {
            Ok(())
        };
        drain().await;
        self.state.lock().unwrap().take();
        result
    }

    pub fn shutdown(self: &Arc<Self>) {
        if self.closed.swap(true, Ordering::AcqRel) {
            return;
        }
        self.cancel_closed();
        if self
            .callbacks
            .get()
            .is_some_and(|table| table.on_unload.is_some())
        {
            let instance = self.clone();
            WORKERS.spawn(async move {
                if let Err(error) = instance.lifecycle(Event::Unload).await {
                    tracing::warn!(?error, "on_unload failed");
                }
            });
        }
    }

    async fn process(self: Arc<Self>, job: Job) {
        let Job {
            handle,
            event,
            target,
            data,
            terminal,
        } = job;
        self.invoke(event, handle, Status::Ok, target, data).await;
        if terminal.await == Ok(true) {
            self.invoke(
                Event::Cancel,
                handle,
                Status::Cancelled,
                String::new(),
                Vec::new(),
            )
            .await;
        }
    }

    async fn invoke(
        self: &Arc<Self>,
        event: Event,
        handle: u64,
        status: Status,
        target: String,
        data: Vec<u8>,
    ) {
        let _permit = self.gate.acquire().await.expect("instance gate stays open");
        let instance = self.clone();
        let invocation = WORKERS.spawn_blocking(move || {
            if !matches!(event, Event::Cancel | Event::Complete) {
                let mut pending = instance.pending.lock().unwrap();
                let Some(request) = pending.get_mut(&handle) else {
                    return;
                };
                if request.scope.as_ref().is_some_and(Scope::closed)
                    || Instant::now() >= request.deadline
                {
                    drop(pending);
                    instance.finish(handle, Err(DispatchError::Timeout));
                    return;
                }
                request.started = true;
            } else if instance.closed.load(Ordering::Acquire)
                && !(event == Event::Complete && instance.unloading(handle))
            {
                return;
            }
            let name = match event {
                Event::Load => "on_load".to_owned(),
                Event::Unload => "on_unload".to_owned(),
                Event::Cancel => "cancel".to_owned(),
                Event::Complete => "complete".to_owned(),
                _ => instance
                    .targets
                    .get(target.rsplit('/').next().unwrap_or_default())
                    .map_or_else(|| "dispatch".to_owned(), |p| format!("{} ({target})", p.id)),
            };
            instance.context.call(&name, || {
                instance
                    .callbacks
                    .get()
                    .expect("initialized instance")
                    .call(event, handle, status, &target, &data)
            });
        });
        if invocation.await.is_err() && !matches!(event, Event::Cancel | Event::Complete) {
            self.finish(handle, Err(DispatchError::InvalidReply));
        }
    }

    /// 后台回调与定时回调和普通 dispatch 共用并发限制。
    pub fn schedule(self: &Arc<Self>, handle: u64, delay: Duration, status: Status, data: Vec<u8>) {
        self.respond(handle, async move {
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
            }
            (status, data)
        })
    }

    fn unloading(&self, handle: u64) -> bool {
        self.pending
            .lock()
            .unwrap()
            .get(&handle)
            .is_some_and(|p| p.started && p.event == Event::Unload)
    }

    pub fn write_state(self: &Arc<Self>, handle: u64, name: String, bytes: Vec<u8>) {
        let dir = self.state_dir.clone();
        let lease = self.state.lock().unwrap().clone();
        self.respond_inner(handle, true, async move {
            let Some(lease) = lease else {
                return (Status::Unavailable, vec![]);
            };
            let Some(dir) = dir else {
                return (Status::Unavailable, vec![]);
            };
            let result = WORKERS
                .spawn_blocking(move || {
                    lease.revalidate()?;
                    crate::state::write_atomic(&dir, &name, &bytes)
                })
                .await;
            let status = if matches!(result, Ok(Ok(()))) {
                Status::Ok
            } else {
                Status::Failed
            };
            (status, vec![])
        })
    }

    pub fn respond(
        self: &Arc<Self>,
        handle: u64,
        job: impl Future<Output = (Status, Vec<u8>)> + Send + 'static,
    ) {
        self.respond_inner(handle, false, job)
    }
    fn respond_inner(
        self: &Arc<Self>,
        handle: u64,
        state_write: bool,
        job: impl Future<Output = (Status, Vec<u8>)> + Send + 'static,
    ) {
        let mut tasks = self.host_tasks.lock().unwrap();
        if (self.closed.load(Ordering::Acquire) && !(state_write && self.unloading(handle)))
            || tasks.len() >= MAX_REQUESTS
            || !tasks.insert(handle)
        {
            return;
        }
        let weak: Weak<Self> = Arc::downgrade(self);
        WORKERS.spawn(async move {
            let (status, data) = job.await;
            if let Some(instance) = weak.upgrade() {
                instance.host_tasks.lock().unwrap().remove(&handle);
                instance
                    .invoke(Event::Complete, handle, status, String::new(), data)
                    .await;
            }
        });
    }
}
