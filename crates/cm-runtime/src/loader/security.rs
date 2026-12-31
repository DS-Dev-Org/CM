// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

use super::*;
use std::io::Cursor;
use zip::write::SimpleFileOptions;

#[test]
fn verified_bytes_survive_replacement_and_source_is_unlocked() {
    let scratch = cm_test_support::TempHome::new().unwrap();
    #[cfg(windows)]
    if std::env::var_os("CM_TEST_DLL_REPLACEMENT").is_none() {
        // Windows 在进程退出前保留映射，父进程负责删除测试目录。
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .env("CM_TEST_DLL_REPLACEMENT", "1")
            .env("TEMP", scratch.path())
            .env("TMP", scratch.path())
            .args([
                "--exact",
                "loader::security::verified_bytes_survive_replacement_and_source_is_unlocked",
            ])
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    let canonical = std::fs::canonicalize(scratch.path()).unwrap();
    let raw = canonical.to_str().unwrap();
    let root = Path::new(raw.strip_prefix(r"\\?\").unwrap_or(raw));
    let home = root.join("cm");
    crate::runtime::create_home(&home).unwrap();
    let fixture = cm_test_support::build_test_mod("example-tool").unwrap();
    let path = home.join("mods").join(fixture.file_name().unwrap());
    std::fs::copy(fixture, &path).unwrap();
    let (bytes, _) = read_input(&path, MAX_PAYLOAD).unwrap();
    let binary = dl::describe_binary(&bytes, dl::TARGET).unwrap();
    let dependencies = native_dependencies(&binary, &bytes).unwrap();
    std::fs::write(&path, b"replacement").unwrap();
    #[cfg(windows)]
    dl::prepare_snapshots(&home).unwrap();
    #[cfg(all(target_env = "musl", target_feature = "crt-static"))]
    assert!(dl::load_entry(&home, &bytes, &dependencies).is_err());
    #[cfg(not(all(target_env = "musl", target_feature = "crt-static")))]
    let _entry = dl::load_entry(&home, &bytes, &dependencies).unwrap();
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_BACKUP_SEMANTICS, FILE_SHARE_READ,
        };

        // 另一个 DLL 尚在核对快照时，其父目录只共享读取权限。
        let _pinned = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(&home)
            .unwrap();
        let second = dl::load_entry(&home, &bytes, &dependencies).unwrap();
        assert!(!std::ptr::fn_addr_eq(_entry, second));
    }
    assert_eq!(std::fs::read(&path).unwrap(), b"replacement");
    std::fs::remove_file(path).unwrap();
}

#[test]
fn native_library_rejects_wrong_machine_before_loading() {
    let file = cm_test_support::build_test_mod("example-tool").unwrap();
    let bytes = std::fs::read(file).unwrap();
    let mut image = dl::native_image(&bytes).unwrap().to_vec();
    let binary = dl::describe_binary(&image, dl::TARGET).unwrap();
    native_dependencies(&binary, &image).unwrap();
    #[cfg(target_os = "linux")]
    image[18..20].fill(0);
    #[cfg(windows)]
    {
        let coff = u32::from_le_bytes(image[60..64].try_into().unwrap()) as usize + 4;
        image[coff..coff + 2].fill(0);
    }
    #[cfg(target_os = "macos")]
    image[4..8].fill(0);
    assert!(native_dependencies(&binary, &image).is_err());
}

#[cfg(target_os = "linux")]
#[test]
fn elf_forbids_search_paths_and_unlisted_dependencies() {
    use object::elf;
    use object::endian::LittleEndian as LE;
    use object::read::elf::{Dyn, FileHeader, ProgramHeader};
    let fixture = cm_test_support::build_test_mod("example-tool").unwrap();
    let bytes = std::fs::read(fixture).unwrap();
    let dependencies = dl::elf::check(&bytes).unwrap();
    let libc = dependencies
        .iter()
        .find(|name| name.starts_with("libc."))
        .unwrap();
    let header = elf::FileHeader64::<LE>::parse(bytes.as_slice()).unwrap();
    let segments = header.program_headers(LE, bytes.as_slice()).unwrap();
    let segment = segments
        .iter()
        .find(|segment| segment.p_type(LE) == elf::PT_DYNAMIC)
        .unwrap();
    let dynamic = segment.dynamic(LE, bytes.as_slice()).unwrap().unwrap();
    let index = dynamic
        .iter()
        .position(|entry| entry.tag32(LE) == Some(elf::DT_NEEDED))
        .unwrap();
    let offset = segment.p_offset(LE) as usize + index * 16;
    for (tag, rule) in [(elf::DT_RPATH, "RPATH"), (elf::DT_RUNPATH, "RUNPATH")] {
        let mut changed = bytes.clone();
        changed[offset..offset + 8].copy_from_slice(&u64::from(tag).to_le_bytes());
        assert!(dl::elf::check(&changed).unwrap_err().contains(rule));
    }
    let mut changed = bytes.clone();
    let pos = bytes
        .windows(libc.len())
        .position(|name| name == libc.as_bytes())
        .unwrap();
    changed[pos] = b'X';
    assert!(dl::elf::check(&changed).unwrap_err().contains("Xibc."));
    let error = dl::elf::check_declared(&bytes, "1.0").unwrap_err();
    #[cfg(target_env = "gnu")]
    assert!(error.contains("GLIBC_") && error.contains("host glibc"));
    #[cfg(target_env = "musl")]
    assert!(error.contains("glibc_min"));
}

#[test]
fn loader_environment_is_rejected_before_entry() {
    if let Some(name) = std::env::var_os("CM_TEST_LOADER_VARIABLE") {
        let error = crate::profile::validate_environment(Path::new(".")).unwrap_err();
        assert!(error.message.contains(name.to_str().unwrap()));
        assert!(!error.already_native_executed);
        return;
    }
    for name in ["LD_PRELOAD", "LD_AUDIT", "LD_LIBRARY_PATH"] {
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "loader::security::loader_environment_is_rejected_before_entry",
            ])
            .env_remove("LD_PRELOAD")
            .env_remove("LD_AUDIT")
            .env_remove("LD_LIBRARY_PATH")
            .env("CM_TEST_LOADER_VARIABLE", name)
            .env(name, "")
            .status()
            .unwrap();
        assert!(child.success(), "{name}");
    }
}

