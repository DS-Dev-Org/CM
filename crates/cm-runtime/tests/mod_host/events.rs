// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

use super::*;
use cm_runtime::ext::content::{MessageId, Revision};
use cm_runtime::ext::security::ProtectedPaths;
use serde_json::Value;

impl Peer {
    fn input(&mut self, text: &str, want: &str) -> (Vec<String>, Option<Revision>) {
        let chain = self.listeners.at("input.submit", "input.submit");
        let Some(first) = chain.first() else {
            return (vec![], Some(Revision::new("user", text)));
        };
        let id = MessageId {
            thread: "thread".into(),
            turn: self.turn.to_string(),
            item: self.handle.to_string(),
        };
        let bytes = serde_json::to_vec(&(id, text)).unwrap();
        let mut h = self.header("input", &first.owner, &first.contribution.id);
        h.size = bytes.len() as u64;
        self.handle += 1;
        let mut timer = (text == "timed").then(|| h.for_binding(&self.plan, &chain[1]));
        let result = self.exchange(&h, &bytes, want, |reply, data| {
            assert_eq!(reply.status, "timer");
            let expected = timer.take().expect("unexpected callback");
            assert_eq!(expected.owner, "translator");
            assert_eq!(reply.request, expected);
            assert_eq!(data, [105_u64.to_le_bytes(), 10_u64.to_le_bytes()].concat());
            thread::sleep(Duration::from_millis(10));
            ("fired", 105_u64.to_le_bytes().to_vec())
        });
        assert!(timer.is_none());
        serde_json::from_slice(&result).unwrap()
    }

    fn tool(
        &mut self,
        name: &str,
        want: &str,
        original: impl FnOnce(&Header, &Reply, &[u8]) -> Option<Value>,
    ) -> Option<Value> {
        let first = self.listeners.tool(name)?;
        let bytes = br#"{"path":"unapproved.txt"}"#;
        let mut h = self.header("tool", &first.owner, &first.contribution.id);
        h.size = bytes.len() as u64;
        self.handle += 1;
        let mut original = Some(original);
        let result = self.exchange(&h, bytes, want, |reply, data| {
            assert_eq!(reply.status, "original");
            let Some(action) = original.take() else {
                return ("denied", vec![]);
            };
            match action(&h, reply, data) {
                Some(value) => ("executed", serde_json::to_vec(&value).unwrap()),
                None => ("denied", vec![]),
            }
        });
        Some(if result.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&result).unwrap()
        })
    }
}

#[test]
fn fifty_mods_one_trip_and_early_stop() {
    if !inside() {
        return;
    }
    let p = extensions::package();
    let mut ids: Vec<String> = vec!["formatter".into(), "translator".into(), "checker".into()];
    ids.extend((0..47).map(|n| format!("observer-{n}")));
    for id in &ids {
        let mut entries =
            vec![json!({"id":"count","kind":"service","resource":format!("{id}/count")})];
        let mut extra = "";
        let listener =
            |name: &str| json!({"id":name,"kind":"input_rewrite","resource":"input.submit"});
        match id.as_str() {
            "checker" => entries.push(listener("check")),
            "translator" => {
                extra = "[dependencies]\nchecker='^1'";
                let mut entry = listener("translate");
                entry["before"] = json!(["formatter"]);
                entries.push(entry);
            }
            "formatter" => {
                let mut entry = listener("suffix");
                entry["after"] = json!(["checker"]);
                entries.push(entry);
            }
            _ => {}
        }
        extensions::install(&p, id, Value::Array(entries), extra);
    }
    let config = p.home.join("cm-runtime.toml");
    let enabled = format!("format_version=2\nenabled={ids:?}\n");
    fs::write(
        &config,
        format!("{enabled}[order]\n'input.submit'=['formatter','translator']\n"),
    )
    .unwrap();
    let ordered = prepare(&p.home).unwrap();
    assert_eq!(
        ordered.plan().phases["input.submit"],
        [
            "checker::check",
            "formatter::suffix",
            "translator::translate"
        ]
    );
    drop(ordered);
    fs::write(&config, enabled).unwrap();
    let translated = cfg!(all(target_os = "macos", target_arch = "x86_64"))
        && Command::new("/usr/bin/arch")
            .args([
                "-x86_64",
                "/usr/sbin/sysctl",
                "-in",
                "sysctl.proc_translated",
            ])
            .output()
            .is_ok_and(|out| out.status.success() && out.stdout == b"1\n");
    let timeout = if translated {
        Duration::from_secs(60)
    } else {
        TIMEOUT
    };
    let mut peer = connect_with_timeout(&p.home, false, timeout);
    assert_eq!(peer.plan.mods.len(), 50);
    for id in &ids {
        assert_eq!(
            peer.listeners.at("service", &format!("{id}/count")).len(),
            1
        );
    }
    let order = [
        "checker::check",
        "translator::translate",
        "formatter::suffix",
    ];
    let (trace, result) = peer.input("你好世界", "ok");
    assert_eq!(trace, order);
    assert_eq!(peer.frames, [1, 1]);
    let revision = result.unwrap();
    assert_eq!(revision.original, "你好世界");
    assert_eq!(revision.text, "Hello world!");
    assert_eq!(
        revision.label(),
        "input.submit · translator, input.submit · formatter"
    );
    let (stop, result) = peer.input("reject", "cancelled");
    assert_eq!(stop, ["checker::check"]);
    assert!(result.is_none());
    assert_eq!(peer.frames, [2, 2]);
    let (resumed, result) = peer.input("timed", "ok");
    assert_eq!(resumed, order);
    assert_eq!(result.unwrap().text, "Hello world!");
    assert_eq!(peer.frames, [4, 4]);
    for id in &ids {
        let want = match id.as_str() {
            "checker" => b"3/0",
            "translator" | "formatter" => b"2/0",
            _ => b"0/0",
        };
        assert_eq!(
            peer.request("event", id, "count", b"read-count", "ok"),
            want,
            "{id}"
        );
    }
    eprintln!(
        "event proof worker={} mods={} order={trace:?} pure=1/1 stop={stop:?} timer=1 idle=47",
        peer.child.0.id(),
        ids.len()
    );
    peer.close(0);
    complete();
}

