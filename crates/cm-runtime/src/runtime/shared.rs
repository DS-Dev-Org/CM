// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! 主程序只保留计划与通信端点。工作进程独占原生实例和状态租约。
mod client;
mod handoff;
mod server;

use super::wire::{self, Header, Open, Reply};
use super::*;
use crate::ext::content::{MessageId, Revision};
use crate::plan::RuntimePlan;
use std::io::{self, Read, Write};
use std::sync::atomic::AtomicU64;
use std::sync::{Mutex, mpsc};

pub(super) use client::{Client, parent};
pub(crate) use server::push_row;
pub use server::serve_shared;

pub const VERSION: u8 = if crate::fs::keyring::VIA_PARENT { 4 } else { 3 };
const LIMIT: usize = 1024;

pub(super) fn next_turn() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

fn invalid() -> io::Error {
    io::ErrorKind::InvalidData.into()
}

fn lost() -> LoadError {
    LoadError::input("worker", "", "shared mod worker unavailable")
}

// 计划摘要不包含密钥。用当前会话挑战值核对两端最终交给实例的配置。
fn generation(plan: &plan::PreparedPlan, session: &[u8; 16]) -> String {
    use sha2::{Digest, Sha256};
    let mut digest = Sha256::new();
    digest.update(session);
    // 两端可能启用不同的 serde_json 特性。沿用锁文件的递归键排序，保留数组顺序。
    digest.update(loader::hash(&plan::lock::canonical(plan.plan())));
    for (id, bytes) in &plan.config_bytes {
        digest.update((id.len() as u64).to_le_bytes());
        digest.update(id);
        digest.update((bytes.len() as u64).to_le_bytes());
        digest.update(bytes);
    }
    format!("{:x}", digest.finalize())
}

struct Channel {
    session: [u8; 16],
    generation: String,
    worker: u32,
    plan: RuntimePlan,
}

impl Channel {
    fn header(
        &self,
        owner: &str,
        id: &str,
        op: &str,
        turn: u64,
        handle: u64,
        size: u64,
    ) -> Option<Header> {
        let module = self.plan.mods.get(owner)?;
        if !self.plan.extensions.active(owner, id) {
            return None;
        }
        Some(Header {
            version: VERSION,
            session: self.session,
            generation: self.generation.clone(),
            worker: self.worker,
            turn,
            handle,
            op: op.into(),
            owner: owner.into(),
            contribution: id.into(),
            manifest: module.manifest_sha256.clone(),
            payload: module.payload_sha256.clone()?,
            size,
        })
    }

    fn valid(&self, h: &Header) -> bool {
        self.header(&h.owner, &h.contribution, &h.op, h.turn, h.handle, h.size)
            .as_ref()
            == Some(h)
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
enum Command {
    Invoke(Header, u64),
    Cancel(Header),
}

fn write_frame(
    out: &mut impl Write,
    header: &impl serde::Serialize,
    data: &[u8],
) -> io::Result<()> {
    if data.len() as u64 > cm_abi::MAX_RESOURCE_BYTES {
        return Err(invalid());
    }
    wire::write(out, header)?;
    out.write_all(data)?;
    out.flush()
}

impl Turn {
    pub(crate) async fn rewrite_shared(
        &self,
        value: &mut Revision,
        id: &MessageId,
        point: &str,
        resource: &str,
        tool: Option<&str>,
    ) -> Result<bool, String> {
        let Some(client) = self.remote.upgrade() else {
            return Ok(false);
        };
        let bindings = || self.extensions.at(point, resource);
        let Some(first) = bindings().next() else {
            return Ok(true);
        };
        let data =
            serde_json::to_vec(&(&value.kind, &value.text, id, tool)).map_err(|e| e.to_string())?;
        let error = |e| format!("{point}: worker rewrite failed: {e:?}");
        let bytes = client
            .submit(
                self.scope.clone(),
                &first.owner,
                &first.contribution.id,
                "rewrite",
                data,
                Duration::from_secs(30),
            )
            .map_err(error)?
            .await
            .map_err(error)?;
        let next: Revision = serde_json::from_slice(&bytes).map_err(|_| "invalid revision")?;
        let mut remaining = bindings();
        if next.kind != value.kind
            || next.original != value.text
            || next
                .changes
                .iter()
                .any(|change| change.layer != point || !remaining.any(|b| b.owner == change.mod_id))
        {
            return Err("invalid worker attribution".into());
        }
        value.text = next.text;
        value.changes.extend(next.changes);
        Ok(true)
    }
}
