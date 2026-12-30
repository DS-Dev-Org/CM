// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! 仅在显式启用的进程原型中使用。原生函数表和 Request 都不离开本进程。
use super::protocol::Result;
use super::wire::{self, Header, Listeners, Open, Reply};
use cm_runtime::ext::content::{MessageId, Revision};
use cm_runtime::plan::RuntimePlan;
use cm_runtime::runtime::{DispatchError, Hub, Request, Turn, WorkerTimer};
use cm_runtime::ui::{Buffer, Rect};
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::time::Duration;
use tokio::sync::mpsc::Receiver;
use tokio::time::timeout;

const WAIT: Duration = Duration::from_secs(20);

fn valid(
    h: &Header,
    open: &Open,
    plan: &RuntimePlan,
    listeners: &Listeners,
    turn: u64,
    handle: u64,
) -> bool {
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
    let anchor = |first: &cm_runtime::plan::Binding| {
        first.owner == h.owner && first.contribution.id == h.contribution
    };
    match h.op.as_str() {
        "input" => listeners
            .at("input.submit", "input.submit")
            .first()
            .is_some_and(anchor),
        "tool" => listeners.tool(b.resource()).is_some_and(anchor),
        "key" => b.resource() == "ctrl+g" && h.size <= 32,
        "frame" => b.resource() == "ui.slot.statusbar.right" && h.size == 0,
        "reload" | "handoff" => h.size == 64,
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

async fn tool(
    hub: &Hub,
    plan: &RuntimePlan,
    listeners: &Listeners,
    h: &Header,
    data: &[u8],
    input: &mut impl Read,
    output: &mut impl Write,
) -> Result<()> {
    let name = plan
        .extensions
        .bindings
        .iter()
        .find(|b| b.owner == h.owner && b.contribution.id == h.contribution)
        .ok_or("missing tool")?
        .resource();
    let Ok(call) = hub.prepare_tool(name, serde_json::from_slice(data)?).await else {
        return send(output, h, "failed", &[]);
    };
    let original = if call.result.is_none() {
        let wrapper = listeners
            .at("tool.wrap", name)
            .last()
            .ok_or("missing wrapper")?;
        let scope = h.for_binding(plan, wrapper);
        send(
            output,
            &scope,
            "original",
            &serde_json::to_vec(&call.arguments)?,
        )?;
        let reply: Reply = wire::read(input)?.ok_or("missing tool reply")?;
        if reply.request != scope {
            return Err("foreign tool reply".into());
        }
        if reply.status == "denied" && reply.size == 0 {
            return send(output, h, "denied", &[]);
        }
        if reply.status != "executed" {
            return Err("invalid tool reply".into());
        }
        serde_json::from_slice(&wire::body(input, reply.size)?)?
    } else {
        serde_json::Value::Null
    };
    match call.finish(original.clone()).await {
        Ok(value) => send(
            output,
            h,
            "ok",
            &serde_json::to_vec(&value.unwrap_or(original))?,
        ),
        Err(_) => send(output, h, "failed", &[]),
    }
}

struct Requests {
    listeners: Listeners,
    _thread: cm_runtime::runtime::Thread,
    turn: Turn,
    pending: BTreeMap<u64, (Header, Request)>,
}

impl Requests {
    fn publish(hub: &Hub, plan: &RuntimePlan, output: &mut impl Write) -> Result<Self> {
        let active = hub.extensions();
        let ready: Vec<_> = plan
            .extensions
            .bindings
            .iter()
            .map(|b| {
                plan.mods[&b.owner].payload_sha256.is_some()
                    && active.active(&b.owner, &b.contribution.id)
            })
            .collect();
        let listeners = Listeners::new(plan, &ready)?;
        wire::write(output, &ready)?;
        let thread = hub.thread();
        Ok(Self {
            listeners,
            turn: thread.turn(),
            _thread: thread,
            pending: BTreeMap::new(),
        })
    }

    async fn submit_input(
        &self,
        plan: &RuntimePlan,
        h: &Header,
        data: &[u8],
        timers: &mut Receiver<WorkerTimer>,
        input: &mut impl Read,
        output: &mut impl Write,
    ) -> Result<()> {
        let (id, text): (MessageId, String) = serde_json::from_slice(data)?;
        let mut revision = Revision::new("user", &text);
        let mut trace = Vec::new();
        let mut status = "ok";
        for b in self.listeners.at("input.submit", "input.submit") {
            let bytes = revision.input_message(b, &id);
            let Ok(mut req) = self
                .turn
                .dispatch(&b.owner, &b.contribution.id, bytes, WAIT)
            else {
                status = "failed";
                break;
            };
            trace.push(b.key());
            let scope = h.for_binding(plan, b);
            status = match response(&mut req, &scope, timers, input, output).await? {
                Ok(reply) if revision.apply_reply(b, &reply).is_ok() => continue,
                Err(DispatchError::Cancelled | DispatchError::Mod(cm_abi::Status::Cancelled)) => {
                    "cancelled"
                }
                Err(DispatchError::Timeout) => "timeout",
                _ => "failed",
            };
            break;
        }
        let result = (trace, (status == "ok").then_some(revision));
        send(output, h, status, &serde_json::to_vec(&result)?)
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

fn confirm(
    h: &Header,
    phase: &str,
    expected: &str,
    generation: &str,
    input: &mut impl Read,
    output: &mut impl Write,
) -> Result<()> {
    send(output, h, phase, generation.as_bytes())?;
    let reply: Reply = wire::read(input)?.ok_or("missing generation receipt")?;
    if reply.request != *h
        || reply.status != expected
        || reply.size != 64
        || wire::body(input, reply.size)? != generation.as_bytes()
    {
        return Err("foreign generation receipt".into());
    }
    Ok(())
}

async fn activate(open: &Open, generation: &str) -> Result<(Hub, RuntimePlan)> {
    let (hub, plan) = Hub::load_worker(&open.home, generation).await?;
    if !hub.worker_ready() {
        hub.finish().await;
        return Err("incomplete worker generation".into());
    }
    Ok((hub, plan))
}

pub async fn run(mut open: Open, input: &mut impl Read, output: &mut impl Write) -> Result<()> {
    let mut timers = cm_runtime::runtime::worker_timers();
    let (mut hub, mut plan) = Hub::load_worker(&open.home, &open.generation)
        .await
        .inspect_err(|error| eprintln!("worker startup: {error}"))?;
    let mut turn = 1;
    let mut expected = 1;
    output.write_all(&open.session)?;
    let mut calls = Requests::publish(&hub, &plan, output)?;
    while let Some(h) = wire::read::<Header>(input)? {
        if !valid(&h, &open, &plan, &calls.listeners, turn, expected) {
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
            "input" => {
                calls
                    .submit_input(&plan, &h, &bytes, &mut timers, input, output)
                    .await?
            }
            "tool" => tool(&hub, &plan, &calls.listeners, &h, &bytes, input, output).await?,
            "key" => {
                if bytes != b"ctrl+g" || !hub.ui().route("ctrl+g", true) {
                    return Err("unbound key".into());
                }
                send(output, &h, "ok", &[])?;
            }
            "frame" => send(output, &h, "ok", &frame(&hub)?)?,
            "reload" | "handoff" => {
                let next = String::from_utf8(bytes)?;
                let managed = h.op == "handoff";
                if next == open.generation {
                    send(output, &h, "rejected", &[])?;
                    continue;
                }
                if let Err(error) = hub.check_worker_reload(&next, managed) {
                    send(output, &h, &error.code, &[])?;
                    continue;
                }
                calls.turn.cancel();
                drop(calls);
                hub.release_worker().await?;
                drop(hub);
                if managed {
                    confirm(&h, "released", "committed", &next, input, output)?;
                }
                let status = match activate(&open, &next).await {
                    Ok(pair) => {
                        (hub, plan) = pair;
                        open.generation = next;
                        "ok"
                    }
                    Err(error) if managed => {
                        eprintln!("worker reload failed: {error}");
                        confirm(&h, "rollback", "restored", &open.generation, input, output)?;
                        (hub, plan) = activate(&open, &open.generation).await?;
                        "restored"
                    }
                    Err(error) => return Err(error),
                };
                turn = turn.checked_add(1).ok_or("exhausted turns")?;
                send(output, &h, status, &[])?;
                calls = Requests::publish(&hub, &plan, output)?;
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
