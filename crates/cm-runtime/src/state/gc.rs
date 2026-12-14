// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

use super::*;

/// 最近五个回滚点优先。手动建立的独立快照同样有上限。
pub(super) const KEEP: usize = 5;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct Point {
    pub(super) generation: String,
    pub(super) checkpoint: String,
    pub(super) tree: String,
}

pub(super) fn valid(history: &[Point]) -> bool {
    history.len() <= KEEP
        && history.iter().all(|p| {
            loader::digest(&p.generation)
                && loader::digest(&p.checkpoint)
                && loader::digest(&p.tree)
        })
}

pub(super) fn save_previous(tx: &mut Transaction) -> Result<()> {
    if tx.saved_checkpoint.is_some()
        || tx
            .base
            .as_ref()
            .is_none_or(|s| s.generation.state.is_none())
    {
        return Ok(());
    }
    exclusive(tx)?;
    let held = tx.state_guard.as_ref().expect("exclusive state guard");
    let current = tx.base.as_ref().expect("active generation");
    tx.saved_checkpoint = Some(save_checkpoint(held, current, || tx.revalidate())?);
    Ok(())
}

pub(crate) fn before_switch(tx: &mut Transaction) -> Result<()> {
    if let Some(current) = &tx.base
        && current.generation.state.is_some()
        && current.generation_id != loader::hash(&profile::canonical(&tx.next))
    {
        save_previous(tx)?;
    }
    Ok(())
}

pub(crate) fn retain_previous(tx: &mut Transaction) {
    if let (Some(current), Some(id), Some(next)) =
        (&tx.base, &tx.saved_checkpoint, &mut tx.next.state)
        && let Some(old) = &current.generation.state
    {
        let mut points = old.history.clone();
        points.retain(|p| p.generation != current.generation_id);
        points.insert(
            0,
            Point {
                generation: current.generation_id.clone(),
                checkpoint: id.clone(),
                tree: old.tree.clone(),
            },
        );
        points.truncate(KEEP);
        next.history = points;
    }
}

pub(crate) fn after_switch(tx: &Transaction) -> Result<()> {
    if tx.saved_checkpoint.is_some()
        && let Some(view) = &tx.next.state
    {
        collect(tx, view, None)?;
    }
    Ok(())
}

pub(super) fn collect(tx: &Transaction, view: &View, manual: Option<&str>) -> Result<()> {
    let held = tx
        .state_guard
        .as_ref()
        .ok_or_else(|| failure("state_busy", "state lease required"))?;
    let store = &held.store;
    held.store.revalidate()?;
    view.validate()?;
    if view.home_id != store.home_id {
        return Err(failure("state_ownership", "foreign state home"));
    }
    let mut keep: BTreeSet<&str> = view.history.iter().map(|p| p.checkpoint.as_str()).collect();
    keep.extend(manual);
    let mut candidates = Vec::new();
    for id in names(&store.checkpoints)? {
        if !loader::digest(&id) || keep.contains(id.as_str()) {
            continue;
        }
        let cp = checkpoint::read(store, &id)?;
        if cp.host != tx.host {
            continue;
        }
        let dir = open_child(&store.checkpoints, &id)?;
        let info = crate::fs::information(&dir.file).map_err(|e| profile::failure(&e))?;
        candidates.push((info.modified, id, info.identity));
    }
    candidates.sort_unstable_by(|a, b| b.cmp(a));
    // 优先保留代际引用。显式创建的新快照也必须在命令返回后可读。
    for (_, id, identity) in candidates.into_iter().skip(KEEP.saturating_sub(keep.len())) {
        let cp = checkpoint::read(store, &id)?;
        let dir = open_child(&store.checkpoints, &id)?;
        if names(&dir)? != BTreeSet::from(["checkpoint.json".into(), "data".into()]) {
            return Err(failure("state_ownership", "unknown snapshot entries"));
        }
        let data = open_child(&dir, "data")?;
        let peers = checkpoint::peers(store, &cp.entries, Some(&id))?;
        if checkpoint::capture(&data, &cp.owners, peers)?.entries != cp.entries {
            return Err(failure(
                "state_checkpoint",
                "changed checkpoint cannot be reclaimed",
            ));
        }
        drop(data);
        drop(dir);
        checkpoint::discard(&store.checkpoints, &id, identity)?;
    }
    // 未登记的树没有可靠的归属证据，不依据目录名猜测。
    let mut live: BTreeSet<&str> = view.history.iter().map(|p| p.tree.as_str()).collect();
    live.insert(&view.tree);
    live.extend(view.cleanups.values().map(|c| c.tree.as_str()));
    let mut stale = names(&store.trees)?;
    stale.retain(|name| loader::digest(name) && !live.contains(name.as_str()));
    if stale.is_empty() {
        return Ok(());
    }
    for name in names(&tx.generations)? {
        if !loader::digest(&name) {
            continue;
        }
        let (generation, pin) = read_generation(tx, &name)?;
        let Some(old) = generation.state else {
            continue;
        };
        if old.home_id != view.home_id || !stale.contains(&old.tree) {
            continue;
        }
        let dir = store.tree(&old)?;
        let mut owned = old.owners.clone();
        // 显式 clean 成功后，此树可能少了已被删除的 owner。
        owned.retain(|name, _| dir.path.join(name).exists());
        capture_tree(&dir, &owned)?;
        let identity = crate::fs::identity(&dir.file).map_err(|e| profile::failure(&e))?;
        drop(dir);
        pin.revalidate_metadata()
            .map_err(|e| failure("input_drift", &e))?;
        crate::fs::discard(&store.trees, &old.tree, identity).map_err(|e| profile::failure(&e))?;
        stale.remove(&old.tree);
        if stale.is_empty() {
            break;
        }
    }
    Ok(())
}
