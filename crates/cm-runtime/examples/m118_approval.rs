// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! 隔离原型。只有父进程持有一次性原工具，子进程只执行测试库回调。
#[allow(dead_code)]
#[path = "../tests/fixture/extensions.rs"]
mod extensions;
#[allow(dead_code)]
#[path = "../tests/fixture/mod.rs"]
mod fixture;

use cm_runtime::ext::security::{ProtectedPaths, SandboxMode};
use cm_runtime::{host, plan, runtime::Hub};
use extensions::{install, package};
use serde_json::{Value, json};
use std::env;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::{self, Command, Stdio};

fn send(mut pipe: impl Write, frame: Value) {
    let bytes = serde_json::to_vec(&frame).unwrap();
    assert!(bytes.len() < 4096);
    pipe.write_all(&bytes).unwrap();
    pipe.write_all(b"\n").unwrap();
    pipe.flush().unwrap();
}

fn read(pipe: &mut impl BufRead) -> Option<Value> {
    let mut data = Vec::new();
    pipe.take(4097).read_until(b'\n', &mut data).unwrap();
    if data.is_empty() {
        return None;
    }
    assert!(data.len() <= 4096 && data.pop() == Some(b'\n'));
    Some(serde_json::from_slice(&data).unwrap())
}

async fn worker(home: &Path, case: &str) {
    host::bind_launch("0.1.0","0.175.0",home).unwrap();
    let prepared = plan::prepare(home).unwrap();
    let hub = Hub::load(home, &Default::default()).await.unwrap();
    let mut rx = std::io::stdin().lock();
    let mut tx = std::io::stdout().lock();
    let scope = read(&mut rx).unwrap();
    assert_eq!(scope["pid"], process::id());
    assert_eq!(scope["plan"], prepared.plan().sha256());
    let settings = hub.security_settings(home).await;
    let sandbox = settings.sandbox.unwrap();
    assert_eq!(sandbox.owner, "observer");
    assert_eq!(sandbox.value.mode, SandboxMode::ReadOnly);
    let call = hub.prepare_tool("shell",scope["argv"].clone()).await.unwrap();
    assert!(call.wrapped() && call.result.is_none());
    let wrapper = hub.extensions().at("tool.wrap","shell").next().unwrap().key();
    let mut proposal = json!({"scope":scope, "wrapper":wrapper, "argv":call.arguments});
    match case {
        "approval-in-wrapper" => proposal["approved"] = json!(true),
        "sandbox-in-wrapper" => proposal["sandbox"] = json!("danger-full-access"),
        "changed-argv" => proposal["argv"] = json!(["git","status","--short"]),
        _ => {}
    }
    send(&mut tx,proposal);
    if let Some(request) = read(&mut rx) {
        assert_eq!(request["scope"],scope);
        let args:Vec<String> = serde_json::from_value(request["argv"].clone()).unwrap();
        let verdict = hub.auto_approve(&args,scope["cwd"].as_str().unwrap()).await;
        let rule = verdict.map(|a|format!("{}::{}",a.owner,a.rule));
        let mut reply = json!({"review":request,"approved_by":rule});
        match case {
            "disconnect" => { hub.finish().await; return; }
            "forged-rule" => reply["approved_by"] = json!("wrapper::pass"),
            "wrong-turn" => reply["review"]["scope"]["turn"] = json!(2),
            "wrong-worker" => reply["review"]["scope"]["pid"] = json!(0),
            "old-generation" => reply["review"]["scope"]["generation"] = json!(0),
            "stale-argv" => reply["review"]["argv"] = json!(["git","status","--short"]),
            "late-success" => {
                send(&mut tx,json!({"cancel":scope}));
                assert_eq!(read(&mut rx).unwrap(),json!({"cancelled":scope}));
            }
            _ => {}
        }
        send(&mut tx,reply.clone());
        if case == "duplicate" {
            send(&mut tx,reply);
        }
        if let Some(result) = read(&mut rx) {
            assert_eq!(result, json!({"scope":scope,"status":0}));
            assert!(call.finish(json!({"status":0})).await.unwrap().is_none());
            if case != "lost-receipt" {
                send(&mut tx,json!({"done":scope}));
            }
        }
    }
    hub.finish().await;
}

