// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! 每个 Hub 一条有界请求队列。阻塞管道仅由独立读写线程持有。
use super::*;
use std::process::{Child, ChildStdin, ChildStdout};
use std::time::Instant;

struct Process(Child);
impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct Pending {
    header: Header,
    scope: Scope,
    reply: oneshot::Sender<Response>,
    timer: tokio::task::AbortHandle,
}

struct State {
    queue: Option<mpsc::SyncSender<(Command, Vec<u8>)>>,
    pending: BTreeMap<u64, Pending>,
    counter: u64,
}

pub(in crate::runtime) struct Client {
    channel: Channel,
    state: Mutex<State>,
    process: Mutex<Option<Process>>,
    session: Arc<crate::crash::Session>,
    pub(in crate::runtime) regions: BTreeMap<String, Arc<crate::ui::Region>>,
}

pub(in crate::runtime) async fn parent(prepared: plan::PreparedPlan) -> Result<Live, LoadError> {
    WORKERS
        .spawn_blocking(move || {
            prepared.revalidate()?;
            let session = Arc::default();
            let remote = if prepared
                .plan()
                .mods
                .values()
                .any(|m| m.payload_sha256.is_some())
            {
                Some(Client::connect(&prepared, &session)?)
            } else {
                None
            };
            let revision = reload::Revision::of(&prepared);
            let extensions = session.filter(&Arc::new(prepared.plan().extensions.clone()));
            let choices = plan::Choices::new(&prepared)?.map(Arc::new);
            let mut prepared = prepared;
            prepared.selected.clear();
            prepared.config_bytes.clear();
            Ok(Live {
                inputs: Arc::new(prepared),
                remote,
                revision,
                choices,
                extensions,
                session,
                instances: Arc::default(),
            })
        })
        .await
        .map_err(worker_error)?
}

fn handshake(
    mut input: ChildStdin,
    mut output: ChildStdout,
    mut hello: Vec<u8>,
    open: Open,
    options: config::Options,
    worker: u32,
    handoff: Option<handoff::Handoff>,
) -> io::Result<(ChildStdin, ChildStdout, Vec<u8>)> {
    hello[3] = VERSION;
    input.write_all(&hello)?;
    input.write_all(&open.session)?;
    wire::write(&mut input, &open)?;
    let bytes = serde_json::to_vec(&options)?;
    write_frame(&mut input, &bytes.len(), &bytes)?;
    if let Some(fields) = handoff {
        fields.send(&mut input, &mut output)?;
    }
    let (session, pid, size): ([u8; 16], u32, u64) =
        wire::read(&mut output)?.ok_or_else(invalid)?;
    if (session, pid) != (open.session, worker) {
        return Err(invalid());
    }
    let mask = wire::body(&mut output, size)?;
    Ok((input, output, mask))
}

impl Hub {
    /// 当前实例的工作进程，空计划和纯数据计划没有工作进程。
    pub fn worker_pid(&self) -> Option<u32> {
        let live = self.lifecycle.live.read().unwrap();
        let client = live.remote.as_ref()?;
        client.process.lock().unwrap().as_ref().map(|p| p.0.id())
    }
}

