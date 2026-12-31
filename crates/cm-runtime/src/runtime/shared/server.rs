// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! 管道读取与回调执行分离。只有通过同包身份核验的工作进程才能创建原生实例。
use super::*;
use std::path::PathBuf;
use std::sync::OnceLock;

type Sender = mpsc::SyncSender<(Reply, Vec<u8>)>;
type Calls = Arc<Mutex<BTreeMap<u64, (Header, Arc<Turn>)>>>;

static ROWS: OnceLock<(Sender, BTreeMap<String, Header>)> = OnceLock::new();

pub(crate) fn push_row(owner: &str, frame: &crate::ui::Frame) -> bool {
    let Some((sender, headers)) = ROWS.get() else {
        return false;
    };
    if let Some(h) = headers.get(owner) {
        let _ = send(sender, h.clone(), "frame", frame.encode());
    }
    true
}

fn send(sender: &Sender, request: Header, status: &str, bytes: Vec<u8>) -> io::Result<()> {
    let size = bytes.len() as u64;
    if size > cm_abi::MAX_RESOURCE_BYTES {
        return Err(invalid());
    }
    let reply = Reply {
        request,
        status: status.into(),
        size,
    };
    sender.try_send((reply, bytes)).map_err(|_| invalid())
}

async fn execute(turn: &Turn, h: &Header, bytes: Vec<u8>, limit: Duration) -> Response {
    if h.op == "call" {
        return turn
            .dispatch(&h.owner, &h.contribution, bytes, limit)?
            .await;
    }
    let bad = DispatchError::InvalidReply;
    let binding = turn
        .extensions()
        .bindings
        .iter()
        .find(|b| b.active && b.owner == h.owner && b.contribution.id == h.contribution)
        .ok_or(bad)?;
    let point = binding.point;
    let resource = binding.resource();
    if !matches!(
        point,
        "input.submit" | "input.edit" | "content.rewrite" | "display.rewrite"
    ) || turn
        .extensions()
        .at(point, resource)
        .next()
        .is_none_or(|b| b.key() != binding.key())
    {
        return Err(bad);
    }
    let (kind, text, id, tool): (String, String, MessageId, Option<String>) =
        serde_json::from_slice(&bytes).map_err(|_| bad)?;
    let mut value = Revision::new(&kind, &text);
    value
        .apply_local(turn, &id, point, resource, tool.as_deref())
        .await
        .map_err(|_| bad)?;
    serde_json::to_vec(&value).map_err(|_| bad)
}

fn serve(
    hub: &Hub,
    channel: &Channel,
    input: &mut impl Read,
    sender: &Sender,
    calls: &Calls,
) -> io::Result<()> {
    let thread = hub.thread();
    let mut seq = 0;
    while let Some(command) = wire::read::<Command>(input)? {
        let (h, millis) = match command {
            Command::Cancel(h) => {
                if let Some((expected, turn)) = calls.lock().unwrap().remove(&h.handle) {
                    if h != expected {
                        return Err(invalid());
                    }
                    turn.cancel();
                }
                continue;
            }
            Command::Invoke(h, millis) => (h, millis),
        };
        if !channel.valid(&h)
            || h.handle <= seq
            || h.turn == 0
            || !matches!(h.op.as_str(), "call" | "rewrite")
            || millis == 0
        {
            return Err(invalid());
        }
        seq = h.handle;
        let bytes = wire::body(input, h.size)?;
        let turn = Arc::new(thread.turn());
        {
            let mut active = calls.lock().unwrap();
            if active.len() >= LIMIT {
                send(sender, h, "busy", vec![])?;
                continue;
            }
            active.insert(seq, (h.clone(), turn.clone()));
        }
        let tx = sender.clone();
        let pending = calls.clone();
        WORKERS.spawn(async move {
            let limit = Duration::from_millis(millis);
            let result = execute(&turn, &h, bytes, limit).await;
            if pending.lock().unwrap().remove(&h.handle).is_none() {
                return;
            }
            let (status, data) = if turn.disabled(&h.owner) {
                ("disabled", vec![])
            } else {
                match result {
                    Ok(data) if data.len() as u64 <= cm_abi::MAX_RESOURCE_BYTES => ("ok", data),
                    Err(DispatchError::Cancelled) => ("cancelled", vec![]),
                    Err(DispatchError::Timeout) => ("timeout", vec![]),
                    Err(DispatchError::Busy) => ("busy", vec![]),
                    Err(DispatchError::Mod(status)) => {
                        ("mod", (status as u32).to_le_bytes().to_vec())
                    }
                    _ => ("failed", vec![]),
                }
            };
            if send(&tx, h, status, data).is_err() {
                // 不能丢掉终态后继续接受有副作用的请求。
                std::process::exit(2);
            }
        });
    }
    Ok(())
}

#[doc(hidden)]
pub fn serve_shared(
    home: PathBuf,
    expected: String,
    session: [u8; 16],
    mut input: impl Read,
) -> protocol::Result<()> {
    if !crate::package::in_worker() {
        return Err("not a verified worker".into());
    }
    let size = wire::read(&mut input)?.ok_or_else(invalid)?;
    let options: config::Options = serde_json::from_slice(&wire::body(&mut input, size)?)?;
    let mut prepared = plan::build(&home, &options, plan::Source::Startup)?;
    validate_load(&prepared)?;
    handoff::receive(&mut prepared, session, &mut input)?;
    if generation(&prepared, &session) != expected
        || !prepared
            .plan()
            .mods
            .values()
            .any(|m| m.payload_sha256.is_some())
    {
        return Err("worker generation mismatch".into());
    }
    let channel = Channel {
        session,
        generation: expected,
        worker: std::process::id(),
        plan: prepared.plan().clone(),
    };
    let startup = Startup::Worker(channel.plan.dependency_edges.clone());
    let hub = WORKERS.block_on(Hub::activate(&home, &options, prepared, startup))?;
    let active = hub.extensions();
    let ready: Vec<_> = channel
        .plan
        .extensions
        .bindings
        .iter()
        .map(|b| {
            u8::from(
                channel.plan.mods[&b.owner].payload_sha256.is_some()
                    && active.active(&b.owner, &b.contribution.id),
            )
        })
        .collect();
    let mut output = io::stdout().lock();
    write_frame(&mut output, &(session, channel.worker, ready.len()), &ready)?;
    drop(output);
    let (sender, rx) = mpsc::sync_channel::<(Reply, Vec<u8>)>(64);
    let rows = active
        .bindings
        .iter()
        .filter(|b| b.active && crate::ext::point(&b.contribution.kind).event == Event::Canvas)
        .filter_map(|b| {
            channel
                .header(&b.owner, &b.contribution.id, "frame", 0, 0, 0)
                .map(|h| (b.owner.clone(), h))
        })
        .collect();
    ROWS.set((sender.clone(), rows)).map_err(|_| invalid())?;
    std::thread::spawn(move || {
        let mut out = io::stdout().lock();
        for (reply, bytes) in rx {
            if write_frame(&mut out, &reply, &bytes).is_err() {
                std::process::exit(2);
            }
        }
    });
    let calls = Calls::default();
    let result = serve(&hub, &channel, &mut input, &sender, &calls);
    for (_, (_, turn)) in std::mem::take(&mut *calls.lock().unwrap()) {
        turn.cancel();
    }
    WORKERS.block_on(hub.release_worker())?;
    result?;
    Ok(())
}
