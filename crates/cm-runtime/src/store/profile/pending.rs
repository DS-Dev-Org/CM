// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! 有写者时只发布待切换的不可变安装计划。轮次边界重新取得所有锁，
//! 核对基线、Host、配置与包摘要后才保存旧状态并发布新 generation。
use super::*;
use crate::{config::Options, runtime_plan::PreparedPlan};
use std::ffi::OsStr;

const NAME: &str = ".cm-pending.json";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Pending {
    base: String,
    host: ManagedHost,
    plan: String,
    next: Generation,
}

impl Transaction {
    pub(crate) fn commit_mod(
        mut self,
        options: &Options,
        check: impl Fn(&PreparedPlan) -> Result<(), LoadError>,
    ) -> Result<serde_json::Value, LoadError> {
        if present(&self.root.path.join(NAME))? {
            return Err(failure("a mod change is awaiting the next turn"));
        }
        if self
            .base
            .as_ref()
            .is_some_and(|s| s.generation.state.is_some())
        {
            let prepared = self.prepare(options)?;
            self.next.lock_sha256 = loader::hash(&crate::mod_lock::canonical(prepared.plan()));
            let base = self.base.as_ref().unwrap().generation_id.clone();
            if base != loader::hash(&canonical(&self.next))
                && let Err(error) = crate::state::exclusive(&mut self)
            {
                if error.code != "state_busy" {
                    return Err(error);
                }
                let pending = Pending {
                    base: base.clone(),
                    host: self.host.clone(),
                    plan: prepared.plan().sha256(),
                    next: self.next.clone(),
                };
                let bytes = canonical(&pending);
                if bytes.len() as u64 > LIMIT {
                    return Err(failure("pending change too large"));
                }
                let name = temporary("pending");
                let err = |e: String| failure(&e);
                let mut stage = StagedFile::write(&self.root.file, &name, &bytes).map_err(err)?;
                self.revalidate()?;
                prepared.revalidate()?;
                check(&prepared)?;
                if !stage.publish(NAME, None).map_err(err)? {
                    return Err(failure("pending change appeared"));
                }
                self.root.sync().map_err(err)?;
                for notice in self.install_notices {
                    eprintln!("{notice}")
                }
                return Ok(
                    serde_json::json!({"schema_version":1,"committed":false,"queued":true,"effective_at":"turn_boundary","base_generation":base,"already_native_executed":false}),
                );
            }
        }
        self.commit_checked(options, check)
    }
}

fn read(
    home: &Path,
    options: &Options,
) -> Result<Option<(Transaction, PreparedPlan, InputPin)>, LoadError> {
    let path = home.join(NAME);
    if !present(&path)? || !managed(home)? {
        return Ok(None);
    }
    let mut tx = Transaction::begin(home, crate::package::managed_identity()?)?;
    if !present(&path)? {
        return Ok(None);
    }
    let (bytes, pin) = loader::read_input(&path, LIMIT).map_err(|e| failure(&e))?;
    let pending: Pending =
        serde_json::from_slice(&bytes).map_err(|_| failure("invalid pending change"))?;
    let active = tx
        .base
        .as_ref()
        .ok_or_else(|| failure("missing pending baseline"))?;
    if pending.base != active.generation_id {
        // 发布后进程退出可能留下已消费的记录。过期的记录绝不能覆盖新基线。
        pin.revalidate().map_err(|e| failure(&e))?;
        tx.root
            .remove_entry(OsStr::new(NAME), pin.identity(), false, false)
            .map_err(|e| failure(&e))?;
        return Ok(None);
    }
    if pending.host != tx.host
        || canonical(&pending) != bytes
        || canonical(&active.generation.state) != canonical(&pending.next.state)
    {
        return Err(failure("pending change binding mismatch"));
    }
    tx.next = pending.next;
    let expected = tx.next.config_sha256.clone();
    let plan = tx.prepare(options)?;
    if plan.plan().sha256() != pending.plan
        || tx.next.config_sha256 != expected
        || loader::hash(&crate::mod_lock::canonical(plan.plan())) != tx.next.lock_sha256
    {
        return Err(failure("pending plan changed"));
    }
    pin.revalidate().map_err(|e| failure(&e))?;
    Ok(Some((tx, plan, pin)))
}

pub(crate) fn pending_plan(
    home: &Path,
    options: &Options,
) -> Result<Option<PreparedPlan>, LoadError> {
    Ok(read(home, options)?.map(|(_, plan, _)| plan))
}

pub(crate) fn apply_pending(home: &Path, options: &Options) -> Result<bool, LoadError> {
    let Some((tx, plan, pin)) = read(home, options)? else {
        return Ok(false);
    };
    let expected = plan.plan().sha256();
    let root = Directory::open(home).map_err(|e| failure(&e))?;
    tx.commit_checked(options, |current| {
        pin.revalidate().map_err(|e| failure(&e))?;
        if current.plan().sha256() != expected {
            return Err(failure("queued inputs changed"));
        }
        Ok(())
    })?;
    if let Err(e) = root.remove_entry(OsStr::new(NAME), pin.identity(), false, false) {
        tracing::warn!("Committed change needs pending record cleanup: {e}");
    }
    Ok(true)
}
