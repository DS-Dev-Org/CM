// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! 每个观察者独立合批。生产者只把文本追加到待处理缓冲区，最终显示在后台完成。
use super::content::{MessageId, Revision};
use crate::plan::{Binding, Extensions};
use crate::runtime::{Hub, Turn};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "kebab-case")]
pub enum StreamMode {
    OriginalThenReplace,
    Placeholder,
}

impl Extensions {
    pub fn stream_mode(&self) -> Option<StreamMode> {
        self.bindings
            .iter()
            .filter(|b| b.active && b.resource() == "assistant")
            .filter_map(|b| b.contribution.stream)
            .reduce(|left, right| {
                if right == StreamMode::Placeholder {
                    right
                } else {
                    left
                }
            })
    }
}

const BATCH_BYTES: usize = 4096;
const BATCH_WINDOW: Duration = Duration::from_millis(40);
struct Observer {
    pending: Arc<Mutex<String>>,
    signal: mpsc::Sender<()>,
    task: JoinHandle<Result<(), String>>,
}

pub struct Stream {
    observers: Vec<Observer>,
}

impl Stream {
    pub fn push(&self, delta: &str) {
        if delta.is_empty() {
            return;
        }
        for observer in &self.observers {
            let mut pending = observer.pending.lock().unwrap();
            // 生产者不会在慢回调上排队。最终文本始终另行完整交付。
            if pending.len().saturating_add(delta.len())
                <= (cm_abi::MAX_RESOURCE_BYTES / 2) as usize
            {
                pending.push_str(delta);
            }
            let _ = observer.signal.try_send(());
        }
    }
    pub async fn finish(self) -> Result<(), String> {
        let mut tasks = Vec::new();
        for o in self.observers {
            drop(o.signal);
            tasks.push(o.task);
        }
        for task in tasks {
            task.await.map_err(|e| e.to_string())??;
        }
        Ok(())
    }
}

impl Observer {
    fn start(hub: &Hub, id: Arc<MessageId>, b: Binding) -> Self {
        let pending = Arc::new(Mutex::new(String::new()));
        let bytes = Arc::clone(&pending);
        let (signal, mut rx) = mpsc::channel::<()>(1);
        let thread = hub.thread();
        let task = tokio::spawn(async move {
            let turn = thread.turn();
            while rx.recv().await.is_some() {
                if bytes.lock().unwrap().len() < BATCH_BYTES && !rx.is_closed() {
                    tokio::time::sleep(BATCH_WINDOW).await;
                }
                let text = std::mem::take(&mut *bytes.lock().unwrap());
                if !text.is_empty() {
                    let frame = json!({"id":id.as_ref(),"point":b.point,"kind":"assistant","phase":"batch","text":text});
                    turn.invoke::<serde_json::Value>(&b, frame).await?;
                }
            }
            Ok(())
        });
        Self {
            pending,
            signal,
            task,
        }
    }
}

impl Hub {
    pub fn observe(&self, id: MessageId) -> Stream {
        let id = Arc::new(id);
        let observers = self
            .extensions()
            .bindings
            .iter()
            .filter(|b| b.active && b.contribution.stream.is_some())
            .map(|b| Observer::start(self, Arc::clone(&id), b.clone()))
            .collect();
        Stream { observers }
    }
}

impl Turn {
    pub async fn display(&self, id: &MessageId, record: &Revision) -> Result<Revision, String> {
        let mut shown = record.clone();
        shown
            .apply(self, id, "display.rewrite", &record.kind, None)
            .await?;
        Ok(shown)
    }
}
