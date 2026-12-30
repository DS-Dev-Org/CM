// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! 同一测试驱动分别直载、启动一个共享进程或逐个启动工作进程。
#[path = "../../../benchmarks/native/pipe.rs"]
mod pipe;

use cm_runtime::{
    config,
    ext::content::MessageId,
    host,
    runtime::{Hub, Thread, Turn},
};
use serde_json::json;
use std::{
    env,
    io::{self, BufReader, Write},
    path::{Path, PathBuf},
    process::{Child, ChildStdout, Command, Stdio},
    time::Instant,
};

type Roles = Vec<(String, String)>;
type Reply = (String, Vec<String>);

struct Local {
    rt: tokio::runtime::Runtime,
    hubs: Vec<(Hub, Thread, Turn)>,
}

impl Local {
    fn load(roles: &Roles) -> Self {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        let mut hubs = vec![];
        for start in (0..roles.len().max(1)).step_by(25) {
            let part = &roles[start..(start + 25).min(roles.len())];
            let home = env::current_dir()
                .unwrap()
                .join(part.first().map_or("empty", |v| v.0.as_str()));
            host::bind_launch("0.1.0", "0.175.0", &home).unwrap();
            let hub = rt
                .block_on(Hub::load(&home, &config::Options::default()))
                .unwrap();
            let ext = hub.extensions();
            assert_eq!(ext.bindings.len(), part.len());
            assert!(ext.bindings.iter().all(|b| b.active));
            assert_eq!(
                ext.at("input.submit", "input.submit").count(),
                part.iter().filter(|(_, r)| r != "tool-result").count()
            );
            let thread = hub.thread();
            let turn = thread.turn();
            hubs.push((hub, thread, turn));
        }
        Self { rt, hubs }
    }

    fn submit(&self, mut text: String) -> Reply {
        let mut owners = vec![];
        for (_, _, turn) in &self.hubs {
            let revision = self
                .rt
                .block_on(turn.submit_input(&MessageId::default(), &text))
                .unwrap();
            assert_eq!(revision.original, text);
            assert_eq!(revision.kind, "user");
            text = revision.text;
            for c in revision.changes {
                assert_eq!(c.layer, "input.submit");
                owners.push(c.mod_id);
            }
        }
        (text, owners)
    }

    fn reload(&mut self) {
        let (hub, thread, turn) = &mut self.hubs[0];
        turn.cancel();
        let retired = hub.retired_count();
        hub.request_reload();
        let _boundary = self.rt.block_on(hub.begin_turn());
        assert_eq!(
            hub.retired_count(),
            retired + 1,
            "{}",
            hub.lifecycle_status()
        );
        *thread = hub.thread();
        *turn = thread.turn();
    }
}

struct Remote {
    child: Child,
    reader: BufReader<ChildStdout>,
    listens: bool,
    killed: bool,
}

impl Remote {
    fn start(exe: &Path, roles: &[(String, String)]) -> Self {
        let mut command = if let Some(loader) = env::var_os("M118_LOADER") {
            let loader = PathBuf::from(loader);
            assert!(loader.is_absolute());
            let mut command = Command::new(&loader);
            command
                .arg("--library-path")
                .arg(loader.parent().unwrap())
                .arg(exe);
            command
        } else {
            Command::new(exe)
        };
        let mut child = command
            .arg(serde_json::to_string(roles).unwrap())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut reader = BufReader::new(child.stdout.take().unwrap());
        assert_eq!(pipe::receive(&mut reader).as_deref(), Some("ready"));
        Self {
            child,
            reader,
            killed: false,
            listens: roles.iter().any(|(_, r)| r != "tool-result"),
        }
    }

    fn request(&mut self, input: &str) -> String {
        let tx = self.child.stdin.as_mut().unwrap();
        writeln!(tx, "{input}").unwrap();
        tx.flush().unwrap();
        pipe::receive(&mut self.reader).expect("lost worker")
    }
}

