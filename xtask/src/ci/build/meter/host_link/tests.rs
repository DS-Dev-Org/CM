// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

use super::*;

#[test]
fn only_manual_read_only_linux_x64_rebuilds_are_selected() {
    let sha = "a".repeat(40);
    let report = json!({"sha":sha, "pipeline":"sccache", "platform":"linux-x64"});
    let plan = json!({
        "schema":2, "purpose":"manual", "platform":"linux-x64", "pipeline":"standard",
        "stages":["setup","compile","report"], "reuse":"rebuild", "suites":[],
        "source":{"repository":"DS-Dev-Org/CM","sha":sha}, "cache":{"write":false},
        "worker":{"branch":"ci-test","repository":"DS-Dev-Org/CM-build-linux-x64"}
    });
    assert!(selected(&plan, &report));
    for (field, value) in [
        ("/schema", json!(3)),
        ("/purpose", json!("pr")),
        ("/pipeline", json!("mbx")),
        ("/platform", json!("linux-arm64")),
        ("/worker/branch", json!("main")),
        ("/reuse", json!("auto")),
        ("/stages", json!(["setup", "compile", "test", "report"])),
        ("/cache/write", json!(true)),
        ("/source/sha", json!("b".repeat(40))),
    ] {
        let mut changed = plan.clone();
        *changed.pointer_mut(field).unwrap() = value;
        assert!(!selected(&changed, &report), "{field}");
    }
}

#[test]
fn links_only_matching_program_bytes_and_drops_untrusted_fields() {
    let sha = "a".repeat(64);
    let sample = json!({
        "samples":10, "period_ms":250, "processes":2, "env":"private",
        "cm":{
            "output_sha256":sha, "output_seen":true, "command":"private",
            "rustc":{"name":"rustc","version":"1.99.1","sha256":sha},
            "driver":{"name":"gcc","version":"14.2.0","sha256":sha,"path":"private"},
            "backend":{"name":"rust-lld","version":"23.1.1","sha256":sha},
            "target_explicit":false, "opt_level_3":true, "codegen_units_4":true,
            "strip_symbols":true,"lto_off":false,"fuse_ld_lld":true,
            "icf_safe":false,"pack_relative_relocs":false
        }
    });
    let result = |raw: &Value, digest: &str| {
        let mut report = json!({"compiler_runs":[{"units":["host"],"status":"passed"}]});
        record(&mut report["compiler_runs"][0], raw);
        bind_host(&mut report, digest);
        assert!(!report.to_string().contains("private"));
        report["compiler_runs"][0]["host_link"]["status"].take()
    };
    assert_eq!(result(&sample, &sha), "observed");
    assert_eq!(result(&sample, &"b".repeat(64)), "unverified");
    for field in [
        "/cm/driver/name",
        "/cm/backend/version",
        "/cm/rustc/sha256",
        "/cm/strip_symbols",
        "/cm/output_seen",
        "/cm/output_sha256",
    ] {
        let mut bad = sample.clone();
        *bad.pointer_mut(field).unwrap() = json!("private");
        assert_eq!(result(&bad, &sha), "unverified");
    }
    assert_eq!(result(&Value::Null, &sha), "unverified");
}

#[test]
fn reports_only_known_failure_reasons() {
    let mut run = json!({});
    record(&mut run, &json!({"reason":"arguments"}));
    assert_eq!(run["host_link"]["reason"], "arguments");
    record(&mut run, &json!({"reason":"private"}));
    assert_eq!(run["host_link"]["reason"], "unavailable");
    assert!(!run.to_string().contains("private"));
}

#[cfg(target_os = "linux")]
#[test]
fn linux_host_link_sampler_fixtures() {
    let result = std::process::Command::new("python3")
        .args(["-I", "-B", "src/ci/build/meter/test_host_link.py"])
        .output()
        .unwrap();
    assert!(result.status.success(), "Linux 链接取证夹具失败");
}
