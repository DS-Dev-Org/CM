"""只修改固定基线的临时源码。锚点漂移或重名时停止。"""

from pathlib import Path

RUNTIME = Path("crates/cm-runtime")
ABI = Path("crates/codex-modloader-abi")
MOD = Path("tests/mods/example-tool/src/lib.rs")
CACHE = Path("xtask/src/ci/cache.rs")
SITE = 'eprintln!("FC_AT {}:{}:", file!(), line!() + 1);'


def edit(file, old, new):
    text = file.read_text()
    if text.count(old) != 1:
        raise ValueError(f"{file} expected one anchor: {old[:50]!r}")
    file.chmod(0o600)
    try:
        file.write_text(text.replace(old, new))
    finally:
        file.chmod(0o400)


def compare(file, start, end, setup, alternative, *, changes=(), target=None):
    """保留原断言，只提取共用的实测值。每个进程只进入一侧。"""
    text = file.read_text()
    offset = text.index(start)
    block = text[offset:text.index(end, offset + len(start))]
    original = block
    for before, after in changes:
        if original.count(before) != 1:
            raise ValueError(f"{file} expected one expression: {before!r}")
        original = original.replace(before, after)
    if target:
        if original.count(target) != 1:
            raise ValueError(f"{file} expected one assertion: {target!r}")
        original = original.replace(target, SITE + "\n" + target)
    else:
        original = SITE + "\n" + original
    edit(file, block, f"""{setup}
    if std::env::var_os("FC_REPLACEMENT").is_some() {{
        {SITE}
        assert!({alternative});
    }} else {{
        {original}
    }}
    eprintln!("FC_DONE");""")