impl Drop for Remote {
    fn drop(&mut self) {
        self.child.stdin.take();
        let status = self.child.wait().unwrap();
        assert!(
            status.success() || self.killed || std::thread::panicking(),
            "worker {status}"
        );
    }
}

fn main() {
    let arg = env::args().nth(1).unwrap();
    if arg.starts_with('[') {
        let mut local = Local::load(&serde_json::from_str(&arg).unwrap());
        pipe::serve(|input| {
            if input == ":reload" {
                local.reload();
                "reloaded".into()
            } else {
                serde_json::to_string(&local.submit(input.to_owned())).unwrap()
            }
        });
        return;
    }
    let mut roles: Roles = serde_json::from_str(&env::args().nth(2).unwrap()).unwrap();
    let exe = env::args_os()
        .nth(3)
        .map(PathBuf::from)
        .unwrap_or_else(|| env::current_exe().unwrap());
    assert!(exe.is_absolute());
    let mut local = None;
    let mut workers: Vec<Remote> = vec![];
    match arg.as_str() {
        "A" => local = Some(Local::load(&roles)),
        "B1" if roles.is_empty() => (),
        "B1" => workers.push(Remote::start(&exe, &roles)),
        "B2" | "C" => {
            for single in roles.chunks(1) {
                workers.push(Remote::start(&exe, single));
            }
        }
        _ => panic!("bad topology"),
    }
    let ids = |group: &[Remote]| group.iter().map(|w| w.child.id()).collect::<Vec<_>>();
    pipe::respond(&json!({"pids":ids(&workers)}).to_string());
    let mut input = io::stdin().lock();
    while let Some(op) = pipe::receive(&mut input) {
        match op.as_str() {
            "reload" => {
                let started = Instant::now();
                roles[0].1 = if roles[0].1 == "tool-result" {
                    "translate"
                } else {
                    "suffix"
                }
                .into();
                if let Some(hub) = &mut local {
                    hub.reload();
                } else if arg == "C" {
                    workers[0] = Remote::start(&exe, &roles[..1]);
                } else {
                    assert_eq!(workers[0].request(":reload"), "reloaded");
                    workers[0].listens = true;
                }
                pipe::respond(
                    &json!({"ns":started.elapsed().as_nanos(),"pids":ids(&workers)}).to_string(),
                );
            }
            "fault" => {
                let mut victim = workers.remove(0);
                let started = Instant::now();
                victim.child.kill().unwrap();
                victim.killed = true;
                assert!(pipe::receive(&mut victim.reader).is_none());
                let status = victim.child.wait().unwrap();
                let elapsed = started.elapsed().as_nanos();
                assert!(!status.success());
                for w in &mut workers {
                    assert_eq!(w.request(":ping"), "pong");
                }
                pipe::respond(
                    &json!({"ns":elapsed,"lost":victim.child.id(),
                    "survivors":ids(&workers),"status":status.to_string()})
                    .to_string(),
                );
                break;
            }
            "sample" | "verify" => {
                let mut samples = Vec::new();
                let mut replies = Vec::new();
                let mut trips = 0;
                let mut bytes = 0;
                let repeats = if op == "sample" { 101 } else { 1 };
                for _ in 0..repeats {
                    let mut text = String::from("你好世界");
                    let mut owners = vec![];
                    let start = Instant::now();
                    if let Some(hub) = &local {
                        (text, owners) = hub.submit(text);
                    } else {
                        for worker in workers.iter_mut().filter(|w| w.listens) {
                            let answer = worker.request(&text);
                            bytes += text.len() + answer.len() + 2;
                            trips += 1;
                            let (next, changes): Reply = serde_json::from_str(&answer).unwrap();
                            text = next;
                            owners.extend(changes);
                        }
                    }
                    samples.push(start.elapsed().as_nanos());
                    replies.push((text, owners));
                }
                assert!(replies.iter().all(|r| *r == replies[0]));
                pipe::respond(
                    &json!({"reply":replies[0],"samples":samples,"ipc":trips,"bytes":bytes})
                        .to_string(),
                );
            }
            _ => panic!("bad control"),
        }
    }
}
