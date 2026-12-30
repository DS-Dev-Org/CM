// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! 仅在显式启用的进程原型中使用。原生函数表和 Request 都不离开本进程。
use super::protocol::Result;
use super::wire::{self, Header, Open, Reply};
use cm_runtime::plan::RuntimePlan;
use cm_runtime::runtime::{DispatchError, Hub, Request, Turn, WorkerTimer};
use cm_runtime::ui::{Buffer, Rect};
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::time::Duration;
use tokio::sync::mpsc::Receiver;
use tokio::time::timeout;

const WAIT: Duration = Duration::from_secs(20);

fn valid(h: &Header, open: &Open, plan: &RuntimePlan, turn: u64, handle: u64) -> bool {
    if h.version != 2
        || h.session != open.session
        || h.worker != std::process::id()
        || h.generation != open.generation
        || h.turn != turn
        || h.handle != handle
    {
        return false;
    }
    let Some(owner) = plan.mods.get(&h.owner) else {
        return false;
    };
    let Some(b) = plan
        .extensions
        .bindings
        .iter()
        .find(|b| b.active && b.owner == h.owner && b.contribution.id == h.contribution)
    else {
        return false;
    };
    if h.manifest != owner.manifest_sha256 || owner.payload_sha256.as_ref() != Some(&h.payload) {
        return false;
    }
    match h.op.as_str() {
        "key" => b.resource() == "ctrl+g" && h.size <= 32,
        "frame" => b.resource() == "ui.slot.statusbar.right" && h.size == 0,
        "reload" => h.size == 64,
        "cancel" | "wait" | "poll" => h.size == 8,
        "event" | "submit" | "short" => matches!(b.point, "service" | "tool.add"),
        "resource" => b.point == "tool.add" && h.size == 0,
        _ => false,
    }
}

fn send(out: &mut impl Write, request: &Header, status: &str, data: &[u8]) -> Result<()> {
    if data.len() as u64 > cm_abi::MAX_RESOURCE_BYTES {
        return Err("response too long".into());
    }
    wire::write(
        out,
        &Reply {
            request: request.clone(),
            status: status.into(),
            size: data.len() as u64,
        },
    )?;
    out.write_all(data)?;
    out.flush()?;
    Ok(())
}

fn frame(hub: &Hub) -> Result<Vec<u8>> {
    let area = Rect::new(0, 0, 80, 1);
    let mut buffer = Buffer::empty(area);
    let left = hub.ui().footer(area, &mut buffer, || |_| {});
    if left.width != 48 {
        return Err("unexpected footer".into());
    }
    let cells: Vec<_> = buffer.content[48..]
        .iter()
        .map(|c| {
            (
                c.symbol(),
                format!("{:?}", c.fg),
                format!("{:?}", c.bg),
                c.modifier.bits(),
            )
        })
        .collect();
    Ok(serde_json::to_vec(&cells)?)
}

async fn response(
    request: &mut Request,
    header: &Header,
    timers: &mut Receiver<WorkerTimer>,
    input: &mut impl Read,
    output: &mut impl Write,
) -> Result<cm_runtime::runtime::Response> {
    loop {
        if let Ok(value) = timeout(Duration::from_millis(5), &mut *request).await {
            return Ok(value);
        }
        while let Ok(timer) = timers.try_recv() {
            if timer.complete.is_closed() {
                continue;
            }
            if timer.owner != header.owner {
                return Err("unrelated host request".into());
            }
            let data = [timer.handle.to_le_bytes(), timer.millis.to_le_bytes()].concat();
            send(output, header, "timer", &data)?;
            let reply: Reply = wire::read(input)?.ok_or("missing timer reply")?;
            if reply.request != *header
                || reply.status != "fired"
                || reply.size != 8
                || wire::body(input, reply.size)? != timer.handle.to_le_bytes()
            {
                return Err("foreign timer reply".into());
            }
            timer.complete.send(()).map_err(|_| "expired timer")?;
        }
    }
}

struct Requests {
    _thread: cm_runtime::runtime::Thread,
    turn: Turn,
    pending: BTreeMap<u64, (Header, Request)>,
}

impl Requests {
    fn new(hub: &Hub) -> Self {
        let thread = hub.thread();
        Self {
            turn: thread.turn(),
            _thread: thread,
            pending: BTreeMap::new(),
        }
    }

