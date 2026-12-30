// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! 仅供独立工作进程启动。依赖边来自已核对的计划，完成顺序不改变贡献和卸载顺序。
use super::{BLOCKING_THREADS, Instance, Instances, LoadError, WORKERS};
use crate::crash::Session;
use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;
use tokio::task::JoinSet;

pub(super) async fn activate<F>(
    order: Vec<String>,
    edges: Vec<(String, String)>,
    session: &Session,
    instances: &mut Instances,
    mut initialize: impl FnMut(String, &Instances) -> Option<F>,
) -> Result<(), LoadError>
where
    F: Future<Output = Result<Option<Arc<Instance>>, LoadError>> + Send + 'static,
{
    let mut waiting = BTreeMap::new();
    let mut children = BTreeMap::new();
    for (from, to) in edges {
        *waiting.entry(to.clone()).or_insert(0usize) += 1;
        children.entry(from).or_insert_with(Vec::new).push(to);
    }
    let mut ready: VecDeque<_> = order
        .into_iter()
        .filter(|id| !waiting.contains_key(id))
        .collect();
    let mut jobs = JoinSet::new();
    loop {
        let id = if jobs.len() < BLOCKING_THREADS && !ready.is_empty() {
            let id = ready.pop_front().unwrap();
            if !session.disabled(&id)
                && let Some(work) = initialize(id.clone(), instances)
            {
                jobs.spawn_on(async move { (id, work.await) }, WORKERS.handle());
                continue;
            }
            id
        } else if let Some(done) = jobs.join_next().await {
            let (id, result) = done.map_err(super::worker_error)?;
            eprintln!("activation {} id={} failure={:?}", instances.len(), id, result.as_ref().err().map(|e| e.to_string()));
            match result {
                Ok(Some(instance)) => {
                    instances.insert(id.clone(), instance);
                }
                Ok(None) => {}
                Err(e) if matches!(e.stage.as_str(), "registration" | "on_load") => {
                    session.block_startup(&id, &e.stage);
                }
                Err(e) => return Err(e),
            }
            id
        } else {
            break;
        };
        for child in children.remove(&id).unwrap_or_default() {
            if session.disabled(&id) {
                session.block_startup(&child, &format!("dependency {id}"));
            }
            let count = waiting.get_mut(&child).expect("validated dependency");
            *count -= 1;
            if *count == 0 {
                waiting.remove(&child);
                ready.push_back(child);
            }
        }
    }
    if !waiting.is_empty() {
        return Err(LoadError::input("dependency_cycle", "", "unresolved plan"));
    }
    Ok(())
}
