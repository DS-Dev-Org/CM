// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! UI 操作回到现有的 AppEvent 队列。慢的显示回调和流观察者各自独立运行。
use super::{MessageId, Revision, Saved, hub};
use crate::commands::Reply;
use cm_cli::runtime::ext::display::{Stream, StreamMode};
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex};
use tokio::task::JoinHandle;

pub(crate) fn key_name(event: KeyEvent) -> Option<String> {
    if event.kind == KeyEventKind::Release {
        return None;
    }
    let KeyCode::Char(letter) = event.code else {
        return None;
    };
    let mut key = String::new();
    for (flag, name) in [
        (KeyModifiers::CONTROL, "ctrl+"),
        (KeyModifiers::ALT, "alt+"),
        (KeyModifiers::SHIFT, "shift+"),
    ] {
        if event.modifiers.contains(flag) {
            key.push_str(name)
        }
    }
    if key.is_empty() {
        return None;
    }
    key.push(letter.to_ascii_lowercase());
    Some(key)
}

pub fn shortcut(event: KeyEvent) -> Option<String> {
    let key = key_name(event)?;
    hub()?.extensions().at("input.edit", &key).next()?;
    Some(key)
}

pub fn edit<W: 'static>(
    key: String,
    draft: String,
    send: impl FnOnce(Reply<W>) + Send + 'static,
    apply: fn(&mut W, &str, Result<String, String>),
) {
    let Some(hub) = hub() else { return };
    tokio::spawn(async move {
        let thread = hub.thread();
        let result = thread.turn().edit_input(&key, &draft).await.map(|r| r.text);
        send(Reply(Box::new(move |w| apply(w, &draft, result))));
    });
}

type Listener = Arc<dyn Fn(String, Option<String>) + Send + Sync>;
type Key = (String, String);
#[derive(Default)]
struct View {
    send: Option<Listener>,
    messages: VecDeque<Saved>,
    title: Option<(String, String)>,
    restored: Vec<Saved>,
    waiting: BTreeMap<Key, tokio::sync::oneshot::Sender<Revision>>,
    finishing: BTreeMap<Key, JoinHandle<Result<(), String>>>,
}

static VIEWS: Mutex<BTreeMap<String, View>> = Mutex::new(BTreeMap::new());

pub fn listen<W: 'static>(
    thread: String,
    send: impl Fn(Reply<W>) + Send + Sync + 'static,
    render: fn(&mut W, &str, String, Option<String>),
) {
    let mut views = VIEWS.lock().unwrap();
    views.retain(|key, view| *key == thread || view.send.is_none());
    let view = views.entry(thread.clone()).or_default();
    view.send = Some(Arc::new(move |text, alt| {
        let thread = thread.clone();
        send(Reply(Box::new(move |w| render(w, &thread, text, alt))))
    }));
    let restored = std::mem::take(&mut view.restored);
    drop(views);
    for item in restored {
        show(item)
    }
}

pub(super) fn notice(thread: &str, text: String, alternate: Option<String>) {
    let send = VIEWS
        .lock()
        .unwrap()
        .get(thread)
        .and_then(|v| v.send.clone());
    if let Some(send) = send {
        send(text, alternate);
    }
}

fn show(value: Saved) {
    tokio::spawn(async move {
        let shown = display(&value.id, &value.revision).await;
        if shown.changes.is_empty() {
            return;
        }
        let label = format!("[{} · {}]", shown.kind, shown.label());
        let (text, other) = if shown.kind == "user"
            && !shown.changes.iter().any(|a| a.layer == "display.rewrite")
        {
            (label.clone(), shown.text)
        } else {
            (format!("{}\n\n{label}", shown.text), shown.original)
        };
        notice(&value.id.thread, text, Some(format!("{other}\n\n{label}")));
    });
}

// 自动标题由另一个临时会话请求。它沿用提交时的译文，不能把界面保留的原文再发出去。
pub fn title_input(thread: &str, source: &str) -> String {
    let mut views = VIEWS.lock().unwrap();
    if let Some(view) = views.get_mut(thread)
        && let Some((original, submitted)) = view.title.take()
        && original.trim() == source.trim()
    {
        return submitted;
    }
    source.to_owned()
}

pub(super) fn remember(thread: &str, mut saved: Vec<Saved>, replay: bool) {
    let mut views = VIEWS.lock().unwrap();
    let Some(view) = (if replay {
        Some(views.entry(thread.into()).or_default())
    } else {
        views.get_mut(thread)
    }) else {
        return;
    };
    if !replay && saved.first().is_some_and(|v| v.revision.kind == "user") {
        view.title = saved
            .iter()
            .any(|v| !v.revision.changes.is_empty())
            .then(|| {
                (
                    saved
                        .iter()
                        .map(|v| v.revision.original.as_str())
                        .collect::<Vec<_>>()
                        .join(" "),
                    saved
                        .iter()
                        .map(|v| v.revision.text.as_str())
                        .collect::<Vec<_>>()
                        .join(" "),
                )
            });
    }
    // 一个上游条目可能由多个文本段组成，转录视图会把它们拼成一条消息。
    if saved.len() > 1 && saved[0].revision.kind == "assistant" {
        let rest = saved.split_off(1);
        let joined = &mut saved[0].revision;
        for value in rest {
            joined.original.push_str(&value.revision.original);
            joined.text.push_str(&value.revision.text);
            for change in value.revision.changes {
                if !joined.changes.contains(&change) {
                    joined.changes.push(change);
                }
            }
        }
    }
    for mut value in saved {
        value.id.thread = thread.to_owned();
        if value.revision.kind == "assistant" {
            let key = (value.id.turn.clone(), value.id.item.clone());
            if let Some(sender) = view.waiting.remove(&key) {
                let _ = sender.send(value.revision);
            } else if !value.revision.changes.is_empty() || (!replay && content_handler()) {
                view.messages.push_back(value);
            }
        } else if !value.revision.changes.is_empty()
            || hub().is_some_and(|h| {
                h.extensions()
                    .at("display.rewrite", &value.revision.kind)
                    .next()
                    .is_some()
            })
        {
            if view.send.is_some() {
                show(value)
            } else {
                view.restored.push(value);
            }
        }
    }
}