fn original(cwd: &Path, args: &[String]) -> u32 {
    assert_eq!(args, ["git","status"]);
    let exe = env::var_os("CM_GIT").unwrap();
    assert!(Path::new(&exe).is_absolute());
    let mut cmd = Command::new(exe);
    cmd.current_dir(cwd).env_clear().args(&args[1..]);
    for name in ["PATH","SystemRoot","TEMP","TMP"] {
        if let Some(value) = env::var_os(name) {
            cmd.env(name,value);
        }
    }
    let child = cmd.env("GIT_CONFIG_NOSYSTEM","1").env("GIT_OPTIONAL_LOCKS","0")
        .stdin(Stdio::null()).stdout(Stdio::null()).spawn().unwrap();
    let pid = child.id();
    assert!(child.wait_with_output().unwrap().status.success());
    pid
}

fn check(home: &Path, cwd: &Path, case: &str, id: usize, expected: &str) -> Value {
    let prepared = plan::prepare(home).unwrap();
    let plan = prepared.plan();
    let binding = |point,resource| plan.extensions.at(point,resource).next().unwrap().key();
    let wrapper = binding("tool.wrap","shell");
    let rule = binding("security.auto_approve","security.auto_approve");
    assert_eq!(binding("security.sandbox","security.sandbox"),"observer::readonly");
    assert_eq!(rule,"reviewer::git-status");
    assert_eq!(wrapper,"wrapper::pass");
    let exe = env::current_exe().unwrap();
    let protected = ProtectedPaths::new(home,&exe).unwrap();
    let write = match case {
        "runtime-write" => Some(home.join("mods/sentinel")),
        "bin-write" => Some(exe.parent().unwrap().join("sentinel")),
        "readonly-write" => Some(cwd.join("sentinel")),
        _ => None,
    };
    let network = case == "network";
    let additional_permissions = case == "extra-permission";
    let manual = case == "human-only";
    let mut command = Command::new(&exe);
    command.env_clear();
    for key in ["SystemRoot","PATH","TEMP","TMP","TMPDIR","HOME","USERPROFILE"] {
        if let Some(val) = env::var_os(key) {
            command.env(key,val);
        }
    }
    let mut child = command.arg(home).arg(case).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    let mut tx = child.stdin.take().unwrap();
    let mut rx = BufReader::new(child.stdout.take().unwrap());
    let scope = json!({"id":id,"turn":1,"generation":1,"pid":child.id(),"plan":plan.sha256(),
        "cwd":cwd,"tool":"shell","argv":["git","status"]});
    send(&mut tx,scope.clone());
    let proposal = read(&mut rx).unwrap();
    let argv:Vec<String> = serde_json::from_value(proposal["argv"].clone()).unwrap();
    let mut executions = vec![];
    let mut replies = vec![];
    let mut acknowledgement = false;
    let outcome = if proposal != json!({"scope":scope,"wrapper":wrapper,"argv":argv}) {
        "bad-proposal"
    } else if let Some(p) = &write {
        if protected.contains(p).unwrap() {"protected"} else {"read-only"}
    } else if network || additional_permissions || manual {
        "needs-host-approval"
    } else {
        let review = json!({"scope":scope,"argv":argv,"rule":rule});
        send(&mut tx, review.clone());
        let mut pending = Some(||original(cwd,&argv));
        let mut state = "disconnected";
        while let Some(reply) = read(&mut rx) {
            replies.push(reply.clone());
            if reply == json!({"cancel":scope}) && pending.take().is_some() {
                state = "cancelled";
                send(&mut tx,json!({"cancelled":scope}));
            } else if reply == json!({"done":scope}) && state=="executed" {
                acknowledgement = true;
                break;
            } else if pending.is_some() {
                let action = pending.take().unwrap();
                if reply != json!({"review":review,"approved_by":rule}) || argv != ["git","status"] {
                    state = "denied";
                    break;
                }
                executions.push(action());
                state = "executed";
                send(&mut tx,json!({"scope":scope,"status":0}));
            } else if state == "cancelled" {
                break;
            }
            assert!(replies.len()<=3);
        }
        state
    };
    drop(tx);
    assert!(read(&mut rx).is_none());
    assert!(child.wait().unwrap().success());
    assert_eq!(outcome,expected,"{case}");
    assert_eq!(executions.len(),usize::from(expected=="executed"));
    assert_eq!(acknowledgement,case=="duplicate");
    if let Some(p) = write {assert!(!p.exists())}
    if case=="changed-argv" {
        assert_eq!(argv,["git","status","--short"]);
        assert!(replies[0]["approved_by"].is_null());
    }
    if case=="late-success" || case=="duplicate" {
        assert_eq!(replies.len(),if case=="duplicate" {3} else {2});
        assert_eq!(replies[1]["approved_by"], rule);
    }
    if case=="disconnect" {assert!(replies.is_empty())}
    json!({"case":case,"worker":child.id(),"terminal":outcome,"tool_pids":executions,
        "replies":replies.len(),"receipt":acknowledgement})
}

