// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

use super::*;

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[test]
fn parallel_rejections_preserve_the_native_base() {
    use sha2::{Digest, Sha256};
    use std::fs;
    use std::sync::Barrier;

    if !child("security::parallel_rejections_preserve_the_native_base") {
        return;
    }
    let base = &*fixture::NATIVE;
    let digest = |bytes: &[u8]| format!("{:x}", Sha256::digest(bytes));
    let original = |p: &fixture::Package| digest(&fs::read(&p.archive).unwrap());
    let normal = fixture("normal", false);
    let original_digest = original(&normal);
    assert_eq!(digest(&base.bytes), base.sha256);
    let start = Barrier::new(2);
    let derive = |mode| {
        start.wait();
        fixture(mode, false)
    };
    let (abi, init) = std::thread::scope(|scope| {
        let left = scope.spawn(|| derive("wrong-abi"));
        let right = scope.spawn(|| derive("init-fail"));
        (left.join().unwrap(), right.join().unwrap())
    });
    assert_ne!(abi.home, init.home);
    assert_ne!(abi.archive, init.archive);
    let archives = [original(&abi), original(&init)];
    assert_ne!(archives[0], archives[1]);
    assert!(!archives.contains(&original_digest));
    for (p, mode, reason, executed) in [
        (&abi, "wrong-abi", "^99.0", false),
        (&init, "init-fail", "status", true),
    ] {
        let source = p.home.parent().unwrap().join("source");
        assert_eq!(fs::read_to_string(source.join("mode.txt")).unwrap(), mode);
        let payload = fs::read(source.join(&base.name)).unwrap();
        assert_eq!(digest(&payload), base.sha256);
        run(async {
            let failure = load(p).await.err().expect("fixture must be rejected");
            assert!(failure.message.contains(reason), "{}", failure.message);
            assert_eq!(failure.already_native_executed, executed);
        });
        assert_eq!([original(&abi), original(&init)], archives);
        assert_eq!(original(&normal), original_digest);
        assert_eq!(digest(&base.bytes), base.sha256);
    }
}

#[test]
fn registration_and_abi_failures_never_enable_a_mod() {
    if !child("security::registration_and_abi_failures_never_enable_a_mod") {
        return;
    }
    // 每个独立场景都要构造归档并重新核对宿主，分开计时以定位超时。
    for (mode, rule) in [
        ("wrong-abi", "^99.0"),
        ("init-fail", "status"),
        ("future-minor", "unsupported ABI"),
        ("short", "struct_size"),
        ("short-tail", "struct_size"),
        ("null-table", "null or misaligned"),
        ("duplicate-id", "duplicate"),
        ("foreign", "unexpected"),
        ("reserved", "unexpected"),
        ("load-error", "on_load"),
        ("null-dispatch", "missing dispatch"),
        ("missing", "missing"),
        ("extra", "example__other"),
        ("invalid", "invalid"),
        ("duplicate-name", "unexpected"),
        ("too-many", "too many"),
        ("null-view", "invalid"),
        ("huge-view", "invalid"),
        ("double-registration", "expected one"),
    ] {
        eprintln!("checking registration rejection {mode}");
        run(async {
            let package = fixture(mode, false);
            let error = load(&package)
                .await
                .err()
                .expect("fixture must be rejected");
            assert!(error.message.contains(rule), "{mode}: {}", error.message);
            assert_eq!(error.already_native_executed, mode != "wrong-abi");
            if mode == "wrong-abi" {
                assert!(error.to_string().contains("mods/example-1.0.0"));
                assert!(error.json()["message"].as_str().unwrap().contains("^99.0"));
                assert!(
                    !error
                        .json()
                        .to_string()
                        .contains(package.home.to_str().unwrap())
                );
            }
        });
    }
}

#[test]
fn invalid_packages_fail_before_entry() {
    use std::io::{Cursor, Read, Write};
    use zip::{ZipArchive, ZipWriter, write::SimpleFileOptions};

    if !child("security::invalid_packages_fail_before_entry") {
        return;
    }
    run(async {
        let package = fixture("normal", false);
        let original = std::fs::read(&package.archive).unwrap();
        let mut zip = ZipArchive::new(Cursor::new(original)).unwrap();
        let mut manifest = String::new();
        zip.by_name("mod.toml")
            .unwrap()
            .read_to_string(&mut manifest)
            .unwrap();
        let payload = (0..zip.len())
            .map(|i| zip.by_index(i).unwrap().name().unwrap().into_owned())
            .find(|name| name.ends_with(std::env::consts::DLL_SUFFIX))
            .unwrap();
        let target = manifest
            .lines()
            .find(|l| l.starts_with("target = "))
            .unwrap();
        for (old, new, code, reason) in [
            (
                target,
                "target = 'unmatched-platform'",
                "manifest_parse",
                "binary.target",
            ),
            (
                "[binary]",
                "dependencies = [{id='absent',version='^1.0'}]\n[binary]",
                "missing_dependency",
                "absent",
            ),
            (
                "runtime.tool.v1",
                "missing.capability",
                "unknown_capability",
                "capability",
            ),
            ("id = \"echo\"", "id = 'core'", "reserved_name", "reserved"),
            (
                "[provenance]",
                "[[contributions]]\nid='other'\nkind='tool'\nresource='example__echo'\ncapability='runtime.tool.v1'\n[provenance]",
                "runtime_name_collision",
                "example__echo",
            ),
            (
                "cm_api = \"^1.0\"",
                "cm_api = 1",
                "manifest_parse",
                "cm_api",
            ),
            (
                "cm_api = \"^1.0\"",
                "cm_api = '^1.0'\ncodex = '~0.174'",
                "compatibility",
                "0.175.0",
            ),
            ("mode.txt", "", "package_input", "resource size or SHA-256"),
            (&payload, "", "package_input", "payload size or SHA-256"),
        ] {
            let mut output = ZipWriter::new(Cursor::new(Vec::new()));
            for i in 0..zip.len() {
                let mut entry = zip.by_index(i).unwrap();
                let path = entry.name().unwrap();
                output
                    .start_file(
                        path.as_ref(),
                        SimpleFileOptions::default()
                            .compression_method(zip::CompressionMethod::Stored),
                    )
                    .unwrap();
                if path == old {
                    output.write_all(b"changed").unwrap();
                } else if path == "mod.toml" && !new.is_empty() {
                    assert!(manifest.contains(old));
                    output
                        .write_all(manifest.replace(old, new).as_bytes())
                        .unwrap();
                } else {
                    std::io::copy(&mut entry, &mut output).unwrap();
                }
            }
            std::fs::write(&package.archive, output.finish().unwrap().into_inner()).unwrap();
            let error = load(&package).await.err().expect("preflight must fail");
            assert_eq!(error.code, code, "{old}: {error:?}");
            assert!(error.message.contains(reason), "{old}: {}", error.message);
            assert!(!error.already_native_executed);
            assert!(
                error.json()["file"]
                    .as_str()
                    .unwrap()
                    .starts_with("mods/example-")
            );
        }
    });
}