def inject():
    # 实际进了动态库才能发出这些事件。不要以 LoadError 的自报字段替代。
    for anchor, event in [
        ("let init = unsafe { &*init };", "entry"),
        ("unsafe fn fail_load(context: *mut c_void, raw: *const Request) {", "load"),
    ]:
        edit(MOD, anchor, anchor + f'\n    eprintln!("FC_EVENT {event}");')
    edit(MOD, 'b"failed" => finish(request.handle, Status::Failed as u32, b""),',
         'b"failed" => { eprintln!("FC_EVENT failed"); finish(request.handle, Status::Failed as u32, b"") },')

    layout = ABI / "tests/c_layout.rs"
    fields = "  uint32_t foreground;\n  uint32_t background;"
    edit(ABI / "include/cm_mod.h", fields, """#if defined(FC_BAD_HEADER)
#error FC_EXPECTED_C_FAILURE
#elif defined(FC_SWAP)
  uint32_t background;
  uint32_t foreground;
#else
""" + fields + "\n#endif")
    edit(layout, "command.current_dir(path);", '''command.current_dir(path);
    match std::env::var("FC_FAULT").as_deref() {
        Ok("offsets") => { command.arg("-DFC_SWAP"); }
        Ok("compile") => { command.arg("-DFC_BAD_HEADER"); }
        _ => {}
    }''')
    edit(layout, "succeeded(command.output().unwrap());",
         'succeeded(command.output().unwrap()); eprintln!("FC_COMPILED");')
    edit(layout, "let actual = layout.lines().collect::<Vec<_>>();",
         '''if std::env::var("FC_FAULT").as_deref() == Ok("skip") { return; }
    let actual = layout.lines().collect::<Vec<_>>();''')
    edit(ABI / "tests/layout.c", "#include <stdio.h>", "#include <stdio.h>\n#include <stdlib.h>")
    edit(ABI / "tests/layout.c", "int main(void) {",
         'int main(void) {\n    if (getenv("FC_EXIT")) return 37;')
    compare(layout, "for (c, rust) in actual.into_iter().zip(expected)", "\n}",
            '''let fields = if actual.contains(&"CellStyle.foreground 0 4")
                    && actual.contains(&"CellStyle.background 4 4") { "correct" }
                else if actual.contains(&"CellStyle.foreground 4 4")
                    && actual.contains(&"CellStyle.background 0 4") { "swapped" }
                else { "unknown" };
            eprintln!("FC_OBS stage=layout code={} type_ok={}", fields, actual.contains(&"CellStyle 12 4"));''',
            'actual.iter().zip(&expected).all(|(c, rust)| rust.contains(\'.\') || *c == rust.as_str())',
            target="assert_eq!(c, rust,")

    manifest = RUNTIME / "src/manifest/mod.rs"
    edit(manifest, "if u32::from(self.compat.abi_major) != cm_abi::ABI_MAJOR",
         'if (u32::from(self.compat.abi_major) != cm_abi::ABI_MAJOR && std::env::var("FC_FAULT").as_deref() != Ok("major"))')
    compare(manifest, "assert!(\n            manifest\n                .compatible(&host)", "\n        manifest.compat.abi_major =",
            '''let check = manifest.compatible(&host);
            eprintln!("FC_OBS stage=manifest code={} native=false",
                match &check {
                    Err(e) if e.starts_with("compat.abi:") => "compat.abi",
                    Ok(()) => "accepted",
                    _ => "other",
                });''',
            '''version_range("cm_api", manifest.cm_api.as_deref().unwrap()).unwrap()
                .matches(&semver::Version::new(cm_abi::ABI_MAJOR.into(), cm_abi::ABI_MINOR.into(), 0))''',
            changes=[("assert!(\n            manifest\n                .compatible(&host)\n                .unwrap_err()",
                      "assert!(check.unwrap_err()")])

    # 不改 wrong-abi 的语义，额外构造 cm_api 正确但 ABI 主版本不匹配的归档。
    fixture = RUNTIME / "tests/fixture/mod.rs"
    write = 'std::fs::write(source.join("mod.toml"), manifest).unwrap();'
    edit(fixture, write, '''if mode == "abi-major" {
        assert!(manifest.contains(r#"cm_api = "^1.0""#));
        assert!(manifest.contains("abi_major = 1"));
        manifest = manifest.replace("abi_major = 1", "abi_major = 99");
    }
    ''' + write)
    security = RUNTIME / "tests/checks/security.rs"
    edit(security, '("wrong-abi", "^99.0"),', '("wrong-abi", "^99.0"), ("abi-major", "compat.abi"),')
    edit(security, 'eprintln!("checking registration rejection {mode}");',
         'if mode != std::env::var("FC_INPUT").unwrap() { continue; }')
    compare(security, "let error = load(&package)\n                .await", "\n        });",
            '''let result = load(&package).await;
            if let Err(e) = &result {
                let reason = match e.message.split(':').next().unwrap() {
                    "cm_api" => "cm_api",
                    "compat.abi" => "compat.abi",
                    "cm_mod_entry" => "status",
                    "on_load" => "on_load",
                    _ if e.message.contains("struct_size") => "struct_size",
                    _ if e.message.contains("missing dispatch") => "dispatch",
                    _ if e.message.contains("null or misaligned") => "null_table",
                    _ if e.message.contains("invalid or oversized") => "invalid",
                    _ if e.message.contains("missing") => "missing",
                    _ => "other",
                };
                eprintln!("FC_OBS stage={} code={} reason={} native={} failed_status={}",
                    e.stage, e.code, reason, e.already_native_executed,
                    e.native_status == Some(cm_abi::Status::Failed as u32));
            } else {
                eprintln!("FC_OBS stage=loaded code=accepted");
            }''', "result.is_err()",
            changes=[('load(&package)\n                .await\n                .err()\n                .expect("fixture must be rejected")',
                      'result.err().expect("fixture must be rejected")'),
                     ('assert!(error.message.contains(rule)', SITE + '\nassert!(error.message.contains(rule)'),
                     ('mode != "wrong-abi"', 'mode != "wrong-abi" && mode != "abi-major"')])
    native = RUNTIME / "src/runtime/native.rs"
    edit(native, 'return Err("ModApi: struct_size does not cover dispatch".into());',
         '''if std::env::var("FC_FAULT").as_deref() == Ok("table") {
                return Err("ModApi: missing dispatch callback".into());
            }
            return Err("ModApi: struct_size does not cover dispatch".into());''')
    edit(native, "if status != Status::Ok as u32 {",
         'if status != Status::Ok as u32 && std::env::var("FC_FAULT").as_deref() != Ok("entry") {')
    edit(native, ".unwrap_or_else(|| Ok(Vec::new()))\n        .map_err(failed)?;",
         '''.unwrap_or_else(|| Ok(Vec::new()))
        .or_else(|e| if std::env::var("FC_FAULT").as_deref() == Ok("registration") {
            Ok(Vec::new())
        } else { Err(e) }).map_err(failed)?;''')
    edit(RUNTIME / "src/runtime/mod.rs", "if instance.has_load() {",
         'if instance.has_load() && std::env::var("FC_FAULT").as_deref() != Ok("on-load") {')

    # 仓库缓存只调用原测试的内存函数，不接触 REST、真实缓存或派发程序。
    edit(CACHE, '(true, false, "success", Some(_)) => ("saved", ""),',
         '''(true, false, "success", _) if std::env::var("FC_FAULT").as_deref() == Ok("visibility") => ("saved", ""),
        (true, false, "success", Some(_)) => ("saved", ""),''')
    compare(CACHE, 'assert_eq!(\n            save(true, false, "success", None', "\n    }",
            '''let row = save(true, false, "success", None, "snapshot");
            eprintln!("FC_OBS stage=save code={} visible={}", row["status"].as_str().unwrap(), !row["bytes"].is_null());''',
            'row["bytes"].is_null()',
            changes=[('save(true, false, "success", None, "snapshot")', "row")])
    edit(CACHE, "entry.reference == current.reference",
         '(entry.reference == current.reference || std::env::var("FC_FAULT").as_deref() == Ok("cache-ref"))')
    compare(CACHE, "assert_eq!(\n            ids(older_snapshot", "\n    }",
            '''let selected = ids(older_snapshot(&cache, &current, "linux-x64").unwrap());
            eprintln!("FC_OBS stage=prune_plan code=selected count={} foreign_ref={}", selected.len(), selected.contains(&3));''',
            "selected.contains(&11985633399) && selected.contains(&5)",
            changes=[('ids(older_snapshot(&cache, &current, "linux-x64").unwrap())', "selected")])

    edit(RUNTIME / "src/fs/input.rs", 'return Err("SHA-256 mismatch".into());',
         '''if std::env::var("FC_FAULT").as_deref() == Ok("cached-file") {
                    return Err("file changed".into());
                }
                return Err("SHA-256 mismatch".into());''')
    compare(RUNTIME / "tests/store.rs", "assert_eq!(hub.extensions().bindings.len(), 4);", "\n}",
            '''let error = cm_runtime::plan::prepare(&home).err().expect("changed library");
            let list = store.inspect(Inspect::List).unwrap();
            let mut owners: Vec<_> = hub.extensions().bindings.iter().filter(|b| b.active)
                .map(|b| b.owner.clone()).collect();
            owners.sort();
            eprintln!("FC_OBS stage={} code={} native={} sha256={} disabled={} survivors={}",
                error.stage, error.code, error.already_native_executed, error.message.contains("SHA-256"),
                list["mods"]["third"]["enabled"] == false, owners.join(","));''',
            "hub.extensions().bindings.len() == 4",
            changes=[("let list = store.inspect(Inspect::List).unwrap();", "")],
            target='assert!(\n        list["mods"]["third"]["disabled_reason"]')

    plan = RUNTIME / "src/plan/mod.rs"
    edit(plan, "let mut enabled = BTreeSet::new();",
         '''if selection.enabled.is_empty() && std::env::var("FC_FAULT").as_deref() == Ok("reenable") {
        selection.enabled.push("example".into());
    }
    let mut enabled = BTreeSet::new();''')
    edit(plan, "let candidate_manifests = candidates\n            .iter()",
         '''let candidate_manifests = candidates
            .iter()
            .filter(|_| !enabled.is_empty() || std::env::var("FC_FAULT").as_deref() != Ok("forget"))''')
    runtime = RUNTIME / "tests/runtime.rs"
    edit(runtime, "let empty = load(&package).await.unwrap();",
         'eprintln!("FC_EVENT off");\n        let empty = load(&package).await.unwrap();')
    compare(runtime, 'assert_eq!(\n            echo(&thread.turn(), b"off")', "\n    });",
            '''let observed = echo(&thread.turn(), b"off").await;
            let prepared = cm_runtime::plan::prepare(&package.home).unwrap();
            let plan = prepared.plan();
            eprintln!("FC_OBS stage=dispatch code={} candidates={} mods={} initialized={}",
                match &observed {
                    Err(DispatchError::UnknownTarget) => "UnknownTarget",
                    Ok(bytes) if bytes == b"off" => "echo",
                    _ => "other",
                }, plan.candidate_manifests.len(), plan.mods.len(), plan.initialization_order.len());''',
            "plan.candidate_manifests.len() == 3 && plan.mods.is_empty() && plan.initialization_order.is_empty()",
            changes=[('echo(&thread.turn(), b"off").await', "observed")])

    state = RUNTIME / "src/state/mod.rs"
    edit(state, "|| checkpoint.generation != generation",
         '|| (checkpoint.generation != generation && std::env::var("FC_FAULT").as_deref() != Ok("generation"))')
    edit(state, "if captured.entries != checkpoint.entries {",
         'if captured.entries != checkpoint.entries && std::env::var("FC_FAULT").as_deref() != Ok("data") {')
    tests = RUNTIME / "src/state/tests.rs"
    edit(tests, 'for field in ["home", "host", "generation", "config", "owner", "data"] {',
         '''let input = std::env::var("FC_INPUT").unwrap();
    for field in [input.as_str()] {''')
    compare(tests, "assert!(\n            restore(&mut transaction, &target, &generation, &new_id)", "\n    }",
            '''let result = restore(&mut transaction, &target, &generation, &new_id);
            let (stage, code, reason) = match &result {
                Ok(()) => ("restored", "accepted", "none"),
                Err(e) => (e.stage.as_str(), e.code.as_str(), match e.message.as_str() {
                    "checkpoint home/Host/generation/config/owners binding differs" => "binding",
                    "checkpoint data differs from its manifest" => "data",
                    "restored state differs from checkpoint" => "copy",
                    _ => "other",
                }),
            };
            let unchanged = profile::canonical(&transaction.next) == before;
            let current = home.0.join("current").exists();
            eprintln!("FC_OBS stage={stage} code={code} reason={reason} unchanged={unchanged} current={current}");''',
            '''stage == "preflight" && code == "state_checkpoint" && unchanged && !current
                && reason == (if field == "data" { "data" } else { "binding" })''',
            changes=[("restore(&mut transaction, &target, &generation, &new_id)", "result")])

    edit(native, "Ok(status) => Err(DispatchError::Mod(status)),",
         '''Ok(Status::Failed) if std::env::var("FC_FAULT").as_deref() == Ok("propagation") => Err(DispatchError::InvalidReply),
        Ok(status) => Err(DispatchError::Mod(status)),''')
    compare(runtime, 'assert_eq!(\n            echo(&turn, b"failed")', '\n        assert_eq!(echo(&turn, b"timer")',
            '''let response = echo(&turn, b"failed").await;
            let next = echo(&turn, b"after").await;
            eprintln!("FC_OBS stage=complete code={} next_ok={}", match &response {
                Err(DispatchError::Mod(cm_abi::Status::Failed)) => "ModFailed",
                Err(DispatchError::InvalidReply) => "InvalidReply",
                _ => "other",
            }, next.as_deref() == Ok(b"after".as_slice()));''',
            "response.is_err()", changes=[('echo(&turn, b"failed").await', "response")])