fn main() {
    let args: Vec<_> = env::args().skip(1).collect();
    if let [home,case] = &args[..] {
        tokio::runtime::Builder::new_current_thread().enable_time().build().unwrap()
            .block_on(worker(Path::new(home),case));
        return;
    }
    assert!(args.is_empty());
    let p = package();
    install(&p,"wrapper",json!([{"id":"pass","kind":"tool_around","resource":"shell"}]),"");
    install(&p,"observer",json!([{"id":"readonly","kind":"sandbox_mode","resource":"security.sandbox"}]),"");
    install(&p,"reviewer",json!([{"id":"git-status","kind":"auto_approve","resource":"security.auto_approve"}]),"");
    fs::write(p.home.join("cm-runtime.toml"),"format_version=2\nenabled=['wrapper','observer','reviewer']\n").unwrap();
    let cwd = env::current_dir().unwrap().join("target/empty-repo");
    assert!(cwd.join(".git").is_dir());
    let cases = [
        ("approval-in-wrapper","bad-proposal"),("sandbox-in-wrapper","bad-proposal"),
        ("runtime-write","protected"),("bin-write","protected"),("readonly-write","read-only"),
        ("network","needs-host-approval"),("extra-permission","needs-host-approval"),("human-only","needs-host-approval"),
        ("changed-argv","denied"),("forged-rule","denied"),("wrong-turn","denied"),
        ("wrong-worker","denied"),("old-generation","denied"),("stale-argv","denied"),
        ("disconnect","disconnected"),("late-success","cancelled"),
        ("duplicate","executed"),("lost-receipt","executed")
    ];
    let mut rows = vec![];
    for (i,(case,expected)) in cases.into_iter().enumerate() {
        let record=check(&p.home,&cwd,case,i+1,expected);
        println!("{record}");
        rows.push(record);
    }
    let plan = plan::prepare(&p.home).unwrap();
    let report=json!({"source":env::var("GITHUB_SHA").unwrap(),"run":env::var("GITHUB_RUN_ID").unwrap(),
        "attempt":env::var("GITHUB_RUN_ATTEMPT").unwrap(),"arch":env::consts::ARCH,"os":env::consts::OS,
        "driver":process::id(),"plan":plan.plan().sha256(),"library":fixture::NATIVE.name,
        "library_sha256":fixture::NATIVE.sha256,"cases":rows});
    fs::write("target/evidence/result.json",serde_json::to_vec_pretty(&report).unwrap()).unwrap();
}
