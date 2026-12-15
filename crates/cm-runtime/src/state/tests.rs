// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

use super::*;
#[cfg(not(windows))]
use std::ffi::CString;
use std::io::{BufRead, BufReader};
#[cfg(not(windows))]
use std::os::unix::ffi::OsStrExt;
#[cfg(not(windows))]
use std::os::unix::fs::{DirBuilderExt, symlink};
use std::process::{Command as Process, Stdio};

struct Home(
    PathBuf,
    #[cfg(windows)]
    #[allow(dead_code)]
    cm_test_support::TempHome,
);

impl Home {
    fn new() -> Self {
        crate::host::bind_fixture();
        // Windows 创建私有 home 时需要独占父目录，不能使用所有进程共享的 TEMP。
        #[cfg(windows)]
        let parent = cm_test_support::TempHome::new().unwrap();
        #[cfg(windows)]
        let path = parent.path().join("home");
        #[cfg(not(windows))]
        let path = std::env::temp_dir().join(format!("cm-state-test-{}", random_id().unwrap()));
        #[cfg(not(windows))]
        fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
        #[cfg(windows)]
        Directory::create_home(&path).unwrap();
        Self(
            path,
            #[cfg(windows)]
            parent,
        )
    }
}

fn directory_link(target: &Path, link: &Path) {
    #[cfg(not(windows))]
    symlink(target, link).unwrap();
    #[cfg(windows)]
    {
        let output = Process::new("cmd.exe")
            .args([
                OsStr::new("/D"),
                OsStr::new("/C"),
                OsStr::new("mklink"),
                OsStr::new("/J"),
                link.as_os_str(),
                target.as_os_str(),
            ])
            .output()
            .unwrap();
        assert!(output.status.success(), "junction setup: {output:?}");
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn owner(version: u32) -> Owner {
    Owner {
        schema: "notes".into(),
        version,
        object_sha256: "a".repeat(64),
    }
}

fn fixture(store: &Store) -> View {
    let mut view = new_view(store).unwrap();
    view.owners.insert("example-tool".into(), owner(1));
    view.owners.insert("other".into(), owner(1));
    let root = store.trees.child(&view.tree).unwrap();
    for (id, owner) in &view.owners {
        let path = create_owner(&root, id, owner).unwrap();
        path[2].create_file("value", id.as_bytes()).unwrap();
    }
    view
}

#[test]
fn logical_record_paths_open_with_native_separators() {
    let home = Home::new();
    let root = Directory::open(&home.0).unwrap();
    let owner = owner(1);
    let directories = create_owner(&root, "example-tool", &owner).unwrap();
    let relative = owner.relative("example-tool");
    assert_eq!(relative, "example-tool/notes/1");
    let path = state_path(&home.0, &relative);
    assert_eq!(path, directories[2].path);
    #[cfg(windows)]
    assert!(!path.to_str().unwrap().contains('/'));
    let opened = Directory::open(&path).unwrap();
    assert_eq!(
        loader::identity(&opened.file).unwrap(),
        loader::identity(&directories[2].file).unwrap()
    );
}

#[test]
fn versioned_generation_does_not_reinterpret_legacy_state() {
    let legacy = Generation::default();
    let bytes = profile::canonical(&legacy);
    assert!(
        !String::from_utf8(bytes.clone())
            .unwrap()
            .contains("\"state\"")
    );
    let mut decoded: Generation = serde_json::from_slice(&bytes).unwrap();
    assert!(decoded.validate().is_ok());
    decoded.schema_version = 2;
    decoded.domain = "cm.generation.v2".into();
    assert!(decoded.validate().is_err());
    let home = Home::new();
    let held = guard(&home.0, true).unwrap();
    decoded.state = Some(fixture(&held.store));
    assert!(decoded.validate().is_ok());
    decoded.schema_version = 1;
    assert!(decoded.validate().is_err());
    assert!(!component("."));
    assert!(!component(".."));
    assert!(!component("../other"));
    assert!(owner(1).compatible(&Owner {
        object_sha256: "b".repeat(64),
        ..owner(1)
    }));
    assert!(!owner(1).compatible(&owner(2)));
}

#[test]
fn preview_preserves_state_and_rejects_incompatible_nonempty_owner() {
    let home = Home::new();
    let held = guard(&home.0, true).unwrap();
    let view = fixture(&held.store);
    let tree = held.store.tree(&view).unwrap();
    let before = capture_tree(&tree, &view.owners)
        .unwrap_or_else(|error| panic!("{}", error.message))
        .entries;
    let names_before = names(&held.store.trees).unwrap();
    let generation = Generation {
        state: Some(view.clone()),
        ..Generation::default()
    };
    preview(&home.0, &generation, &view.owners).unwrap();
    let mut changed = view.owners.clone();
    changed.insert("example-tool".into(), owner(2));
    assert_eq!(
        preview(&home.0, &generation, &changed).unwrap_err().code,
        "state_compatibility"
    );
    assert_eq!(capture_tree(&tree, &view.owners).unwrap().entries, before);
    assert_eq!(names(&held.store.trees).unwrap(), names_before);
}

#[test]
fn preview_rejects_symlink_in_pending_cleanup_tree() {
    let home = Home::new();
    let held = guard(&home.0, true).unwrap();
    let mut view = new_view(&held.store).unwrap();
    let alias = random_id().unwrap();
    let external = home.0.join("external");
    Directory::open(&home.0).unwrap().child("external").unwrap();
    directory_link(&external, &held.store.trees.path.join(&alias));
    view.cleanups.insert(
        "example-tool".into(),
        Cleanup {
            tree: alias,
            owner: "example-tool".into(),
            schema: "notes".into(),
            version: 1,
            operation: random_id().unwrap(),
        },
    );
    let mut generation = Generation {
        state: Some(view),
        ..Generation::default()
    };
    generation.enabled.insert("example-tool".into());
    assert_eq!(
        preview(
            &home.0,
            &generation,
            &BTreeMap::from([("example-tool".into(), owner(1))])
        )
        .unwrap_err()
        .code,
        "state_ownership"
    );
    assert!(fs::read_dir(&external).unwrap().next().is_none());
}

#[test]
fn bounded_snapshot_preserves_bytes_modes_and_unrelated_owner() {
    let home = Home::new();
    let held = guard(&home.0, true).unwrap();
    let view = fixture(&held.store);
    let source = held.store.tree(&view).unwrap();
    let old = capture_tree(&source, &view.owners).unwrap();
    let destination = held.store.trees.child(&random_id().unwrap()).unwrap();
    let mut copied = Capture::default();
    for (id, owner) in &view.owners {
        capture_owner(&source, Some(&destination), id, owner, &mut copied).unwrap();
    }
    assert_eq!(copied.entries, old.entries);
    assert_eq!(
        capture_tree(&destination, &view.owners).unwrap().entries,
        old.entries
    );
    for pin in old.pins.iter().chain(copied.pins.iter()) {
        pin.revalidate_metadata().unwrap();
    }
    #[cfg(windows)]
    {
        let directory = owner_directory(&source, "example-tool", &owner(1)).unwrap();
        let pinned = regular(&directory, "value").unwrap();
        drop(directory);
        assert!(cleanup(&source, "example-tool", &owner(1)).is_err());
        drop(pinned);
    }
    cleanup(&source, "example-tool", &owner(1)).unwrap();
    assert!(!source.path.join("example-tool").exists());
    assert_eq!(
        fs::read(source.path.join(owner(1).relative("other")).join("value")).unwrap(),
        b"other"
    );
    assert_eq!(
        fs::read(
            destination
                .path
                .join(owner(1).relative("example-tool"))
                .join("value")
        )
        .unwrap(),
        b"example-tool"
    );
}

#[test]
#[cfg(windows)]
fn readonly_native_metadata_survives_copy_and_identity_bound_cleanup() {
    let home = Home::new();
    let held = guard(&home.0, true).unwrap();
    let view = fixture(&held.store);
    let source = held.store.tree(&view).unwrap();
    let own = owner_directory(&source, "example-tool", &owner(1)).unwrap();
    for path in [own.path.join("value"), own.path.clone()] {
        let mut permissions = fs::metadata(&path).unwrap().permissions();
        permissions.set_readonly(true);
        fs::set_permissions(path, permissions).unwrap();
    }
    drop(own);
    let original = capture_tree(&source, &view.owners).unwrap();
    let destination = held.store.trees.child(&random_id().unwrap()).unwrap();
    let mut copied = Capture::default();
    for (id, owner) in &view.owners {
        capture_owner(&source, Some(&destination), id, owner, &mut copied).unwrap();
    }
    assert_eq!(original.entries, copied.entries);
    assert_eq!(
        capture_tree(&destination, &view.owners).unwrap().entries,
        original.entries
    );
    let value = destination
        .path
        .join(owner(1).relative("example-tool"))
        .join("value");
    assert!(fs::metadata(&value).unwrap().permissions().readonly());
    assert_eq!(fs::read(&value).unwrap(), b"example-tool");
    let directory = owner_directory(&source, "example-tool", &owner(1)).unwrap();
    let pinned = regular(&directory, "value").unwrap();
    drop(directory);
    assert!(cleanup(&source, "example-tool", &owner(1)).is_err());
    drop(pinned);
    cleanup(&source, "example-tool", &owner(1)).unwrap();
    cleanup(&destination, "example-tool", &owner(1)).unwrap();
    assert!(!value.exists());
    assert_eq!(
        fs::read(source.path.join(owner(1).relative("other")).join("value")).unwrap(),
        b"other"
    );
}

#[test]
fn links_special_files_and_unowned_paths_are_rejected_before_cleanup() {
    #[cfg(not(windows))]
    let kinds = ["symlink", "hardlink", "fifo", "unowned"];
    #[cfg(windows)]
    let kinds = ["junction", "hardlink", "unowned"];
    for kind in kinds {
        let home = Home::new();
        let held = guard(&home.0, true).unwrap();
        let view = fixture(&held.store);
        let root = held.store.tree(&view).unwrap();
        let own = owner_directory(&root, "example-tool", &owner(1)).unwrap();
        let external = home.0.join("external");
        Directory::open(&home.0)
            .unwrap()
            .create_file("external", b"preserve")
            .unwrap();
        match kind {
            #[cfg(not(windows))]
            "symlink" => symlink(&external, own.path.join("bad")).unwrap(),
            #[cfg(windows)]
            "junction" => {
                let target = Directory::open(&home.0).unwrap().child("outside").unwrap();
                directory_link(&target.path, &own.path.join("bad"));
            }
            "hardlink" => fs::hard_link(&external, own.path.join("bad")).unwrap(),
            #[cfg(not(windows))]
            "fifo" => {
                let path = CString::new(own.path.join("bad").as_os_str().as_bytes()).unwrap();
                assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
            }
            "unowned" => {
                root.child("foreign").unwrap();
            }
            _ => unreachable!(),
        }
        assert!(capture_tree(&root, &view.owners).is_err());
        if kind != "unowned" {
            assert!(cleanup(&root, "example-tool", &owner(1)).is_err());
            assert!(read_marker(&own, "bad", 128).is_err());
        }
        assert_eq!(fs::read(&external).unwrap(), b"preserve");
        assert!(own.path.join("value").is_file());
    }
}

#[test]
fn copy_budget_and_replaced_inputs_fail_without_touching_source() {
    let home = Home::new();
    let held = guard(&home.0, true).unwrap();
    let view = fixture(&held.store);
    let tree = held.store.tree(&view).unwrap();
    let own = owner_directory(&tree, "example-tool", &owner(1)).unwrap();
    // 从同一 owner 已写入的累计值出发，精确覆盖等于上限与超出一个字节。
    let mut budget = Budget {
        entries: 0,
        bytes: MAX_BYTES - b"example-tool".len() as u64,
    };
    copy_file(
        &own,
        None,
        "value",
        "value",
        &mut budget,
        &mut Capture::default(),
    )
    .unwrap();
    assert_eq!(budget.bytes, MAX_BYTES);
    budget.bytes = MAX_BYTES - b"example-tool".len() as u64 + 1;
    let mut rejected = Capture::default();
    let error = copy_file(&own, None, "value", "value", &mut budget, &mut rejected).unwrap_err();
    assert_eq!(error.code, "state_budget");
    assert!(rejected.entries.is_empty());
    let capture = capture_tree(&tree, &view.owners).unwrap();
    let path = own.path.join("value");
    #[cfg(windows)]
    {
        let pinned = regular(&own, "value").unwrap();
        assert!(fs::rename(&path, home.0.join("old-value")).is_err());
        for pin in &capture.pins {
            pin.revalidate_metadata().unwrap();
        }
        drop(pinned);
    }
    fs::rename(&path, home.0.join("old-value")).unwrap();
    own.create_file("value", b"example-tool").unwrap();
    assert!(
        capture
            .pins
            .iter()
            .any(|pin| pin.revalidate_metadata().is_err())
    );
    assert_eq!(fs::read(home.0.join("old-value")).unwrap(), b"example-tool");
    let mut captured = Capture::default();
    let mut budget = Budget {
        entries: MAX_ENTRIES,
        bytes: 0,
    };
    assert!(
        record(
            &mut captured,
            &mut budget,
            "safe",
            Record {
                directory: true,
                mode: 0o700,
                #[cfg(windows)]
                descriptor: String::new(),
                size: 0,
                sha256: None,
            }
        )
        .is_err()
    );
    assert!(captured.entries.is_empty());
}

#[test]
fn replaced_lock_inode_cannot_bypass_a_live_lease() {
    let home = Home::new();
    let held = guard(&home.0, false).unwrap();
    let path = held.store.root.path.join(".lease");
    #[cfg(not(windows))]
    {
        fs::rename(&path, held.store.root.path.join("old-lease")).unwrap();
        held.store.root.create_file(".lease", b"").unwrap();
        assert!(held.revalidate().is_err());
        assert!(guard(&home.0, true).is_err());
    }
    #[cfg(windows)]
    {
        let expected = loader::identity(&held.store.lease).unwrap();
        assert!(fs::rename(&path, held.store.root.path.join("old-lease")).is_err());
        assert!(held.store.root.create_file(".lease", b"").is_err());
        held.revalidate().unwrap();
        assert!(guard(&home.0, true).is_err());
        drop(held);
        let next = guard(&home.0, true).unwrap();
        assert_eq!(loader::identity(&next.store.lease).unwrap(), expected);
    }
}

#[test]
fn cleanup_failure_keeps_precise_retry_scope_and_snapshot_copy() {
    let home = Home::new();
    let held = guard(&home.0, true).unwrap();
    let view = fixture(&held.store);
    let root = held.store.tree(&view).unwrap();
    FAULT.set(2);
    assert!(cleanup(&root, "example-tool", &owner(1)).is_err());
    FAULT.set(0);
    assert!(root.path.join("example-tool/notes/1/value").is_file());
    cleanup(&root, "example-tool", &owner(1)).unwrap();
    cleanup(&root, "example-tool", &owner(1)).unwrap();
    assert_eq!(
        fs::read(root.path.join("other/notes/1/value")).unwrap(),
        b"other"
    );
}

#[test]
fn cleanup_retry_accepts_only_remaining_owned_headers() {
    let home = Home::new();
    let held = guard(&home.0, true).unwrap();
    let view = fixture(&held.store);
    let root = held.store.tree(&view).unwrap();
    fs::remove_dir_all(root.path.join("example-tool/notes")).unwrap();
    root.child("example-tool")
        .unwrap()
        .child("foreign-schema")
        .unwrap();
    assert!(cleanup(&root, "example-tool", &owner(1)).is_err());
    fs::remove_dir(root.path.join("example-tool/foreign-schema")).unwrap();
    cleanup(&root, "example-tool", &owner(1)).unwrap();
    assert!(!root.path.join("example-tool").exists());
    assert_eq!(
        fs::read(root.path.join("other/notes/1/value")).unwrap(),
        b"other"
    );
}

#[test]
fn single_writer_is_scoped_to_owner_and_ends_with_lease() {
    let home = Home::new();
    let mut first = guard(&home.0, false).unwrap();
    let mut second = guard(&home.0, false).unwrap();
    first.lock_owner("notes").unwrap();
    assert_eq!(second.lock_owner("notes").unwrap_err().code, "state_busy");
    second.lock_owner("other").unwrap();
    drop(first);
    second.lock_owner("notes").unwrap();
}

#[test]
fn snapshot_links_never_share_active_bytes_or_accept_external_aliases() {
    let home = Home::new();
    let (tx, mut generation, _, first) = restore_fixture(&home);
    let held = tx.state_guard.as_ref().unwrap();
    let path = state_path(Path::new(""), "example-tool/notes/1/value");
    generation.lock_sha256 = "d".repeat(64);
    let snap = Snapshot::candidate(&home.0, tx.host.clone(), generation.clone()).unwrap();
    FAULT.set(4);
    let next = save_checkpoint(held, &snap, || Ok(())).unwrap();
    FAULT.set(0);
    assert_ne!(next, first);
    assert_eq!(save_checkpoint(held, &snap, || Ok(())).unwrap(), next);
    let a = held
        .store
        .checkpoints
        .path
        .join(first)
        .join("data")
        .join(&path);
    let b = held
        .store
        .checkpoints
        .path
        .join(&next)
        .join("data")
        .join(&path);
    let same = |p: &Path| {
        let d = Directory::open(p.parent().unwrap()).unwrap();
        crate::fs::identity(&crate::fs::snapshot_file(&d.file, OsStr::new("value")).unwrap())
            .unwrap()
    };
    assert_eq!(same(&a), same(&b));
    let active = held
        .store
        .tree(generation.state.as_ref().unwrap())
        .unwrap()
        .path
        .join(&path);
    assert_ne!(same(&a), same(&active));
    fs::write(&active, b"updated").unwrap();
    assert_eq!(fs::read(&b).unwrap(), b"example-tool");
    let other = home.0.join("outside");
    fs::hard_link(&b, &other).unwrap();
    let cp = checkpoint::read(&held.store, &next).unwrap();
    let data = Directory::open(&held.store.checkpoints.path.join(&next).join("data")).unwrap();
    let peers = checkpoint::peers(&held.store, &cp.entries, Some(&next)).unwrap();
    assert!(checkpoint::capture(&data, &cp.owners, peers).is_err());
    fs::remove_file(other).unwrap();
    drop(data);
    let mut tx = tx;
    restore(&mut tx, &generation, &snap.generation_id, &next).unwrap();
    let restored = tx
        .state_guard
        .as_ref()
        .unwrap()
        .store
        .tree(tx.next.state.as_ref().unwrap())
        .unwrap()
        .path
        .join(&path);
    assert_ne!(same(&restored), same(&b));
    assert_eq!(fs::read(&restored).unwrap(), b"example-tool");
}

#[test]
fn retention_removes_only_superseded_unreferenced_snapshots_and_trees() {
    let home = Home::new();
    let (mut tx, mut generation, _, first) = restore_fixture(&home);
    let mut history = Vec::new();
    let mut old_tree = None;
    for i in 0..gc::KEEP + 2 {
        let view = generation.state.as_mut().unwrap();
        let store = &tx.state_guard.as_ref().unwrap().store;
        let prev = view.tree.clone();
        let tree = store.tree(view).unwrap();
        let newer = fixture(store);
        if i == 0 {
            old_tree = Some(tree.path.clone())
        }
        generation.lock_sha256 = loader::hash(&i.to_le_bytes());
        let current = Snapshot::candidate(&home.0, tx.host.clone(), generation.clone()).unwrap();
        tx.generations
            .child(&current.generation_id)
            .unwrap()
            .create_file("manifest.json", &profile::canonical(&generation))
            .unwrap();
        tx.base = Some(current);
        tx.next = generation.clone();
        tx.next.state.as_mut().unwrap().tree = newer.tree;
        tx.saved_checkpoint = None;
        before_switch(&mut tx).unwrap();
        retain_previous(&mut tx);
        generation = tx.next.clone();
        let current = generation.state.as_ref().unwrap();
        assert_eq!(current.history.first().unwrap().tree, prev);
        history.push(tx.saved_checkpoint.clone().unwrap());
        after_switch(&tx).unwrap();
        let store = &tx.state_guard.as_ref().unwrap().store;
        let kept = names(&store.checkpoints).unwrap();
        assert!(kept.len() <= gc::KEEP);
        assert!(current.history.iter().all(|p| kept.contains(&p.checkpoint)));
        assert!(store.tree(current).is_ok());
    }
    let store = &tx.state_guard.as_ref().unwrap().store;
    assert!(!store.checkpoints.path.join(first).exists());
    assert!(!store.checkpoints.path.join(&history[0]).exists());
    assert!(!old_tree.unwrap().exists());
    assert_eq!(names(&store.trees).unwrap().len(), gc::KEEP + 1);
}

fn restore_fixture(home: &Home) -> (Transaction, Generation, String, String) {
    let host = ManagedHost {
        executable: PathBuf::from("/cm-test-host/bin/codex"),
        executable_sha256: "a".repeat(64),
        inventory_sha256: "b".repeat(64),
        target: loader::TARGET.into(),
    };
    let mut transaction = Transaction::begin(&home.0, host).unwrap();
    exclusive(&mut transaction).unwrap();
    let store = &transaction.state_guard.as_ref().unwrap().store;
    let view = fixture(store);
    let tree = store.tree(&view).unwrap();
    let generation = Generation {
        schema_version: 2,
        domain: "cm.generation.v2".into(),
        state: Some(view.clone()),
        lock_sha256: "c".repeat(64),
        ..Generation::default()
    };
    let generation_id = loader::hash(&profile::canonical(&generation));
    let checkpoint = Checkpoint {
        schema_version: 1,
        domain: "cm.state-checkpoint.v1".into(),
        home_id: store.home_id.clone(),
        host: transaction.host.clone(),
        generation: generation_id.clone(),
        config_sha256: None,
        owners: view.owners.clone(),
        entries: capture_tree(&tree, &view.owners).unwrap().entries,
    };
    let bytes = profile::canonical(&checkpoint);
    let id = loader::hash(&bytes);
    let directory = store.checkpoints.child(&id).unwrap();
    directory.create_file("checkpoint.json", &bytes).unwrap();
    let data = directory.child("data").unwrap();
    for (id, owner) in &view.owners {
        capture_owner(&tree, Some(&data), id, owner, &mut Capture::default()).unwrap();
    }
    set_view(&mut transaction, view);
    (transaction, generation, generation_id, id)
}

#[test]
fn upgrade_state_copy_has_fresh_identity_and_retains_unselected_owners() {
    let source = Home::new();
    let target = Home::new();
    let (transaction, generation, _, _) = restore_fixture(&source);
    let host = transaction.host.clone();
    drop(transaction);
    let mut captured = UpgradeState::capture(&source.0, generation.state.as_ref())
        .unwrap()
        .unwrap();
    let mut candidate = Transaction::begin_candidate(&target.0, host).unwrap();
    captured.copy_into(&mut candidate).unwrap();
    let old = generation.state.unwrap();
    let new = candidate.next.state.as_ref().unwrap();
    assert_ne!(old.home_id, new.home_id);
    assert_ne!(old.tree, new.tree);
    assert_eq!(old.owners, new.owners);
    let original = captured.guard.store.tree(&old).unwrap();
    let copied = candidate
        .state_guard
        .as_ref()
        .unwrap()
        .store
        .tree(new)
        .unwrap();
    assert_eq!(
        capture_tree(&original, &old.owners).unwrap().entries,
        capture_tree(&copied, &new.owners).unwrap().entries
    );
    let relative = "example-tool/notes/1/value";
    let a = state_path(&original.path, relative);
    let b = state_path(&copied.path, relative);
    let file_identity = |path: &Path| {
        let parent = loader::open_directory(path.parent().unwrap()).unwrap();
        let file = loader::open_at(&parent, path.file_name().unwrap(), false).unwrap();
        loader::identity(&file).unwrap()
    };
    assert_ne!(file_identity(&a), file_identity(&b));
    fs::write(b, b"new candidate data").unwrap();
    assert_eq!(fs::read(a).unwrap(), b"example-tool");
    captured.revalidate().unwrap();
}

#[test]
fn upgrade_state_copy_faults_preserve_source_and_leave_no_active_candidate() {
    for point in [1, 3] {
        let source = Home::new();
        let target = Home::new();
        let (transaction, generation, _, _) = restore_fixture(&source);
        let host = transaction.host.clone();
        drop(transaction);
        let mut captured = UpgradeState::capture(&source.0, generation.state.as_ref())
            .unwrap()
            .unwrap();
        let mut candidate = Transaction::begin_candidate(&target.0, host).unwrap();
        FAULT.set(point);
        let result = captured.copy_into(&mut candidate);
        FAULT.set(0);
        assert!(result.is_err());
        assert!(candidate.next.state.is_none());
        assert!(!target.0.join("current").exists());
        let store = &candidate.state_guard.as_ref().unwrap().store;
        assert!(
            names(&store.trees)
                .unwrap()
                .iter()
                .all(|name| !name.ends_with(".tmp"))
        );
        captured.revalidate().unwrap();
    }
}

#[test]
fn upgrade_state_busy_incompatible_and_changed_inputs_fail_closed() {
    let source = Home::new();
    let (transaction, generation, _, _) = restore_fixture(&source);
    assert!(UpgradeState::capture(&source.0, generation.state.as_ref()).is_err());
    drop(transaction);
    let captured = UpgradeState::capture(&source.0, generation.state.as_ref())
        .unwrap()
        .unwrap();
    assert!(
        captured
            .check_contracts(&BTreeMap::from([("example-tool".into(), owner(2))]))
            .is_err()
    );
    let tree = captured
        .guard
        .store
        .tree(generation.state.as_ref().unwrap())
        .unwrap();
    let path = tree.path.join("example-tool/notes/1/value");
    fs::rename(&path, tree.path.join("replaced-inode")).unwrap();
    fs::write(path, b"example-tool").unwrap();
    assert!(captured.revalidate().is_err());
}

#[test]
fn restore_interruption_preserves_active_view_and_checkpoint_before_retry() {
    let home = Home::new();
    let (mut transaction, target, generation, checkpoint) = restore_fixture(&home);
    let before = profile::canonical(&transaction.next);
    FAULT.set(1);
    assert!(restore(&mut transaction, &target, &generation, &checkpoint).is_err());
    FAULT.set(0);
    assert_eq!(profile::canonical(&transaction.next), before);
    assert!(!home.0.join("current").exists());
    let store = &transaction.state_guard.as_ref().unwrap().store;
    assert!(
        names(&store.trees)
            .unwrap()
            .iter()
            .all(|name| !name.ends_with(".tmp"))
    );
    restore(&mut transaction, &target, &generation, &checkpoint).unwrap();
    let after = transaction.next.state.as_ref().unwrap();
    assert_ne!(after.tree, target.state.as_ref().unwrap().tree);
    let store = &transaction.state_guard.as_ref().unwrap().store;
    assert_eq!(
        fs::read(
            store
                .tree(after)
                .unwrap()
                .path
                .join("example-tool/notes/1/value")
        )
        .unwrap(),
        b"example-tool"
    );
    assert!(
        store
            .checkpoints
            .path
            .join(&checkpoint)
            .join("data/example-tool/notes/1/value")
            .is_file()
    );
    transaction
        .state_guard
        .as_ref()
        .unwrap()
        .revalidate()
        .unwrap();
}

#[test]
fn checkpoint_binding_and_data_corruption_are_rejected_before_publication() {
    for field in ["home", "host", "generation", "config", "owner", "data"] {
        let home = Home::new();
        let (mut transaction, target, generation, id) = restore_fixture(&home);
        let before = profile::canonical(&transaction.next);
        let store = &transaction.state_guard.as_ref().unwrap().store;
        let directory = store.checkpoints.path.join(&id);
        let manifest = directory.join("checkpoint.json");
        let mut checkpoint: Checkpoint =
            serde_json::from_slice(&fs::read(&manifest).unwrap()).unwrap();
        match field {
            "home" => checkpoint.home_id = "d".repeat(64),
            "host" => checkpoint.host.executable_sha256 = "d".repeat(64),
            "generation" => checkpoint.generation = "d".repeat(64),
            "config" => checkpoint.config_sha256 = Some("d".repeat(64)),
            "owner" => checkpoint.owners.get_mut("example-tool").unwrap().version = 2,
            "data" => fs::write(
                directory.join("data/example-tool/notes/1/value"),
                b"corrupted",
            )
            .unwrap(),
            _ => unreachable!(),
        }
        let bytes = profile::canonical(&checkpoint);
        fs::write(&manifest, &bytes).unwrap();
        let new_id = loader::hash(&bytes);
        if id != new_id {
            fs::rename(&directory, store.checkpoints.path.join(&new_id)).unwrap();
        }
        assert!(
            restore(&mut transaction, &target, &generation, &new_id).is_err(),
            "{field}"
        );
        assert_eq!(profile::canonical(&transaction.next), before);
        assert!(!home.0.join("current").exists());
    }
}

#[test]
fn enospc_during_restore_preserves_source_and_active_view() {
    let home = Home::new();
    let (mut transaction, target, generation, checkpoint) = restore_fixture(&home);
    let before = profile::canonical(&transaction.next);
    FAULT.set(3);
    assert!(restore(&mut transaction, &target, &generation, &checkpoint).is_err());
    FAULT.set(0);
    assert_eq!(profile::canonical(&transaction.next), before);
    assert!(!home.0.join("current").exists());
    let store = &transaction.state_guard.as_ref().unwrap().store;
    assert_eq!(
        fs::read(
            store
                .tree(target.state.as_ref().unwrap())
                .unwrap()
                .path
                .join("example-tool/notes/1/value")
        )
        .unwrap(),
        b"example-tool"
    );
    assert!(
        names(&store.trees)
            .unwrap()
            .iter()
            .all(|name| !name.ends_with(".tmp"))
    );
}

#[test]
#[ignore = "spawned only by state_live_process_lease_is_released_by_sigkill"]
fn state_lease_child() {
    let home = std::env::var_os("CM_TEST_STATE_HOME").expect("child profile");
    let _held = guard(Path::new(&home), false).unwrap();
    // libtest writes the test name before the child runs in serial mode.
    println!("\nstate-lease-ready");
    std::io::stdout().flush().unwrap();
    let mut line = String::new();
    std::io::stdin().read_line(&mut line).unwrap();
}

#[test]
#[ignore = "spawned only by helper_exec_does_not_inherit_the_state_lease"]
fn state_unrelated_child() {
    println!("\nstate-helper-ready");
    std::io::stdout().flush().unwrap();
    let mut line = String::new();
    std::io::stdin().read_line(&mut line).unwrap();
}

#[test]
fn helper_exec_does_not_inherit_the_state_lease() {
    let home = Home::new();
    let held = guard(&home.0, false).unwrap();
    let mut child = Process::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "state::tests::state_unrelated_child",
            "--ignored",
            "--nocapture",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    loop {
        let mut line = String::new();
        assert_ne!(
            output.read_line(&mut line).unwrap(),
            0,
            "helper exited before barrier"
        );
        if line.trim() == "state-helper-ready" {
            break;
        }
    }
    drop(held);
    let exclusive = guard(&home.0, true).unwrap();
    assert!(child.try_wait().unwrap().is_none());
    drop(child.stdin.take());
    assert!(child.wait().unwrap().success());
    exclusive.revalidate().unwrap();
}

#[test]
fn state_live_process_lease_is_released_by_sigkill() {
    let home = Home::new();
    let mut child = Process::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "state::tests::state_lease_child",
            "--ignored",
            "--nocapture",
        ])
        .env("CM_TEST_STATE_HOME", &home.0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    loop {
        let mut line = String::new();
        assert_ne!(
            output.read_line(&mut line).unwrap(),
            0,
            "lease child exited before barrier"
        );
        if line.trim() == "state-lease-ready" {
            break;
        }
    }
    assert_eq!(guard(&home.0, true).err().unwrap().code, "state_busy");
    let other_reader = guard(&home.0, false).unwrap();
    drop(other_reader);
    child.kill().unwrap();
    assert!(!child.wait().unwrap().success());
    assert!(guard(&home.0, true).is_ok());
}