    async fn event(
        &mut self,
        h: &Header,
        data: Vec<u8>,
        timers: &mut Receiver<WorkerTimer>,
        input: &mut impl Read,
        output: &mut impl Write,
    ) -> Result<()> {
        let response = match h.op.as_str() {
            "poll" | "cancel" | "wait" => {
                let id = u64::from_le_bytes(data.try_into().map_err(|_| "invalid request id")?);
                let Some((prior, req)) = self.pending.get_mut(&id) else {
                    return send(output, h, "expired", &[]);
                };
                if prior.owner != h.owner || prior.contribution != h.contribution {
                    return Err("foreign request".into());
                }
                if h.op == "cancel" {
                    req.cancel();
                }
                let result = if h.op == "poll" {
                    match timeout(Duration::from_millis(50), &mut *req).await {
                        Ok(v) => v,
                        Err(_) => return send(output, h, "pending", &[]),
                    }
                } else {
                    response(req, h, timers, input, output).await?
                };
                self.pending.remove(&id);
                result
            }
            _ => {
                let data = if h.op == "resource" {
                    b"revision".to_vec()
                } else {
                    data
                };
                let limit = if h.op == "short" {
                    Duration::from_secs(3)
                } else {
                    WAIT
                };
                if self.pending.len() >= 2048 {
                    return send(output, h, "busy", &[]);
                }
                match self.turn.dispatch(&h.owner, &h.contribution, data, limit) {
                    Err(e) => Err(e),
                    Ok(mut req) if matches!(h.op.as_str(), "event" | "resource") => {
                        response(&mut req, h, timers, input, output).await?
                    }
                    Ok(req) => {
                        self.pending.insert(h.handle, (h.clone(), req));
                        return send(output, h, "queued", &[]);
                    }
                }
            }
        };
        match response {
            Ok(bytes) => send(output, h, "ok", &bytes),
            Err(DispatchError::Cancelled) => send(output, h, "cancelled", &[]),
            Err(DispatchError::Timeout) => send(output, h, "timeout", &[]),
            Err(DispatchError::Busy) => send(output, h, "busy", &[]),
            Err(_) => send(output, h, "failed", &[]),
        }
    }
}

pub async fn run(mut open: Open, input: &mut impl Read, output: &mut impl Write) -> Result<()> {
    let mut timers = cm_runtime::runtime::worker_timers();
    let (mut hub, mut plan) = Hub::load_worker(&open.home, &open.generation).await?;
    let mut calls = Requests::new(&hub);
    let mut turn = 1;
    let mut expected = 1;
    output.write_all(&open.session)?;
    output.flush()?;
    while let Some(h) = wire::read::<Header>(input)? {
        if !valid(&h, &open, &plan, turn, expected) {
            if h.size != 0 {
                return Err("invalid request".into());
            }
            send(output, &h, "rejected", &[])?;
            continue;
        }
        let bytes = wire::body(input, h.size)?;
        expected = expected.checked_add(1).ok_or("exhausted handles")?;
        if !hub.extensions().active(&h.owner, &h.contribution) {
            send(output, &h, "failed", &[])?;
            continue;
        }
        match h.op.as_str() {
            "key" => {
                if bytes != b"ctrl+g" || !hub.ui().route("ctrl+g", true) {
                    return Err("unbound key".into());
                }
                send(output, &h, "ok", &[])?;
            }
            "frame" => send(output, &h, "ok", &frame(&hub)?)?,
            "reload" => {
                let next = String::from_utf8(bytes)?;
                if next == open.generation {
                    return Err("unchanged generation".into());
                }
                calls.turn.cancel();
                drop(calls);
                hub.finish().await;
                drop(hub);
                (hub, plan) = Hub::load_worker(&open.home, &next).await?;
                calls = Requests::new(&hub);
                open.generation = next;
                turn += 1;
                send(output, &h, "ok", &[])?;
            }
            _ => calls.event(&h, bytes, &mut timers, input, output).await?,
        }
    }
    calls.turn.cancel();
    drop(calls);
    hub.finish().await;
    eprintln!("cm-mod-host closed {}", std::process::id());
    Ok(())
}