impl Client {
    fn connect(
        prepared: &plan::PreparedPlan,
        session: &Arc<crate::crash::Session>,
    ) -> Result<Arc<Self>, LoadError> {
        let plan = prepared.plan();
        let host = crate::package::managed_identity()?;
        if prepared.managed.as_ref().is_some_and(|s| s.host != host) {
            return Err(lost());
        }
        let package = protocol::Package::read(Some((&plan.host, &host.inventory_sha256)))
            .map_err(|_| lost())?;
        let mut command = crate::fs::worker_command(&package.worker).map_err(|_| lost())?;
        if let Some(s) = &prepared.managed {
            command
                .env("CM_MANAGED_HOME", &prepared.home)
                .env("CM_MANAGED_GENERATION", &s.generation_id);
        }
        let mut id = [0; 16];
        loader::random_bytes(&mut id).map_err(|_| lost())?;
        let generation = generation(prepared, &id);
        let open = Open {
            session: id,
            generation: generation.clone(),
            home: prepared.home.clone(),
        };
        let mut process = Process(command.spawn().map_err(|_| lost())?);
        let worker = process.0.id();
        let input = process.0.stdin.take().ok_or_else(lost)?;
        let output = process.0.stdout.take().ok_or_else(lost)?;
        let options = prepared.overrides.clone();
        let fields = handoff::Handoff::prepare(prepared, id, worker).map_err(|_| lost())?;
        let (tx, rx) = mpsc::sync_channel(1);
        std::thread::spawn(move || {
            let _ = tx.send(handshake(
                input,
                output,
                package.greeting(),
                open,
                options,
                worker,
                fields,
            ));
        });
        let (mut input, output, mask) = rx
            .recv_timeout(Duration::from_secs(60))
            .map_err(|_| lost())?
            .map_err(|_| lost())?;
        prepared.revalidate()?;
        if mask.len() != plan.extensions.bindings.len() {
            return Err(lost());
        }
        let (queue, rx) = mpsc::sync_channel::<(Command, Vec<u8>)>(64);
        let mut regions = BTreeMap::new();
        let mut events = Vec::new();
        for (b, ready) in plan.extensions.bindings.iter().zip(mask) {
            let selected = b.active && plan.mods[&b.owner].payload_sha256.is_some();
            match (selected, ready) {
                (true, 0) => session.worker_rejected(&prepared.home, &b.owner)?,
                (false, 0) => (),
                (true, 1) => {
                    if crate::ext::point(&b.contribution.kind).event == Event::Canvas {
                        let (region, inbox) = crate::ui::Region::new(&b.owner);
                        regions.insert(b.owner.clone(), region);
                        events.push((b.clone(), inbox));
                    }
                }
                _ => return Err(lost()),
            }
        }
        let client = Arc::new(Self {
            channel: Channel {
                session: id,
                generation,
                worker,
                plan: plan.clone(),
            },
            state: Mutex::new(State {
                queue: Some(queue),
                pending: BTreeMap::new(),
                counter: 0,
            }),
            session: session.clone(),
            process: Mutex::new(Some(process)),
            regions,
        });
        let weak = Arc::downgrade(&client);
        std::thread::spawn(move || {
            for (cmd, bytes) in rx {
                if write_frame(&mut input, &cmd, &bytes).is_err() {
                    if let Some(client) = weak.upgrade() {
                        client.disconnect();
                    }
                    return;
                }
            }
        });
        let weak = Arc::downgrade(&client);
        std::thread::spawn(move || {
            let _ = Self::receive(&weak, output);
            if let Some(client) = weak.upgrade() {
                client.disconnect();
            }
        });
        for (b, mut inbox) in events {
            let weak = Arc::downgrade(&client);
            WORKERS.spawn(async move {
                while let Some(event) = inbox.recv().await {
                    let Some(client) = weak.upgrade() else { break };
                    let Some(columns) = client.regions[&b.owner].width() else {
                        continue;
                    };
                    let data = event.message(columns);
                    let scope = Scope {
                        id: next_turn(),
                        thread: Arc::default(),
                        turn: Arc::default(),
                    };
                    let request = client.submit(
                        scope,
                        &b.owner,
                        &b.contribution.id,
                        "call",
                        data,
                        Duration::from_secs(30),
                    );
                    drop(client);
                    if let Ok(request) = request {
                        let _ = request.await;
                    }
                }
            });
        }
        Ok(client)
    }

    fn receive(weak: &Weak<Self>, mut out: ChildStdout) -> io::Result<()> {
        while let Some(reply) = wire::read::<Reply>(&mut out)? {
            let Some(client) = weak.upgrade() else { break };
            let h = &reply.request;
            if !client.channel.valid(h) {
                return Err(invalid());
            }
            drop(client);
            let bytes = wire::body(&mut out, reply.size)?;
            let Some(client) = weak.upgrade() else { break };
            if reply.status == "frame" {
                if (h.turn, h.handle, h.size) != (0, 0, 0) || h.op != "frame" {
                    return Err(invalid());
                }
                let region = client.regions.get(&h.owner).ok_or_else(invalid)?;
                if let Some(frame) = region.width().and_then(|w| crate::ui::decode(&bytes, w)) {
                    region.publish(frame);
                }
                continue;
            }
            let mut state = client.state.lock().unwrap();
            let Some(pending) = state.pending.get(&h.handle) else {
                continue;
            };
            if pending.header != *h {
                return Err(invalid());
            }
            let result = match reply.status.as_str() {
                "ok" => Ok(bytes),
                "mod" => {
                    let status = u32::from_le_bytes(bytes.try_into().map_err(|_| invalid())?);
                    Err(DispatchError::Mod(
                        Status::try_from(status).map_err(|_| invalid())?,
                    ))
                }
                "disabled" if bytes.is_empty() => {
                    // 活跃回调因 panic 停用时，扩展点名称只能取自本地已验证的绑定。
                    let binding = client
                        .channel
                        .plan
                        .extensions
                        .bindings
                        .iter()
                        .find(|b| b.owner == h.owner && b.contribution.id == h.contribution)
                        .ok_or_else(invalid)?;
                    client.session.panic_at(&h.owner, binding.point);
                    Err(DispatchError::Cancelled)
                }
                "cancelled" if bytes.is_empty() => Err(DispatchError::Cancelled),
                "timeout" if bytes.is_empty() => Err(DispatchError::Timeout),
                "busy" if bytes.is_empty() => Err(DispatchError::Busy),
                "failed" if bytes.is_empty() => Err(DispatchError::InvalidReply),
                _ => return Err(invalid()),
            };
            let pending = state.pending.remove(&h.handle).unwrap();
            pending.timer.abort();
            let _ = pending.reply.send(if pending.scope.closed() {
                Err(DispatchError::Cancelled)
            } else {
                result
            });
        }
        Ok(())
    }

