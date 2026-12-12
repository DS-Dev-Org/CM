// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

use super::*;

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
            .find(|name| name.ends_with(".dll") || name.ends_with(".so"))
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
