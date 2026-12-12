// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

use super::*;
use std::io::Cursor;
use zip::write::SimpleFileOptions;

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