#[test]
fn listeners_reload_and_host_owns_original() {
    if !inside() {
        return;
    }
    let p = extensions::package();
    for (owner, id, kind, name) in [
        ("reader", "read-file", "tool_around", "read"),
        ("impostor", "forge", "tool_around", "list"),
        ("first", "version-one", "tool_replacement", "view_image"),
        ("second", "version-two", "tool_replacement", "view_image"),
    ] {
        extensions::install(
            &p,
            owner,
            json!([{"id":id,"kind":kind,"resource":name}]),
            "",
        );
    }
    let mut peer = connect(&p.home, false);
    let bindings = &peer.plan.extensions.bindings;
    assert!(Listeners::new(&peer.plan, &[]).is_err());
    assert!(Listeners::new(&peer.plan, &vec![true; bindings.len()]).is_err());
    let never =
        |_: &Header, _: &Reply, _: &[u8]| -> Option<Value> { panic!("unexpected original") };
    let (trace, result) = peer.input("untouched", "ok");
    assert!(trace.is_empty());
    assert_eq!(result.unwrap().text, "untouched");
    assert!(peer.tool("view_image", "ok", never).is_none());
    assert_eq!(peer.frames, [0, 0]);
    assert_eq!(peer.tool("list", "failed", never), Some(Value::Null));

    let cwd = cm_test_support::TempHome::new().unwrap();
    let file = cwd.path().join("approved.txt");
    fs::write(&file, "parent result").unwrap();
    let protected = ProtectedPaths::new(&p.home, &env::current_exe().unwrap()).unwrap();
    let permitted = |scope: &Header, reply: &Reply, args: &Value| {
        reply.request == *scope
            && scope.owner == "reader"
            && scope.contribution == "read-file"
            && args == &json!({"path":"approved.txt"})
            && !protected.contains(&file).unwrap()
    };
    let mut reads = 0;
    let result = peer.tool("read", "ok", |scope, reply, bytes| {
        let args: Value = serde_json::from_slice(bytes).unwrap();
        let mut forged = scope.clone();
        forged.owner = "impostor".into();
        assert!(!permitted(&forged, reply, &args));
        let mut expired = scope.clone();
        expired.turn += 1;
        assert!(!permitted(&expired, reply, &args));
        assert!(!permitted(
            scope,
            reply,
            &json!({"path":"approved.txt","approved":true})
        ));
        assert!(!permitted(scope, reply, &json!({"path":"../mods/private"})));
        assert!(permitted(scope, reply, &args));
        reads += 1;
        Some(json!(fs::read_to_string(&file).unwrap()))
    });
    assert_eq!(result, Some(json!("parent result")));
    assert_eq!(reads, 1);
    assert_eq!(peer.frames, [3, 3]);
    assert_eq!(
        peer.tool("read", "denied", |_, _, _| None),
        Some(Value::Null)
    );
    let mut stale = peer.header("tool", "reader", "read-file");
    fs::write(
        p.home.join("cm-runtime.toml"),
        "format_version=2\nenabled=['reader','first','second']\n[exclusive]\n'tool.replace:view_image'='second'\n",
    )
    .unwrap();
    peer.reload("reader", "read-file");
    stale.handle = peer.handle;
    peer.send(&stale, &[], "rejected");
    assert!(peer.tool("list", "ok", never).is_none());
    let selected = peer.tool("view_image", "ok", never).unwrap();
    assert_eq!(selected, json!({"message":"CM-LIVE-TWO"}));
    eprintln!(
        "tool proof worker={} empty=0/0 unselected=0/0 reads={reads} denied=1 forged=failed selected=second",
        peer.child.0.id()
    );
    peer.close(0);
    complete();
}