async fn display(id: &MessageId, revision: &Revision) -> Revision {
    if let Some(hub) = hub() {
        let owner = hub.thread();
        match owner.turn().display(id, revision).await {
            Ok(shown) => return shown,
            Err(e) => notice(&id.thread, format!("Display failed · {e}"), None),
        }
    }
    revision.clone()
}

#[derive(Default)]
pub struct Output(Option<(MessageId, Stream)>);
impl Output {
    pub fn push(&mut self, thread: &str, turn: &str, item: &str, delta: &str) {
        let Some(hub) = hub() else { return };
        if self.0.as_ref().is_some_and(|(id, _)| id.item != item) {
            self.finish();
        }
        if self.0.is_none() {
            let id = MessageId {
                thread: thread.into(),
                turn: turn.into(),
                item: item.into(),
            };
            let stream = hub.observe(id.clone());
            self.0 = Some((id, stream));
        }
        if let Some((_, stream)) = &self.0 {
            stream.push(delta)
        }
    }
    pub fn finish(&mut self) {
        if let Some((id, stream)) = self.0.take() {
            let task = tokio::spawn(stream.finish());
            if let Some(view) = VIEWS.lock().unwrap().get_mut(&id.thread) {
                view.finishing.retain(|_, v| !v.is_finished());
                view.finishing.insert((id.turn, id.item), task);
            }
        }
    }
}

pub fn placeholder() -> bool {
    hub().is_some_and(|h| h.extensions().stream_mode() == Some(StreamMode::Placeholder))
}

fn content_handler() -> bool {
    hub().is_some_and(|h| {
        h.extensions()
            .at("content.rewrite", "assistant")
            .next()
            .is_some()
    })
}

pub fn complete<W: 'static>(
    thread: String,
    key: &Key,
    message: &str,
    replay: bool,
    send: impl FnOnce(Reply<W>) + Send + 'static,
    render: fn(&mut W, &str, Key, String, Option<String>),
) -> bool {
    let mut views = VIEWS.lock().unwrap();
    let Some(view) = views.get_mut(&thread) else {
        return false;
    };
    let pos = view
        .messages
        .iter()
        .position(|r| r.id.turn == key.0 && r.id.item == key.1)
        .or_else(|| {
            view.messages.iter().position(|r| {
                r.id.turn == key.0 && (r.revision.text == message || r.revision.original == message)
            })
        });
    let revision = pos
        .and_then(|i| view.messages.remove(i))
        .map(|s| s.revision);
    // 实时完成通知可能先于写历史。只让后台显示任务等待同一条目的内容结果。
    let wait = if !replay && revision.is_none() && content_handler() {
        let (tx, rx) = tokio::sync::oneshot::channel();
        view.waiting.retain(|_, tx| !tx.is_closed());
        view.waiting.insert(key.clone(), tx);
        Some(rx)
    } else {
        None
    };
    let pending = view.finishing.remove(key);
    drop(views);
    if revision.is_none() && !hub().is_some_and(|h| h.extensions().stream_mode().is_some()) {
        return false;
    }
    let revision = revision.unwrap_or_else(|| Revision::new("assistant", message));
    let key = key.clone();
    let id = MessageId {
        thread,
        turn: key.0.clone(),
        item: key.1.clone(),
    };
    tokio::spawn(async move {
        if let Some(job) = pending
            && let Ok(Err(e)) = job.await
        {
            notice(&id.thread, e, None);
        }
        let revision = if let Some(wait) = wait {
            match tokio::time::timeout(std::time::Duration::from_secs(30), wait).await {
                Ok(Ok(committed)) => committed,
                _ => revision,
            }
        } else {
            revision
        };
        let shown = display(&id, &revision).await;
        let (text, alt) = if shown.changes.is_empty() {
            (shown.text, None)
        } else {
            (
                format!("{}\n\n[{}]", shown.text, shown.label()),
                Some(format!(
                    "{}\n\n[Original · {}]",
                    shown.original,
                    shown.label()
                )),
            )
        };
        send(Reply(Box::new(move |w| {
            render(w, &id.thread, key, text, alt)
        })));
    });
    true
}

pub fn toggle<T>(
    key: KeyEvent,
    cells: &[Arc<T>],
    flip: impl Fn(&T) -> Option<Arc<T>>,
) -> Option<Vec<Arc<T>>>
where
    T: ?Sized,
{
    if key.code != KeyCode::Char('o') || !key.modifiers.is_empty() {
        return None;
    }
    let mut changed = false;
    let cells = cells
        .iter()
        .map(|cell| match flip(cell) {
            Some(next) => {
                changed = true;
                next
            }
            None => Arc::clone(cell),
        })
        .collect();
    changed.then_some(cells)
}