    pub(in crate::runtime) fn submit(
        self: &Arc<Self>,
        scope: Scope,
        owner: &str,
        contribution: &str,
        op: &str,
        data: Vec<u8>,
        timeout: Duration,
    ) -> Result<Request, DispatchError> {
        let mut state = self.state.lock().unwrap();
        if scope.closed() || self.session.disabled(owner) {
            return Err(DispatchError::Cancelled);
        }
        if state.pending.len() >= LIMIT || data.len() as u64 > cm_abi::MAX_RESOURCE_BYTES {
            return Err(DispatchError::Busy);
        }
        let deadline = Instant::now()
            .checked_add(timeout)
            .ok_or(DispatchError::Timeout)?;
        let handle = state.counter.checked_add(1).ok_or(DispatchError::Busy)?;
        let header = self
            .channel
            .header(owner, contribution, op, scope.id, handle, data.len() as u64)
            .ok_or(DispatchError::UnknownTarget)?;
        let millis = u64::try_from(timeout.as_millis())
            .map_err(|_| DispatchError::Timeout)?
            .max(1);
        state
            .queue
            .as_ref()
            .ok_or(DispatchError::Cancelled)?
            .try_send((Command::Invoke(header.clone(), millis), data))
            .map_err(|_| DispatchError::Busy)?;
        state.counter = handle;
        let weak = Arc::downgrade(self);
        let timer = WORKERS
            .spawn(async move {
                tokio::time::sleep_until(deadline.into()).await;
                if let Some(client) = weak.upgrade() {
                    client.cancel(handle, DispatchError::Timeout);
                }
            })
            .abort_handle();
        let (reply, receive) = oneshot::channel();
        state.pending.insert(
            handle,
            Pending {
                header,
                scope,
                reply,
                timer,
            },
        );
        Ok(Request {
            target: Target::Remote(Arc::downgrade(self)),
            handle,
            reply: receive,
        })
    }

    pub(in crate::runtime) fn cancel(&self, handle: u64, reason: DispatchError) {
        let mut state = self.state.lock().unwrap();
        if let Some(pending) = state.pending.remove(&handle) {
            pending.timer.abort();
            let _ = pending.reply.send(Err(reason));
            if let Some(tx) = &state.queue
                && tx
                    .try_send((Command::Cancel(pending.header), vec![]))
                    .is_err()
            {
                drop(state);
                self.disconnect();
            }
        }
    }

    pub(in crate::runtime) fn cancel_closed(&self) {
        let handles: Vec<_> = self
            .state
            .lock()
            .unwrap()
            .pending
            .iter()
            .filter_map(|(&h, p)| p.scope.closed().then_some(h))
            .collect();
        for h in handles {
            self.cancel(h, DispatchError::Cancelled);
        }
    }

    fn close(&self) -> bool {
        let mut state = self.state.lock().unwrap();
        if state.queue.take().is_none() {
            return false;
        }
        for (_, item) in std::mem::take(&mut state.pending) {
            item.timer.abort();
            let _ = item.reply.send(Err(DispatchError::Cancelled));
        }
        true
    }

    fn disconnect(&self) {
        if self.close() {
            for (id, module) in &self.channel.plan.mods {
                if module.payload_sha256.is_some() {
                    self.session
                        .block_startup(id, "shared worker lost; requests were not replayed");
                }
            }
            drop(self.process.lock().unwrap().take());
        }
    }

    pub(in crate::runtime) async fn stop(&self) -> Result<(), LoadError> {
        self.close();
        let Some(mut process) = self.process.lock().unwrap().take() else {
            return Ok(());
        };
        WORKERS
            .spawn_blocking(move || {
                let limit = Instant::now() + Duration::from_secs(30);
                while Instant::now() < limit {
                    if let Some(status) = process.0.try_wait().map_err(|_| lost())? {
                        return status.success().then_some(()).ok_or_else(lost);
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(lost())
            })
            .await
            .map_err(worker_error)?
    }
}
