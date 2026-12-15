// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

use super::*;
#[cfg(not(windows))]
use std::os::unix::fs::DirBuilderExt;

fn root() -> (cm_test_support::TempHome, PathBuf) {
    crate::host::bind_fixture();
    // Windows 在创建 home 后刷新父目录，整个用例期间由该用例持有父目录。
    let parent = cm_test_support::TempHome::new().unwrap();
    let path = parent.path().join("profile");
    #[cfg(windows)]
    Directory::create_home(&path).unwrap();
    #[cfg(not(windows))]
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&path)
        .unwrap();
    (parent, path)
}

fn host() -> ManagedHost {
    ManagedHost {
        executable: PathBuf::from("/cm-test-host/bin/codex"),
        executable_sha256: "a".repeat(64),
        inventory_sha256: "b".repeat(64),
        target: loader::TARGET.into(),
    }
}

#[test]
fn nonempty_unmarked_home_and_concurrent_writer_are_rejected() {
    let (_home_parent, home) = root();
    std::fs::write(home.join("official-state"), b"preserve").unwrap();
    assert!(Transaction::begin(&home, host()).is_err());
    assert_eq!(
        std::fs::read(home.join("official-state")).unwrap(),
        b"preserve"
    );
    std::fs::remove_file(home.join("official-state")).unwrap();
    let first = Transaction::begin(&home, host()).unwrap();
    assert!(Transaction::begin(&home, host()).is_err());
    drop(first);
    assert!(Transaction::begin(&home, host()).is_ok());
    std::fs::remove_dir_all(home).unwrap();
}

#[test]
fn descriptor_is_unchanged_before_commit_and_truthful_after_rename() {
    for point in [
        Checkpoint::GenerationWritten,
        Checkpoint::BeforeDescriptorRename,
        Checkpoint::DescriptorRenamed,
    ] {
        let (_home_parent, home) = root();
        let mut transaction = Transaction::begin(&home, host()).unwrap();
        let old = b"old descriptor bytes";
        transaction.root.create_file("current", old).unwrap();
        transaction.old = Some(loader::read_input(&home.join("current"), LIMIT).unwrap().1);
        let error = crate::fs::fault::at_profile_checkpoint(point, || {
            transaction.commit(&crate::config::Options::default())
        })
        .unwrap_err();
        let bytes = std::fs::read(home.join("current")).unwrap();
        if point != Checkpoint::DescriptorRenamed {
            assert_eq!(bytes, old);
            assert_ne!(error.code, "committed_durability");
        } else {
            assert_eq!(error.code, "committed_durability");
            let (active, pin) = read_active(&home).unwrap();
            let snapshot = snapshot_record(&home, false, active, pin).unwrap();
            assert!(!snapshot.generation.lock_sha256.is_empty());
            snapshot.revalidate().unwrap();
        }
        assert!(
            std::fs::read_dir(&home).unwrap().all(|e| !e
                .unwrap()
                .file_name()
                .to_string_lossy()
                .ends_with(".tmp"))
        );
        std::fs::remove_dir_all(home).unwrap();
    }
}

#[test]
fn swapped_profile_inputs_never_commit() {
    for name in ["current", ".cm-owner", ".cm-write.lock"] {
        let (_home_parent, home) = root();
        let mut transaction = Transaction::begin(&home, host()).unwrap();
        let old = b"old descriptor bytes";
        transaction.root.create_file("current", old).unwrap();
        transaction.old = Some(loader::read_input(&home.join("current"), LIMIT).unwrap().1);
        let path = home.join(name);
        #[cfg(windows)]
        if name == ".cm-write.lock" {
            assert_eq!(std::fs::read(&path).unwrap_err().raw_os_error(), Some(33));
            assert_eq!(
                std::fs::rename(&path, home.join("swapped-input"))
                    .unwrap_err()
                    .raw_os_error(),
                Some(32)
            );
            transaction.revalidate().unwrap();
            drop(transaction);
            std::fs::remove_dir_all(home).unwrap();
            continue;
        }
        let bytes = std::fs::read(&path).unwrap();
        std::fs::rename(&path, home.join("swapped-input")).unwrap();
        std::fs::write(&path, bytes).unwrap();
        assert!(
            transaction
                .commit(&crate::config::Options::default())
                .is_err()
        );
        assert_eq!(std::fs::read(home.join("current")).unwrap(), old);
        std::fs::remove_dir_all(home).unwrap();
    }
}

#[test]
fn distribution_sidecar_and_verifier_pins_are_revalidated_before_commit() {
    for name in ["receipt.json", "proof.jsonl", "gh"] {
        for change in ["replace", "edit", "remove"] {
            let (_home_parent, home) = root();
            let (_source_parent, source) = root();
            let mut transaction = Transaction::begin(&home, host()).unwrap();
            let old = b"accepted profile";
            transaction.root.create_file("current", old).unwrap();
            transaction.old = Some(loader::read_input(&home.join("current"), LIMIT).unwrap().1);
            let path = source.join(name);
            std::fs::write(&path, b"owned snapshot bytes").unwrap();
            transaction.pin_inputs(vec![loader::read_input(&path, LIMIT).unwrap().1]);
            match change {
                "replace" => {
                    std::fs::rename(&path, source.join("old-inode")).unwrap();
                    std::fs::write(&path, b"owned snapshot bytes").unwrap();
                }
                "edit" => std::fs::write(&path, b"changed bytes").unwrap(),
                _ => std::fs::remove_file(&path).unwrap(),
            }
            assert!(
                transaction
                    .commit(&crate::config::Options::default())
                    .is_err()
            );
            assert_eq!(std::fs::read(home.join("current")).unwrap(), old);
            std::fs::remove_dir_all(home).unwrap();
            std::fs::remove_dir_all(source).unwrap();
        }
    }
}

#[test]
fn cas_publication_never_replaces_existing_content() {
    let (_home_parent, home) = root();
    let directory = Directory::open(&home).unwrap();
    directory.create_file("old", b"old").unwrap();
    directory.create_file("new", b"new").unwrap();
    assert!(!directory.publish("new", "old").unwrap());
    assert_eq!(std::fs::read(home.join("old")).unwrap(), b"old");
    assert_eq!(std::fs::read(home.join("new")).unwrap(), b"new");
    drop(directory);
    std::fs::remove_dir_all(home).unwrap();
}

#[test]
fn upgrade_commit_revalidates_source_at_publication() {
    let (_home_parent, home) = root();
    let (_source_parent, source) = root();
    let path = source.join("source-input");
    std::fs::write(&path, b"pinned source").unwrap();
    let pin = loader::read_input(&path, LIMIT).unwrap().1;
    let transaction = Transaction::begin_candidate(&home, host()).unwrap();
    std::fs::rename(&path, source.join("old-inode")).unwrap();
    std::fs::write(&path, b"pinned source").unwrap();
    let checked = std::cell::Cell::new(false);
    assert!(
        transaction
            .commit_checked(&crate::config::Options::default(), |_| {
                checked.set(true);
                pin.revalidate().map_err(|e| failure(&e))
            })
            .is_err()
    );
    assert!(checked.get());
    assert!(!home.join("current").exists());
    assert_eq!(std::fs::read(&path).unwrap(), b"pinned source");
    assert!(Transaction::begin_candidate(&home, host()).is_err());
    std::fs::remove_dir_all(home).unwrap();
    std::fs::remove_dir_all(source).unwrap();
}