#[cfg(unix)]
#[test]
fn home_and_mod_directory_reject_shared_writes_and_symlinks() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let scratch = cm_test_support::TempHome::new().unwrap();
    let home = scratch.path().join("private");
    crate::runtime::create_home(&home).unwrap();
    let mods = home.join("mods");
    for path in [&home, &mods] {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o770)).unwrap();
        assert!(crate::fs::Directory::open(path).is_err());
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    std::fs::rename(&mods, home.join("saved")).unwrap();
    symlink(home.join("saved"), &mods).unwrap();
    assert!(crate::fs::Directory::open(&mods).is_err());
}

#[test]
fn missing_or_damaged_host_components_are_rejected_during_preflight() {
    let scratch = cm_test_support::TempHome::new().unwrap();
    let canonical = std::fs::canonicalize(scratch.path()).unwrap();
    let raw = canonical.to_str().unwrap();
    let home = Path::new(raw.strip_prefix(r"\\?\").unwrap_or(raw));
    let inventory = home.join("cm-runtime-files.json");
    let entries: &[&str] = if cfg!(windows) {
        &[
            "bin/cm.exe",
            "bin/codex-code-mode-host.exe",
            "codex-path/rg.exe",
            "codex-resources/codex-command-runner.exe",
            "codex-resources/codex-windows-sandbox-setup.exe",
            "codex-resources/voice/bin/codex-voice-host.exe",
        ]
    } else {
        &[
            "bin/cm",
            "bin/codex-code-mode-host",
            "codex-path/rg",
            #[cfg(target_os = "linux")]
            "codex-resources/bwrap",
            #[cfg(target_os = "macos")]
            "bin/codex-exec-server",
            #[cfg(target_os = "macos")]
            "codex-resources/voice/bin/codex-voice-host",
        ]
    };
    let executable = home.join(entries[0]);
    let check = || crate::package::validate_at(&executable, false);
    assert!(
        check()
            .unwrap_err()
            .message
            .contains("cm-runtime-files.json")
    );
    let mut files = Vec::new();
    for name in
        entries
            .iter()
            .copied()
            .chain(["cm-host.json", "dependency-inventory.json", "licenses/cm"])
    {
        let path = home.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, b"fixture").unwrap();
        files.push(serde_json::json!({"path":name, "mode":"100644", "sha256":hash(b"fixture")}));
    }
    let mut record = serde_json::json!({"schema_version":1, "files":files, "system_files":[]});
    std::fs::write(&inventory, serde_json::to_vec(&record).unwrap()).unwrap();
    check().unwrap();
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    for name in &entries[1..] {
        let mut missing = record.clone();
        missing["files"]
            .as_array_mut()
            .unwrap()
            .retain(|item| item["path"] != *name);
        std::fs::write(&inventory, serde_json::to_vec(&missing).unwrap()).unwrap();
        assert!(check().unwrap_err().message.contains(*name));
        std::fs::write(&inventory, serde_json::to_vec(&record).unwrap()).unwrap();
    }
    for name in entries[1..].iter().copied().chain(["cm-host.json"]) {
        let path = home.join(name);
        if name == "cm-host.json" {
            std::fs::write(&path, b"damaged").unwrap();
        } else {
            std::fs::remove_file(&path).unwrap();
        }
        let error = check().unwrap_err();
        assert_eq!(error.code, "package");
        assert!(error.message.contains(name), "{}", error.message);
        std::fs::write(&path, b"fixture").unwrap();
        check().unwrap();
    }
    let library = home.join("missing.library");
    record["system_files"] = serde_json::json!([library]);
    std::fs::write(&inventory, serde_json::to_vec(&record).unwrap()).unwrap();
    assert!(check().unwrap_err().message.contains("missing.library"));
    std::fs::write(&library, b"restored").unwrap();
    check().unwrap();
}

fn archive(entries: impl IntoIterator<Item = impl AsRef<str>>) -> Vec<u8> {
    let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for name in entries {
        writer
            .start_file(name.as_ref(), SimpleFileOptions::default())
            .unwrap();
        writer.write_all(b"test data").unwrap();
    }
    writer.finish().unwrap().into_inner()
}

#[test]
fn zip_rejects_unsafe_entry_paths_and_aliases() {
    for path in [
        "../../fixture.txt",
        "/abs.txt",
        "C:/path.txt",
        "CON.txt",
        "aux/0.txt",
        "folder./file.txt",
    ] {
        let error = zip_files(&archive([path]), MAX_PACKAGE).unwrap_err();
        assert!(error.contains(path), "{error}");
    }
    for names in [
        ["mod.toml", "Mod.toml"],
        ["Folder/a", "folder/b"],
        ["a", "a/b"],
    ] {
        assert!(
            zip_files(&archive(names), MAX_PACKAGE)
                .unwrap_err()
                .contains("collision")
        );
    }
    let mut duplicate = archive(["one.txt", "two.txt"]);
    let offsets: Vec<_> = duplicate
        .windows(7)
        .enumerate()
        .filter_map(|(index, bytes)| (bytes == b"two.txt").then_some(index))
        .collect();
    assert_eq!(offsets.len(), 2);
    for index in offsets {
        duplicate[index..index + 7].copy_from_slice(b"one.txt");
    }
    assert!(
        zip_files(&duplicate, MAX_PACKAGE)
            .unwrap_err()
            .contains("duplicate ZIP entry")
    );
}

#[test]
fn zip_rejects_symlinks_and_enforces_unpacking_limits() {
    let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
    writer
        .add_symlink("link", "fixture.txt", SimpleFileOptions::default())
        .unwrap();
    let bytes = writer.finish().unwrap().into_inner();
    assert!(zip_files(&bytes, MAX_PACKAGE).unwrap_err().contains("link"));

    let names = (0..=MAX_ENTRIES).map(|i| format!("file-{i}.txt"));
    assert!(zip_files(&archive(names), MAX_PACKAGE).is_err());
    let small = archive(["one.txt", "two.txt"]);
    assert!(zip_files(&small, 18).is_ok());
    assert!(
        zip_files(&small, 17)
            .unwrap_err()
            .contains("total byte limit")
    );
}
