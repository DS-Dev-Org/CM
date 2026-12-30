// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! Owned file state is separate from the ABI's process-local scope values.
use std::collections::BTreeMap;
use std::collections::BTreeSet;
mod checkpoint;
mod gc;
pub(crate) use gc::{after_switch, before_switch, retain_previous};
use std::ffi::OsStr;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::LoadError;
use crate::config::Options;
use crate::fs::{
    Handle as File, Inode, MetadataStamp, Pin as SharedPin, PrivateMetadata as Metadata,
};
use crate::loader;
use crate::manifest::Manifest;
use crate::package::ManagedHost;
use crate::profile::{self, Directory, Generation, Snapshot, Transaction};

pub(crate) const CAPABILITY: &str = "state.files.v1";
const MAX_BYTES: u64 = 1024 * 1024 * 1024;
const MAX_ENTRIES: usize = 4096;
const MAX_CHECKPOINT: u64 = 16 * 1024 * 1024;
const MAX_TOTAL_ENTRIES: usize = MAX_ENTRIES * 32;

type Result<T> = std::result::Result<T, LoadError>;

type Pin = SharedPin<MetadataStamp>;

fn file_metadata(file: &File) -> Result<Metadata> {
    crate::fs::private_metadata(file).map_err(|error| {
        if error.kind() == std::io::ErrorKind::InvalidData {
            failure("input_drift", &error.to_string())
        } else {
            io(error)
        }
    })
}

fn failure(code: &str, message: &str) -> LoadError {
    LoadError::input(code, "", message)
}

fn io(error: std::io::Error) -> LoadError {
    failure(
        "state_ownership",
        &format!(
            "managed state filesystem operation failed: {:?}",
            error.kind()
        ),
    )
}

pub(crate) fn component(value: &str) -> bool {
    loader::identifier(value) && value != "." && value != ".."
}

fn state_path(root: &Path, relative: &str) -> PathBuf {
    root.join(relative.split('/').collect::<PathBuf>())
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Owner {
    pub schema: String,
    pub version: u32,
    pub object_sha256: String,
}

impl Owner {
    fn validate(&self) -> bool {
        component(&self.schema) && self.version > 0 && loader::digest(&self.object_sha256)
    }

    fn compatible(&self, other: &Self) -> bool {
        self.schema == other.schema && self.version == other.version
    }

    fn relative(&self, id: &str) -> String {
        format!("{id}/{}/{}", self.schema, self.version)
    }
}

pub(crate) fn declaration(manifest: &Manifest, object: &str) -> Result<Option<Owner>> {
    if !manifest
        .compat
        .required_capabilities
        .iter()
        .any(|cap| cap == CAPABILITY)
    {
        return Ok(None);
    }
    let Some(state) = &manifest.state else {
        return Err(failure(
            "state_compatibility",
            "file state requires an owned state declaration",
        ));
    };
    let owner = Owner {
        schema: state.schema.clone(),
        version: state.version,
        object_sha256: object.into(),
    };
    if state.owner != manifest.id || !component(&state.owner) || !owner.validate() {
        return Err(failure(
            "state_ownership",
            "invalid file state owner/schema/version",
        ));
    }
    Ok(Some(owner))
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Cleanup {
    tree: String,
    owner: String,
    schema: String,
    version: u32,
    operation: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct View {
    schema_version: u32,
    domain: String,
    home_id: String,
    tree: String,
    owners: BTreeMap<String, Owner>,
    cleanups: BTreeMap<String, Cleanup>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    history: Vec<gc::Point>,
}

impl View {
    pub(crate) fn validate(&self) -> Result<()> {
        if self.schema_version != 1
            || self.domain != "cm.file-state.v1"
            || !loader::digest(&self.home_id)
            || !loader::digest(&self.tree)
            || self.owners.len() > 4096
            || self.cleanups.len() > 4096
            || !gc::valid(&self.history)
            || self
                .owners
                .iter()
                .any(|(id, owner)| !component(id) || !owner.validate())
            || self.cleanups.iter().any(|(id, operation)| {
                !component(id)
                    || id != &operation.owner
                    || !component(&operation.schema)
                    || operation.version == 0
                    || !loader::digest(&operation.tree)
                    || !loader::digest(&operation.operation)
            })
        {
            return Err(failure("state_ownership", "invalid versioned state view"));
        }
        Ok(())
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Identity {
    schema_version: u32,
    domain: String,
    home_id: String,
    home_device: u64,
    home_inode: Inode,
    state_device: u64,
    state_inode: Inode,
    lease_device: u64,
    lease_inode: Inode,
}

impl Identity {
    fn validate(
        &self,
        bytes: &[u8],
        home: &Directory,
        root: &Directory,
        lease: &File,
    ) -> Result<()> {
        let home = file_metadata(&home.file)?;
        let root = file_metadata(&root.file)?;
        let lease = file_metadata(lease)?;
        if self.schema_version != 1
            || self.domain != "cm.state-home.v1"
            || !loader::digest(&self.home_id)
            || profile::canonical(self) != bytes
            || (self.home_device, self.home_inode) != (home.dev(), home.ino())
            || (self.state_device, self.state_inode) != (root.dev(), root.ino())
            || (self.lease_device, self.lease_inode) != (lease.dev(), lease.ino())
        {
            return Err(failure("state_ownership", "invalid state home identity"));
        }
        Ok(())
    }
}

fn random_id() -> Result<String> {
    let mut bytes = [0_u8; 32];
    loader::random_bytes(&mut bytes).map_err(io)?;
    Ok(loader::hash(&bytes))
}

fn present(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(io(error)),
    }
}

fn names(directory: &Directory) -> Result<BTreeSet<String>> {
    directory
        .check()
        .map_err(|_| failure("input_drift", "state directory changed"))?;
    let mut result = BTreeSet::new();
    for name in
        crate::fs::entries(&directory.file).map_err(|error| io(std::io::Error::other(error)))?
    {
        let name = name.map_err(|error| io(std::io::Error::other(error)))?;
        let name = name
            .to_str()
            .ok_or_else(|| failure("state_ownership", "non-UTF8 state path"))?;
        if name.is_empty() || name == "." || name == ".." || name.len() > 512 {
            return Err(failure("state_ownership", "invalid state path component"));
        }
        if result.len() >= MAX_TOTAL_ENTRIES {
            return Err(failure("state_budget", "state entry budget exceeded"));
        }
        result.insert(name.to_owned());
    }
    Ok(result)
}

fn open_child(parent: &Directory, name: &str) -> Result<Directory> {
    let file = loader::open_at(&parent.file, OsStr::new(name), true)
        .map_err(|_| failure("state_ownership", "expected owned state directory"))?;
    let child = Directory {
        file,
        path: parent.path.join(name),
    };
    child
        .check()
        .map_err(|_| failure("state_ownership", "unsafe state directory"))?;
    Ok(child)
}

fn regular(parent: &Directory, name: &str) -> Result<File> {
    parent
        .check()
        .map_err(|_| failure("input_drift", "state directory changed"))?;
    crate::fs::private_regular(&parent.file, OsStr::new(name))
        .map_err(|error| failure("state_ownership", &error))
}

struct Store {
    home: Directory,
    root: Directory,
    trees: Directory,
    checkpoints: Directory,
    lease: File,
    identity: Pin,
    home_id: String,
}

struct OpenOptions<'a> {
    home: &'a Path,
    exclusive: bool,
    initialize: bool,
    acquire_lease: bool,
}

impl Store {
    fn open(options: OpenOptions<'_>) -> Result<Self> {
        let OpenOptions {
            home,
            exclusive,
            initialize,
            acquire_lease,
        } = options;
        let child = |parent: &Directory, name: &str| {
            if initialize {
                parent.child(name)
            } else {
                open_child(parent, name).map_err(|error| error.to_string())
            }
        };
        let home =
            Directory::open(home).map_err(|_| failure("state_ownership", "unsafe CM home"))?;
        let state =
            child(&home, "state").map_err(|_| failure("state_ownership", "unsafe state parent"))?;
        let root = child(&state, "cm-files-v1")
            .map_err(|_| failure("state_ownership", "unsafe state namespace"))?;
        let identity_path = root.path.join("identity.json");
        if !present(&identity_path)?
            && names(&root)?.iter().any(|name| {
                name != ".lease" && !(name.starts_with(".identity.") && name.ends_with(".tmp"))
            })
        {
            return Err(failure(
                "state_ownership",
                "refusing to adopt an unmarked state namespace",
            ));
        }
        let lease =
            crate::fs::open_lock(&root.file, OsStr::new(".lease"), initialize).map_err(|e| {
                if e.kind() == std::io::ErrorKind::WouldBlock || e.raw_os_error() == Some(32) {
                    failure("state_busy", "state lease is in use")
                } else {
                    failure("state_ownership", "unsafe state lease")
                }
            })?;
        let metadata = file_metadata(&lease)?;
        if acquire_lease {
            loader::try_lock(&lease, exclusive).map_err(|error| {
                if error.kind() == std::io::ErrorKind::WouldBlock {
                    failure(
                        "state_busy",
                        "state is in use; exit CM runtimes before this operation",
                    )
                } else {
                    io(error)
                }
            })?;
        }
        if !present(&identity_path)? {
            if !initialize {
                return Err(failure(
                    "state_ownership",
                    "source state has no home identity",
                ));
            }
            let home_metadata = file_metadata(&home.file)?;
            let state_metadata = file_metadata(&root.file)?;
            let identity = Identity {
                schema_version: 1,
                domain: "cm.state-home.v1".into(),
                home_id: random_id()?,
                home_device: home_metadata.dev(),
                home_inode: home_metadata.ino(),
                state_device: state_metadata.dev(),
                state_inode: state_metadata.ino(),
                lease_device: metadata.dev(),
                lease_inode: metadata.ino(),
            };
            let temporary = profile::temporary("identity");
            root.create_file(&temporary, &profile::canonical(&identity))
                .map_err(|_| failure("state_ownership", "cannot prepare state home identity"))?;
            let published = root
                .publish(&temporary, "identity.json")
                .map_err(|_| failure("state_ownership", "cannot publish state home identity"))?;
            if !published {
                unlink(&root, &temporary, false)?;
            }
        }
        let (bytes, pin) = read_marker(&root, "identity.json", 4096)
            .map_err(|_| failure("state_ownership", "invalid state home identity"))?;
        let identity: Identity = serde_json::from_slice(&bytes)
            .map_err(|_| failure("state_ownership", "invalid state home identity"))?;
        identity.validate(&bytes, &home, &root, &lease)?;
        let trees = child(&root, "trees")
            .map_err(|_| failure("state_ownership", "unsafe working trees"))?;
        let checkpoints = child(&root, "checkpoints")
            .map_err(|_| failure("state_ownership", "unsafe checkpoints"))?;
        let result = Self {
            home,
            root,
            trees,
            checkpoints,
            lease,
            identity: pin,
            home_id: identity.home_id,
        };
        result.revalidate()?;
        Ok(result)
    }

    fn revalidate(&self) -> Result<()> {
        for directory in [&self.home, &self.root, &self.trees, &self.checkpoints] {
            directory
                .check()
                .map_err(|_| failure("input_drift", "state directory identity changed"))?;
        }
        self.identity
            .revalidate_metadata()
            .map_err(|_| failure("input_drift", "state home identity changed"))?;
        let current = crate::fs::open_lock(&self.root.file, OsStr::new(".lease"), false)
            .map_err(|_| failure("input_drift", "state lease changed"))?;
        let identity = |file: &File| loader::identity(file).map_err(|e| failure("input_drift", &e));
        if identity(&self.lease)? != identity(&current)? {
            return Err(failure("input_drift", "state lease inode changed"));
        }
        Ok(())
    }

    fn tree(&self, view: &View) -> Result<Directory> {
        view.validate()?;
        if view.home_id != self.home_id {
            return Err(failure(
                "state_ownership",
                "state view belongs to a different home",
            ));
        }
        open_child(&self.trees, &view.tree)
    }
}

fn read_marker(parent: &Directory, name: &str, limit: u64) -> Result<(Vec<u8>, Pin)> {
    let mut file = regular(parent, name)?;
    let before = file_metadata(&file)?;
    if before.len() > limit {
        return Err(failure("state_budget", "state marker exceeds byte limit"));
    }
    let mut bytes = Vec::new();
    (&mut file)
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(io)?;
    if bytes.len() as u64 != before.len() || before != file_metadata(&file)? {
        return Err(failure("input_drift", "state marker changed while reading"));
    }
    let pin = Pin::from_metadata(parent.path.join(name), before, false);
    Ok((bytes, pin))
}

pub(crate) struct Guard {
    store: Store,
    pins: Vec<Pin>,
    writers: Vec<File>,
}

impl Guard {
    fn lock_owner(&mut self, id: &str) -> Result<()> {
        let lock_name = format!(".writer-{}", loader::hash(id.as_bytes()));
        let writer = crate::fs::open_lock(&self.store.root.file, OsStr::new(&lock_name), true)
            .map_err(|_| failure("state_ownership", "unsafe mod writer lease").owner(id, None))?;
        crate::fs::try_lock(&writer, true).map_err(|_| {
            failure("state_busy", "another CM process owns this mod's state").owner(id, None)
        })?;
        self.writers.push(writer);

        Ok(())
    }
    pub(crate) fn state_dir(&self, view: &View, id: &str) -> Result<Option<PathBuf>> {
        let Some(owner) = view.owners.get(id) else {
            return Ok(None);
        };
        Ok(Some(
            owner_directory(&self.store.tree(view)?, id, owner)?.path,
        ))
    }

    pub(crate) fn revalidate(&self) -> Result<()> {
        self.store.revalidate()?;
        for pin in &self.pins {
            pin.revalidate_metadata()
                .map_err(|error| failure("input_drift", &error))?;
        }
        Ok(())
    }
}

pub(crate) struct UpgradeState {
    guard: Guard,
    view: Option<View>,
}

impl UpgradeState {
    pub(crate) fn capture(home: &Path, view: Option<&View>) -> Result<Option<Self>> {
        if view.is_none() && !present(&state_path(home, "state/cm-files-v1"))? {
            return Ok(None);
        }
        if let Some(view) = view {
            view.validate()?;
        }
        if view.is_some_and(|view| !view.cleanups.is_empty()) {
            return Err(failure(
                "state_ownership",
                "finish pending state cleanup before upgrade",
            ));
        }
        let store = Store::open(OpenOptions {
            home,
            exclusive: true,
            initialize: false,
            acquire_lease: true,
        })?;
        let pins = view
            .map(|view| {
                let tree = store.tree(view)?;
                capture_tree(&tree, &view.owners).map(|captured| captured.pins)
            })
            .transpose()?
            .unwrap_or_default();
        let result = Self {
            guard: Guard {
                store,
                pins,
                writers: Vec::new(),
            },
            view: view.cloned(),
        };
        result.revalidate()?;
        Ok(Some(result))
    }

    pub(crate) fn objects(&self) -> Vec<(String, String)> {
        self.view
            .iter()
            .flat_map(|view| &view.owners)
            .map(|(id, owner)| (id.clone(), owner.object_sha256.clone()))
            .collect()
    }

    pub(crate) fn revalidate(&self) -> Result<()> {
        self.guard.revalidate()
    }

    pub(crate) fn check_contracts(&self, contracts: &BTreeMap<String, Owner>) -> Result<()> {
        let Some(view) = &self.view else {
            return self.revalidate();
        };
        let tree = self.guard.store.tree(view)?;
        for (id, next) in contracts {
            if let Some(old) = view.owners.get(id)
                && !old.compatible(next)
                && !empty_owner(&tree, id, old)?
            {
                return Err(failure(
                    "state_compatibility",
                    "source state schema/version differs; no inverse migration is declared",
                )
                .owner(id, None));
            }
        }
        self.revalidate()
    }

    pub(crate) fn copy_into(&mut self, transaction: &mut Transaction) -> Result<()> {
        let Some(source_view) = &self.view else {
            return self.revalidate();
        };
        exclusive(transaction)?;
        let target = transaction
            .state_guard
            .as_ref()
            .expect("candidate state guard");
        let source = self.guard.store.tree(source_view)?;
        let temporary = profile::temporary("upgrade-state");
        let stage = target
            .store
            .trees
            .staging(&temporary)
            .map_err(|_| failure("state_ownership", "cannot prepare candidate state"))?;
        let stage_identity = loader::identity(&stage.file).map_err(|e| profile::failure(&e))?;
        let mut view = new_view(&target.store)?;
        view.owners = source_view.owners.clone();
        let result = (|| {
            let mut copied = Capture::default();
            for (id, owner) in &view.owners {
                capture_owner(&source, Some(&stage), id, owner, &mut copied)?;
            }
            self.guard.pins.extend(copied.pins);
            self.revalidate()?;
            target.revalidate()?;
            fault(1)?;
            let tree = random_id()?;
            drop(stage);
            if !target
                .store
                .trees
                .publish(&temporary, &tree)
                .map_err(|_| failure("state_ownership", "cannot publish candidate state"))?
            {
                return Err(failure(
                    "state_ownership",
                    "candidate state identity collision",
                ));
            }
            Ok(tree)
        })();
        if result.is_err() {
            let _ = profile::discard(&target.store.trees, &temporary, stage_identity);
        }
        view.tree = result?;
        let captured = capture_tree(&target.store.tree(&view)?, &view.owners)?;
        transaction
            .state_guard
            .as_mut()
            .expect("candidate state guard")
            .pins
            .extend(captured.pins);
        set_view(transaction, view);
        Ok(())
    }
}

fn unlink(parent: &Directory, name: &str, directory: bool) -> Result<()> {
    parent
        .check()
        .map_err(|_| failure("input_drift", "unlink parent changed"))?;
    let name = OsStr::new(name);
    let file = crate::fs::open_at(&parent.file, name, directory)
        .map_err(|e| failure("state_ownership", &e))?;
    let expected = crate::fs::identity(&file).map_err(|e| profile::failure(&e))?;
    drop(file);
    parent
        .remove_entry(name, expected, directory, false)
        .map_err(|e| profile::failure(&e))
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Record {
    directory: bool,
    #[cfg_attr(windows, serde(rename = "attributes"))]
    mode: u32,
    #[cfg(windows)]
    descriptor: String,
    size: u64,
    sha256: Option<String>,
}

#[derive(Default)]
struct Capture {
    entries: BTreeMap<String, Record>,
    files: checkpoint::Files,
    pins: Vec<Pin>,
}

#[derive(Default)]
struct Budget {
    entries: usize,
    bytes: u64,
}

fn record(capture: &mut Capture, budget: &mut Budget, relative: &str, value: Record) -> Result<()> {
    if relative.len() > 512
        || relative.split('/').count() > 16
        || budget.entries >= MAX_ENTRIES
        || capture.entries.len() >= MAX_TOTAL_ENTRIES
    {
        return Err(failure(
            "state_budget",
            "state path/depth/entry budget exceeded",
        ));
    }
    budget.entries += 1;
    if capture.entries.insert(relative.into(), value).is_some() {
        return Err(failure("state_ownership", "duplicate state entry"));
    }
    Ok(())
}

fn copy_file(
    source: &Directory,
    destination: Option<&Directory>,
    name: &str,
    relative: &str,
    budget: &mut Budget,
    capture: &mut Capture,
) -> Result<()> {
    let mut input = capture.files.open(source, name, relative)?;
    let before = file_metadata(&input)?;
    if before.len() > MAX_BYTES.saturating_sub(budget.bytes) {
        return Err(failure("state_budget", "state owner exceeds 1 GiB"));
    }
    let mut output = if let Some(dest) = destination {
        capture
            .files
            .output(&input, dest, name, relative, before.len())?
    } else {
        None
    };
    let mut digest = Sha256::new();
    let mut bytes = 0_u64;
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let length = input.read(&mut buffer).map_err(io)?;
        if length == 0 {
            break;
        }
        bytes += length as u64;
        if bytes > before.len() || bytes > MAX_BYTES.saturating_sub(budget.bytes) {
            return Err(failure("state_budget", "state file grew beyond its bound"));
        }
        digest.update(&buffer[..length]);
        if let Some(output) = &mut output {
            fault(3)?;
            output.write_all(&buffer[..length]).map_err(io)?;
        }
    }
    if bytes != before.len() || before != file_metadata(&input)? {
        return Err(failure("input_drift", "state file changed while copying"));
    }
    if let Some(output) = &output {
        crate::fs::copy_metadata(output, &input).map_err(|e| profile::failure(&e))?;
    }
    budget.bytes += bytes;
    record(
        capture,
        budget,
        relative,
        Record {
            directory: false,
            mode: before.record_mode(),
            #[cfg(windows)]
            descriptor: before.descriptor.clone(),
            size: bytes,
            sha256: Some(format!("{:x}", digest.finalize())),
        },
    )?;
    capture
        .pins
        .push(Pin::from_metadata(source.path.join(name), before, false));
    Ok(())
}

fn walk(
    source: &Directory,
    destination: Option<&Directory>,
    relative: &str,
    budget: &mut Budget,
    capture: &mut Capture,
) -> Result<()> {
    let before = file_metadata(&source.file)?;
    record(
        capture,
        budget,
        relative,
        Record {
            directory: true,
            mode: before.record_mode(),
            #[cfg(windows)]
            descriptor: before.descriptor.clone(),
            size: 0,
            sha256: None,
        },
    )?;
    let entries = names(source)?;
    for name in &entries {
        let path = format!("{relative}/{name}");
        if path.len() > 512 || path.split('/').count() > 16 {
            return Err(failure("state_budget", "state path/depth budget exceeded"));
        }
        if let Ok(child) = open_child(source, name) {
            let target = destination
                .map(|parent| parent.child(name))
                .transpose()
                .map_err(|_| failure("state_ownership", "cannot create state directory"))?;
            walk(&child, target.as_ref(), &path, budget, capture)?;
        } else {
            copy_file(source, destination, name, &path, budget, capture)?;
        }
    }
    if entries != names(source)? || before != file_metadata(&source.file)? {
        return Err(failure(
            "input_drift",
            "state directory changed while copying",
        ));
    }
    if let Some(destination) = destination {
        crate::fs::copy_metadata(&destination.file, &source.file)
            .map_err(|e| profile::failure(&e))?;
    }
    capture
        .pins
        .push(Pin::from_metadata(source.path.clone(), before, true));
    Ok(())
}

fn owner_directory(root: &Directory, id: &str, owner: &Owner) -> Result<Directory> {
    let id_root = open_child(root, id)?;
    let schema = open_child(&id_root, &owner.schema)?;
    let version = owner.version.to_string();
    if names(&id_root)? != BTreeSet::from([owner.schema.clone()])
        || names(&schema)? != BTreeSet::from([version.clone()])
    {
        return Err(failure(
            "state_ownership",
            "unexpected owner/schema state directories",
        ));
    }
    open_child(&schema, &version)
}

fn empty_owner(root: &Directory, id: &str, owner: &Owner) -> Result<bool> {
    Ok(names(&owner_directory(root, id, owner)?)?.is_empty())
}

fn create_owner(root: &Directory, id: &str, owner: &Owner) -> Result<[Directory; 3]> {
    let create = || {
        let id = root.child(id)?;
        let schema = id.child(&owner.schema)?;
        let version = schema.child(&owner.version.to_string())?;
        Ok([id, schema, version])
    };
    create().map_err(|_: String| failure("state_ownership", "cannot create owned state path"))
}

fn capture_owner(
    root: &Directory,
    destination: Option<&Directory>,
    id: &str,
    owner: &Owner,
    capture: &mut Capture,
) -> Result<()> {
    let source = owner_directory(root, id, owner)?;
    let target = destination
        .map(|root| create_owner(root, id, owner))
        .transpose()?;
    let mut budget = Budget::default();
    // Header directories are also bounded and recorded, without traversing another owner.
    for relative in [id.to_owned(), format!("{id}/{}", owner.schema)] {
        let directory = Directory::open(&state_path(&root.path, &relative))
            .map_err(|_| failure("state_ownership", "unsafe state header directory"))?;
        let metadata = file_metadata(&directory.file)?;
        record(
            capture,
            &mut budget,
            &relative,
            Record {
                directory: true,
                mode: metadata.record_mode(),
                #[cfg(windows)]
                descriptor: metadata.descriptor.clone(),
                size: 0,
                sha256: None,
            },
        )?;
        capture
            .pins
            .push(Pin::from_metadata(directory.path, metadata, true));
    }
    walk(
        &source,
        target.as_ref().map(|directories| &directories[2]),
        &owner.relative(id),
        &mut budget,
        capture,
    )?;
    if let Some(target) = &target {
        for (relative, new) in [
            (format!("{id}/{}", owner.schema), &target[1]),
            (id.to_owned(), &target[0]),
        ] {
            let old = Directory::open(&state_path(&root.path, &relative))
                .map_err(|_| failure("state_ownership", "unsafe state header"))?;
            crate::fs::copy_metadata(&new.file, &old.file).map_err(|e| profile::failure(&e))?;
        }
    }
    Ok(())
}

fn capture_tree(root: &Directory, owners: &BTreeMap<String, Owner>) -> Result<Capture> {
    capture_with(root, owners, checkpoint::Files::default())
}

fn capture_with(
    root: &Directory,
    owners: &BTreeMap<String, Owner>,
    files: checkpoint::Files,
) -> Result<Capture> {
    if names(root)? != owners.keys().cloned().collect() {
        return Err(failure(
            "state_ownership",
            "working tree contains unowned entries",
        ));
    }
    let mut capture = Capture {
        files,
        ..Default::default()
    };
    for (id, owner) in owners {
        capture_owner(root, None, id, owner, &mut capture)?;
    }
    capture.pins.push(Pin::from_metadata(
        root.path.clone(),
        file_metadata(&root.file)?,
        true,
    ));
    for pin in &capture.pins {
        pin.revalidate_metadata()
            .map_err(|error| failure("input_drift", &error))?;
    }
    Ok(capture)
}

fn set_view(transaction: &mut Transaction, view: View) {
    transaction.next.schema_version = 2;
    transaction.next.domain = "cm.generation.v2".into();
    transaction.next.state = Some(view);
}

fn new_view(store: &Store) -> Result<View> {
    Ok(View {
        schema_version: 1,
        domain: "cm.file-state.v1".into(),
        home_id: store.home_id.clone(),
        tree: random_id()?,
        owners: BTreeMap::new(),
        cleanups: BTreeMap::new(),
        history: Vec::new(),
    })
}

fn guard(home: &Path, exclusive: bool) -> Result<Guard> {
    Ok(Guard {
        store: Store::open(OpenOptions {
            home,
            exclusive,
            initialize: true,
            acquire_lease: true,
        })?,
        writers: Vec::new(),
        pins: Vec::new(),
    })
}

pub(crate) fn exclusive(transaction: &mut Transaction) -> Result<()> {
    if transaction.state_guard.is_none() {
        transaction.state_guard = Some(guard(&transaction.root.path, true)?);
    }
    Ok(())
}

/// A preview observes existing owned state without creating it or taking a runtime lease.
pub(crate) fn preview(
    home: &Path,
    generation: &Generation,
    contracts: &BTreeMap<String, Owner>,
) -> Result<()> {
    let Some(view) = &generation.state else {
        return Ok(());
    };
    view.validate()?;
    let store = Store::open(OpenOptions {
        home,
        exclusive: false,
        initialize: false,
        acquire_lease: false,
    })?;
    let tree = store.tree(view)?;
    let capture = capture_tree(&tree, &view.owners)?;
    for (id, next) in contracts {
        if let Some(old) = view.owners.get(id)
            && !old.compatible(next)
            && !empty_owner(&tree, id, old)?
        {
            return Err(
                failure("state_compatibility", "state schema/version differs").owner(id, None),
            );
        }
        if !view.owners.contains_key(id)
            && generation.enabled.contains(id)
            && let Some(operation) = view.cleanups.get(id)
        {
            let pending = open_child(&store.trees, &operation.tree)?;
            if present(&pending.path.join(id))? {
                return Err(failure(
                    "state_ownership",
                    "finish pending state cleanup before installation",
                ));
            }
            pending
                .check()
                .map_err(|_| failure("input_drift", "pending cleanup tree changed"))?;
        }
    }
    for pin in capture.pins {
        pin.revalidate_metadata()
            .map_err(|error| failure("input_drift", &error))?;
    }
    store.revalidate()
}

pub(crate) fn reconcile(
    transaction: &mut Transaction,
    contracts: &BTreeMap<String, Owner>,
) -> Result<()> {
    let old_view = transaction.next.state.clone();
    if old_view.is_none()
        && contracts
            .keys()
            .all(|id| !transaction.next.enabled.contains(id))
    {
        return Ok(());
    }
    let changed = contracts.iter().any(|(id, owner)| {
        match old_view.as_ref().and_then(|v| v.owners.get(id)) {
            Some(old) => old != owner,
            None => transaction.next.enabled.contains(id),
        }
    });
    if transaction.state_guard.is_none() {
        transaction.state_guard = Some(guard(&transaction.root.path, changed)?);
    }
    let held = transaction.state_guard.as_ref().expect("state guard");
    let mut view = match &old_view {
        Some(view) => view.clone(),
        None => new_view(&held.store)?,
    };
    let old_tree = old_view
        .as_ref()
        .map(|old| held.store.tree(old))
        .transpose()?;
    let mut rebuild = old_view.is_none();
    let mut retained = view.owners.clone();
    for (id, owner) in contracts {
        match retained.get(id) {
            Some(old) if old.compatible(owner) => {
                view.owners.insert(id.clone(), owner.clone());
            }
            Some(old) => {
                if !empty_owner(old_tree.as_ref().expect("old tree"), id, old)? {
                    return Err(failure("state_compatibility", "state schema/version differs; restore a matching checkpoint or explicitly clean offline").owner(id, None));
                }
                retained.remove(id);
                view.owners.remove(id);
                if transaction.next.enabled.contains(id) {
                    view.owners.insert(id.clone(), owner.clone());
                }
                rebuild = true;
            }
            None if transaction.next.enabled.contains(id) => {
                if let Some(operation) = view.cleanups.get(id) {
                    let tree = open_child(&held.store.trees, &operation.tree)?;
                    if present(&tree.path.join(id))? {
                        return Err(failure(
                            "state_ownership",
                            "finish the previous cleanup before creating new state",
                        ));
                    }
                }
                view.owners.insert(id.clone(), owner.clone());
                rebuild = true;
            }
            None => {}
        }
    }
    if rebuild {
        let temporary = profile::temporary("state");
        let stage = held
            .store
            .trees
            .staging(&temporary)
            .map_err(|_| failure("state_ownership", "cannot prepare state tree"))?;
        let stage_identity = loader::identity(&stage.file).map_err(|e| profile::failure(&e))?;
        let result = (|| {
            let mut source_pins = Vec::new();
            if let Some(old_tree) = &old_tree {
                // Validate the entire source before copying any owner.
                source_pins.extend(
                    capture_tree(old_tree, &old_view.as_ref().expect("old view").owners)?.pins,
                );
            }
            for (id, owner) in &view.owners {
                if let (Some(root), Some(old)) = (&old_tree, retained.get(id))
                    && old.compatible(owner)
                {
                    let mut captured = Capture::default();
                    capture_owner(root, Some(&stage), id, old, &mut captured)?;
                    source_pins.extend(captured.pins);
                    continue;
                }
                create_owner(&stage, id, owner)?;
            }
            for pin in &source_pins {
                pin.revalidate_metadata()
                    .map_err(|error| failure("input_drift", &error))?;
            }
            held.revalidate()?;
            let id = random_id()?;
            drop(stage);
            if !held
                .store
                .trees
                .publish(&temporary, &id)
                .map_err(|_| failure("state_ownership", "cannot publish working tree"))?
            {
                return Err(failure(
                    "state_ownership",
                    "working tree identity collision",
                ));
            }
            Ok((id, source_pins))
        })();
        if result.is_err() {
            let _ = profile::discard(&held.store.trees, &temporary, stage_identity);
        }
        let (id, pins) = result?;
        view.tree = id;
        let capture = capture_tree(&held.store.tree(&view)?, &view.owners)?;
        let held = transaction.state_guard.as_mut().expect("state guard");
        held.pins.extend(pins);
        held.pins.extend(capture.pins);
    }
    view.validate()?;
    set_view(transaction, view);
    Ok(())
}

pub(crate) fn acquire_runtime(
    home: &Path,
    snapshot: Option<&Snapshot>,
    contracts: &BTreeMap<String, Owner>,
    selected: &[String],
) -> Result<Option<Guard>> {
    let Some(snapshot) = snapshot else {
        if selected.iter().any(|id| contracts.contains_key(id)) {
            return Err(failure(
                "state_ownership",
                "file state requires an independent managed CM home",
            ));
        }
        return Ok(None);
    };
    if !selected.iter().any(|id| contracts.contains_key(id)) {
        snapshot.revalidate()?;
        return Ok(None);
    }
    let mut held = guard(home, false)?;
    let current = profile::snapshot_for(home, false)?
        .ok_or_else(|| failure("state_ownership", "managed profile disappeared"))?;
    let selected_state = selected
        .iter()
        .filter(|id| contracts.contains_key(*id))
        .collect::<Vec<_>>();
    if let Some(view) = &snapshot.generation.state {
        let tree = held.store.tree(view)?;
        let current_view = current.generation.state.as_ref().ok_or_else(|| {
            failure(
                "state_compatibility",
                "current generation has no file state",
            )
        })?;
        if view.home_id != current_view.home_id || view.tree != current_view.tree {
            return Err(failure(
                "state_compatibility",
                "delayed generation refers to an obsolete state tree",
            ));
        }
        for id in selected_state {
            let expected = &contracts[id];
            let owner = view
                .owners
                .get(id)
                .ok_or_else(|| failure("state_compatibility", "state owner is not allocated"))?;
            if owner != expected || current_view.owners.get(id) != Some(owner) {
                return Err(failure(
                    "state_compatibility",
                    "state declaration/binding differs",
                ));
            }
            let owned = owner_directory(&tree, id, owner)?;
            held.lock_owner(id)?;
            // Mutable payloads are deliberately not pinned across a business session.
            held.pins.push(Pin::from_metadata(
                owned.path,
                file_metadata(&owned.file)?,
                true,
            ));
        }
        held.store.revalidate()?;
    } else if !selected_state.is_empty() {
        return Err(failure(
            "state_compatibility",
            "legacy generation cannot satisfy file state",
        ));
    }
    snapshot.revalidate()?;
    held.store.revalidate()?;
    Ok(Some(held))
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Checkpoint {
    schema_version: u32,
    domain: String,
    home_id: String,
    host: ManagedHost,
    generation: String,
    config_sha256: Option<String>,
    owners: BTreeMap<String, Owner>,
    entries: BTreeMap<String, Record>,
}

pub enum Command<'a> {
    Path(&'a str),
    Checkpoint,
    Rollback {
        generation: &'a str,
        restore: Option<&'a str>,
    },
    Clean {
        id: &'a str,
        confirm: &'a str,
    },
}

fn read_generation(transaction: &Transaction, id: &str) -> Result<(Generation, Pin)> {
    if !loader::digest(id) {
        return Err(failure("state_checkpoint", "invalid generation identity"));
    }
    let (bytes, pin) = read_marker(
        &open_child(&transaction.generations, id)?,
        "manifest.json",
        4 * 1024 * 1024,
    )
    .map_err(|_| failure("state_checkpoint", "generation is absent or unsafe"))?;
    let generation: Generation = serde_json::from_slice(&bytes)
        .map_err(|_| failure("state_checkpoint", "invalid generation"))?;
    generation
        .validate()
        .map_err(|_| failure("state_checkpoint", "invalid generation format"))?;
    if loader::hash(&bytes) != id
        || profile::canonical(&generation) != bytes
        || generation.lock_sha256.is_empty()
    {
        return Err(failure("state_checkpoint", "generation identity differs"));
    }
    Ok((generation, pin))
}

fn checkpoint(mut transaction: Transaction, options: &Options) -> Result<Value> {
    exclusive(&mut transaction)?;
    let current = profile::snapshot_for(&transaction.root.path, false)?
        .ok_or_else(|| failure("state_checkpoint", "no committed managed profile"))?;
    let prepared = crate::runtime_plan::build(
        &transaction.root.path,
        options,
        crate::runtime_plan::Source::Managed(&Snapshot::candidate(
            &transaction.root.path,
            transaction.host.clone(),
            transaction.next.clone(),
        )?),
    )?;
    prepared.revalidate()?;
    let held = transaction.state_guard.as_ref().expect("checkpoint guard");
    let id = save_checkpoint(held, &current, || prepared.revalidate())?;
    gc::collect(
        &transaction,
        current.generation.state.as_ref().expect("verified state"),
        Some(&id),
    )?;
    transaction.revalidate()?;
    let view = current.generation.state.as_ref().expect("verified state");
    Ok(
        json!({"schema_version":1, "checkpoint":id, "generation":current.generation_id,
        "complete":true, "owners":view.owners.keys().collect::<Vec<_>>(),
        "active_changed":false,"already_native_executed":false}),
    )
}

fn save_checkpoint(
    held: &Guard,
    current: &Snapshot,
    check: impl Fn() -> Result<()>,
) -> Result<String> {
    let view = current
        .generation
        .state
        .as_ref()
        .ok_or_else(|| failure("state_checkpoint", "no managed file state to checkpoint"))?;
    let source = held.store.tree(view)?;
    let expected = capture_tree(&source, &view.owners)?;
    let checkpoint = Checkpoint {
        schema_version: 1,
        domain: "cm.state-checkpoint.v1".into(),
        home_id: held.store.home_id.clone(),
        host: current.host.clone(),
        generation: current.generation_id.clone(),
        config_sha256: current.generation.config_sha256.clone(),
        owners: view.owners.clone(),
        entries: expected.entries,
    };
    let bytes = profile::canonical(&checkpoint);
    if bytes.len() as u64 > MAX_CHECKPOINT {
        return Err(failure(
            "state_budget",
            "checkpoint manifest exceeds 16 MiB",
        ));
    }
    let id = loader::hash(&bytes);
    let matches = checkpoint::peers(&held.store, &checkpoint.entries, Some(&id))?;
    if present(&held.store.checkpoints.path.join(&id))? {
        let existing = open_child(&held.store.checkpoints, &id)?;
        let (old, _) = read_marker(&existing, "checkpoint.json", MAX_CHECKPOINT)?;
        if names(&existing)? != BTreeSet::from(["checkpoint.json".into(), "data".into()])
            || old != bytes
            || checkpoint::capture(&open_child(&existing, "data")?, &view.owners, matches)?.entries
                != checkpoint.entries
        {
            return Err(failure(
                "state_checkpoint",
                "existing checkpoint content differs",
            ));
        }
        for pin in expected.pins {
            pin.revalidate_metadata()
                .map_err(|e| failure("input_drift", &e))?
        }
        current.revalidate()?;
        check()?;
        held.revalidate()?;
        return Ok(id);
    }
    let temporary = profile::temporary("checkpoint");
    let stage = held
        .store
        .checkpoints
        .staging(&temporary)
        .map_err(|_| failure("state_checkpoint", "cannot prepare checkpoint"))?;
    let stage_identity = loader::identity(&stage.file).map_err(|e| profile::failure(&e))?;
    let result = (|| {
        let data = stage
            .child("data")
            .map_err(|_| failure("state_checkpoint", "cannot prepare checkpoint data"))?;
        let mut copied = Capture::default();
        copied.files.matches = matches.clone();
        for (id, owner) in &view.owners {
            capture_owner(&source, Some(&data), id, owner, &mut copied)?;
        }
        if copied.entries != checkpoint.entries
            || checkpoint::capture(&data, &view.owners, matches)?.entries != checkpoint.entries
        {
            return Err(failure(
                "state_checkpoint",
                "checkpoint copy differs from source",
            ));
        }
        stage
            .create_file("checkpoint.json", &bytes)
            .map_err(|_| failure("state_checkpoint", "cannot write checkpoint manifest"))?;
        stage.sync().map_err(|e| {
            failure(
                "state_ownership",
                &format!("cannot sync checkpoint directory: {e}"),
            )
        })?;
        for pin in expected.pins.iter().chain(copied.pins.iter()) {
            pin.revalidate_metadata()
                .map_err(|error| failure("input_drift", &error))?;
        }
        current.revalidate()?;
        check()?;
        held.revalidate()?;
        drop(data);
        drop(stage);
        if !held
            .store
            .checkpoints
            .publish(&temporary, &id)
            .map_err(|_| failure("state_checkpoint", "cannot publish checkpoint"))?
        {
            return Err(failure(
                "state_checkpoint",
                "concurrent checkpoint publication",
            ));
        }
        Ok(id)
    })();
    if result.is_err() {
        let _ = checkpoint::discard(&held.store.checkpoints, &temporary, stage_identity);
    }
    result
}

fn restore(
    transaction: &mut Transaction,
    target: &Generation,
    generation: &str,
    id: &str,
) -> Result<()> {
    if !loader::digest(id) {
        return Err(failure("state_checkpoint", "invalid checkpoint identity"));
    }
    exclusive(transaction)?;
    let held = transaction.state_guard.as_ref().expect("restore guard");
    let checkpoint_dir = open_child(&held.store.checkpoints, id)?;
    if names(&checkpoint_dir)? != BTreeSet::from(["checkpoint.json".into(), "data".into()]) {
        return Err(failure("state_checkpoint", "unexpected checkpoint entries"));
    }
    let (bytes, checkpoint_pin) = read_marker(&checkpoint_dir, "checkpoint.json", MAX_CHECKPOINT)
        .map_err(|_| {
        failure(
            "state_checkpoint",
            "checkpoint manifest is absent or unsafe",
        )
    })?;
    let checkpoint: Checkpoint = serde_json::from_slice(&bytes)
        .map_err(|_| failure("state_checkpoint", "invalid checkpoint manifest"))?;
    let target_view = target.state.as_ref().ok_or_else(|| {
        failure(
            "state_checkpoint",
            "target generation has no file state contract",
        )
    })?;
    if checkpoint.schema_version != 1
        || checkpoint.domain != "cm.state-checkpoint.v1"
        || loader::hash(&bytes) != id
        || profile::canonical(&checkpoint) != bytes
        || checkpoint.home_id != held.store.home_id
        || checkpoint.home_id != target_view.home_id
        || checkpoint.host != transaction.host
        || checkpoint.generation != generation
        || checkpoint.config_sha256 != target.config_sha256
        || checkpoint.owners != target_view.owners
        || checkpoint.entries.len() > MAX_TOTAL_ENTRIES
    {
        return Err(failure(
            "state_checkpoint",
            "checkpoint home/Host/generation/config/owners binding differs",
        ));
    }
    let data = open_child(&checkpoint_dir, "data")?;
    let matches = checkpoint::peers(&held.store, &checkpoint.entries, Some(id))?;
    let captured = checkpoint::capture(&data, &checkpoint.owners, matches.clone())?;
    if captured.entries != checkpoint.entries {
        return Err(failure(
            "state_checkpoint",
            "checkpoint data differs from its manifest",
        ));
    }
    let old_view = transaction.next.state.clone();
    let old_tree = old_view
        .as_ref()
        .map(|view| held.store.tree(view))
        .transpose()?;
    let mut view = match &old_view {
        Some(view) => view.clone(),
        None => new_view(&held.store)?,
    };
    for id in checkpoint.owners.keys() {
        if let Some(operation) = view.cleanups.get(id) {
            let tree = open_child(&held.store.trees, &operation.tree)?;
            if present(&tree.path.join(id))? {
                return Err(failure(
                    "state_ownership",
                    "finish the previous cleanup before restoring this owner",
                ));
            }
        }
    }
    view.owners.extend(checkpoint.owners.clone());
    let temporary = profile::temporary("restore");
    let stage = held
        .store
        .trees
        .staging(&temporary)
        .map_err(|_| failure("state_checkpoint", "cannot stage restored state"))?;
    let stage_identity = loader::identity(&stage.file).map_err(|e| profile::failure(&e))?;
    let result = (|| {
        let mut pins = captured.pins;
        if let (Some(root), Some(old)) = (&old_tree, &old_view) {
            pins.extend(capture_tree(root, &old.owners)?.pins);
        }
        for (id, owner) in &view.owners {
            let source = if checkpoint.owners.contains_key(id) {
                &data
            } else {
                old_tree
                    .as_ref()
                    .ok_or_else(|| failure("state_checkpoint", "missing retained owner tree"))?
            };
            let mut copied = Capture::default();
            if checkpoint.owners.contains_key(id) {
                copied.files = checkpoint::Files {
                    reading: true,
                    matches: matches.clone(),
                };
            }
            capture_owner(source, Some(&stage), id, owner, &mut copied)?;
            pins.extend(copied.pins);
        }
        let destination = capture_tree(&stage, &view.owners)?;
        // Restored owners must match the authenticated checkpoint byte for byte.
        for (path, record) in &checkpoint.entries {
            if destination.entries.get(path) != Some(record) {
                return Err(failure(
                    "state_checkpoint",
                    "restored state differs from checkpoint",
                ));
            }
        }
        for pin in &pins {
            pin.revalidate_metadata()
                .map_err(|error| failure("input_drift", &error))?;
        }
        held.revalidate()?;
        checkpoint_pin
            .revalidate_metadata()
            .map_err(|_| failure("input_drift", "checkpoint manifest replaced"))?;
        fault(1)?;
        let tree = random_id()?;
        drop(stage);
        if !held
            .store
            .trees
            .publish(&temporary, &tree)
            .map_err(|_| failure("state_checkpoint", "cannot publish restored state"))?
        {
            return Err(failure(
                "state_checkpoint",
                "restored tree identity collision",
            ));
        }
        Ok((tree, pins))
    })();
    if result.is_err() {
        let _ = profile::discard(&held.store.trees, &temporary, stage_identity);
    }
    let (tree, pins) = result?;
    view.tree = tree;
    let published = capture_tree(&held.store.tree(&view)?, &view.owners)?;
    let held = transaction.state_guard.as_mut().expect("restore guard");
    held.pins.extend(pins);
    held.pins.extend(published.pins);
    held.pins.push(checkpoint_pin);
    set_view(transaction, view);
    Ok(())
}

pub(crate) fn rollback(
    mut transaction: Transaction,
    generation: &str,
    checkpoint: Option<&str>,
    options: &Options,
) -> Result<Value> {
    let (target, pin) = read_generation(&transaction, generation)?;
    exclusive(&mut transaction)?;
    let retained = transaction
        .next
        .state
        .as_ref()
        .and_then(|v| v.history.iter().find(|p| p.generation == generation))
        .map(|p| p.checkpoint.clone());
    let checkpoint = checkpoint.or(retained.as_deref());
    if let Some(checkpoint) = checkpoint {
        gc::save_previous(&mut transaction)?;
        restore(&mut transaction, &target, generation, checkpoint)?;
    } else if target.state.as_ref().is_some_and(|v| !v.owners.is_empty()) {
        return Err(failure(
            "state_checkpoint",
            "no retained checkpoint for that generation",
        ));
    }
    transaction.next.installation_order = target.installation_order;
    transaction.next.installed = target.installed;
    transaction.next.enabled = target.enabled;
    transaction.next.provenance = target.provenance;
    transaction.next.consumed.extend(target.consumed);
    transaction
        .state_guard
        .as_mut()
        .expect("rollback guard")
        .pins
        .push(pin);
    let mut receipt = transaction.commit(options)?;
    receipt["rollback_target"] = json!(generation);
    receipt["restored_checkpoint"] = json!(checkpoint);
    Ok(receipt)
}

fn remove_tree(parent: &Directory, name: &str) -> Result<()> {
    let directory = open_child(parent, name)?;
    for entry in names(&directory)? {
        if open_child(&directory, &entry).is_ok() {
            remove_tree(&directory, &entry)?;
        } else {
            regular(&directory, &entry)?;
            unlink(&directory, &entry, false)?;
        }
    }
    directory
        .check()
        .map_err(|_| failure("input_drift", "cleanup directory replaced"))?;
    let expected = loader::identity(&directory.file).map_err(|e| profile::failure(&e))?;
    drop(directory);
    parent
        .remove_entry(OsStr::new(name), expected, true, false)
        .map_err(|e| profile::failure(&e))
}

fn cleanup(tree: &Directory, id: &str, owner: &Owner) -> Result<()> {
    if !present(&tree.path.join(id))? {
        return Ok(());
    }
    let root = open_child(tree, id)?;
    if !names(&root)?.is_subset(&BTreeSet::from([owner.schema.clone()])) {
        return Err(failure(
            "state_ownership",
            "cleanup contains a different schema",
        ));
    }
    if present(&root.path.join(&owner.schema))? {
        let schema = open_child(&root, &owner.schema)?;
        if !names(&schema)?.is_subset(&BTreeSet::from([owner.version.to_string()])) {
            return Err(failure(
                "state_ownership",
                "cleanup contains a different version",
            ));
        }
        if present(&schema.path.join(owner.version.to_string()))? {
            open_child(&schema, &owner.version.to_string())?;
        }
    }
    // A previous unlink may have removed either header; validate the remaining owned subtree.
    let mut captured = Capture::default();
    walk(&root, None, id, &mut Budget::default(), &mut captured)?;
    for pin in &captured.pins {
        pin.revalidate_metadata()
            .map_err(|error| failure("input_drift", &error))?;
    }
    fault(2)?;
    drop(root);
    remove_tree(tree, id)
}

fn clean(
    mut transaction: Transaction,
    id: &str,
    confirm: &str,
    options: &Options,
) -> Result<Value> {
    if !component(id) || confirm != id {
        return Err(failure(
            "state_ownership",
            "cleanup requires a valid owner ID and matching --confirm",
        ));
    }
    if transaction.next.enabled.contains(id) {
        return Err(failure(
            "state_busy",
            "disable or remove the owner before explicit cleanup",
        ));
    }
    exclusive(&mut transaction)?;
    let mut view = transaction
        .next
        .state
        .clone()
        .ok_or_else(|| failure("state_ownership", "no allocated file state"))?;
    let held = transaction.state_guard.as_ref().expect("cleanup guard");
    let source = held.store.tree(&view)?;
    let Some(owner) = view.owners.get(id).cloned() else {
        let operation = view.cleanups.get(id).ok_or_else(|| {
            failure(
                "state_ownership",
                "owner has no current state or cleanup operation",
            )
        })?;
        let tree = open_child(&held.store.trees, &operation.tree)?;
        transaction.revalidate()?;
        let owner = Owner {
            schema: operation.schema.clone(),
            version: operation.version,
            object_sha256: "0".repeat(64),
        };
        let result = cleanup(&tree, id, &owner);
        return Ok(
            json!({"schema_version":1,"committed":true, "cleanup_operation":operation.operation,
            "cleanup_pending":result.is_err(), "current_working_state_removed":result.is_ok(),
            "checkpoints_preserved":true, "history_limit":gc::KEEP,
            "retry":true, "restart_required":true, "already_native_executed":false}),
        );
    };
    let captured = capture_tree(&source, &view.owners)?;
    let operation = Cleanup {
        tree: view.tree.clone(),
        owner: id.into(),
        schema: owner.schema.clone(),
        version: owner.version,
        operation: loader::hash(&profile::canonical(&(
            held.store.home_id.clone(),
            view.tree.clone(),
            id,
            &owner,
        ))),
    };
    let temporary = profile::temporary("clean");
    let stage = held
        .store
        .trees
        .staging(&temporary)
        .map_err(|_| failure("state_ownership", "cannot prepare cleaned state view"))?;
    let stage_identity = loader::identity(&stage.file).map_err(|e| profile::failure(&e))?;
    view.owners.remove(id);
    view.cleanups.insert(id.into(), operation.clone());
    let result = (|| {
        let mut pins = captured.pins;
        for (other_id, other_owner) in &view.owners {
            let mut copied = Capture::default();
            capture_owner(&source, Some(&stage), other_id, other_owner, &mut copied)?;
            pins.extend(copied.pins);
        }
        for pin in &pins {
            pin.revalidate_metadata()
                .map_err(|error| failure("input_drift", &error))?;
        }
        held.revalidate()?;
        let tree = random_id()?;
        drop(stage);
        if !held
            .store
            .trees
            .publish(&temporary, &tree)
            .map_err(|_| failure("state_ownership", "cannot publish cleaned state view"))?
        {
            return Err(failure(
                "state_ownership",
                "cleaned tree identity collision",
            ));
        }
        Ok((tree, pins))
    })();
    if result.is_err() {
        let _ = profile::discard(&held.store.trees, &temporary, stage_identity);
    }
    let (tree, pins) = result?;
    view.tree = tree;
    let destination = capture_tree(&held.store.tree(&view)?, &view.owners)?;
    // dup keeps the same flock alive across the profile commit and physical deletion.
    let _lease = held.store.lease.try_clone().map_err(io)?;
    let held = transaction.state_guard.as_mut().expect("cleanup guard");
    held.pins.extend(pins);
    held.pins.extend(destination.pins);
    set_view(&mut transaction, view);
    let mut receipt = transaction.commit(options)?;
    let result = cleanup(&source, id, &owner);
    receipt["data_preserved"] = json!(false);
    receipt["cleanup_operation"] = json!(operation.operation);
    receipt["cleanup_pending"] = json!(result.is_err());
    receipt["current_working_state_removed"] = json!(result.is_ok());
    receipt["checkpoints_preserved"] = json!(true);
    receipt["history_limit"] = json!(gc::KEEP);
    Ok(receipt)
}

/// 通过现有私有目录句柄发布一个普通状态文件。调用方持有该 owner 的写租约。
pub(crate) fn write_atomic(directory: &Path, name: &str, bytes: &[u8]) -> Result<()> {
    if !component(name) || name.contains(['/', '\\']) || bytes.len() as u64 > MAX_BYTES {
        return Err(failure("state_ownership", "invalid state file"));
    }
    let dir = Directory::open(directory).map_err(|e| failure("state_ownership", &e))?;
    let old = if present(&directory.join(name))? {
        Some(crate::fs::identity(&regular(&dir, name)?).map_err(|e| profile::failure(&e))?)
    } else {
        None
    };
    let staging = profile::temporary("state-write");
    let mut staged = crate::fs::StagedFile::write(&dir.file, &staging, bytes)
        .map_err(|e| profile::failure(&e))?;
    dir.check().map_err(|e| profile::failure(&e))?;
    if !staged
        .publish(name, old)
        .map_err(|e| profile::failure(&e))?
    {
        return Err(failure(
            "input_drift",
            "state file appeared during publication",
        ));
    }
    dir.sync().map_err(|e| failure("committed_durability", &e))
}

/// 在没有活动实例时原子写入已分配的状态文件，沿用管理操作的独占租约。
pub fn write(home: &Path, id: &str, name: &str, bytes: &[u8]) -> Result<()> {
    let held = guard(home, true)?;
    let current = profile::snapshot_for(home, false)?
        .ok_or_else(|| failure("state_ownership", "missing managed generation"))?;
    let view = current
        .generation
        .state
        .as_ref()
        .ok_or_else(|| failure("state_ownership", "missing state view"))?;
    let path = held
        .state_dir(view, id)?
        .ok_or_else(|| failure("state_ownership", "unallocated owner"))?;
    current.revalidate()?;
    held.revalidate()?;
    write_atomic(&path, name, bytes)
}

pub fn run(home: &Path, command: Command<'_>, options: &Options) -> Result<Value> {
    if let Command::Path(id) = command {
        if !component(id) {
            return Err(failure("state_ownership", "invalid state owner ID"));
        }
        let current = profile::snapshot_for(home, false)?
            .ok_or_else(|| failure("state_ownership", "no managed profile"))?;
        let view = current
            .generation
            .state
            .as_ref()
            .ok_or_else(|| failure("state_ownership", "no managed file state"))?;
        let owner = view
            .owners
            .get(id)
            .ok_or_else(|| failure("state_ownership", "owner has no current working state"))?;
        // Read-only query: never creates a namespace, state tree, or lease.
        let home_directory =
            Directory::open(home).map_err(|_| failure("state_ownership", "unsafe CM home"))?;
        let namespace = Directory::open(&state_path(home, "state/cm-files-v1"))
            .map_err(|_| failure("state_ownership", "unsafe state namespace"))?;
        let (bytes, pin) = read_marker(&namespace, "identity.json", 4096)
            .map_err(|_| failure("state_ownership", "invalid state home identity"))?;
        let identity: Identity = serde_json::from_slice(&bytes)
            .map_err(|_| failure("state_ownership", "invalid state home identity"))?;
        identity.validate(
            &bytes,
            &home_directory,
            &namespace,
            &crate::fs::open_lock(&namespace.file, OsStr::new(".lease"), false)
                .map_err(|_| failure("state_ownership", "unsafe state lease"))?,
        )?;
        if identity.home_id != view.home_id {
            return Err(failure(
                "state_ownership",
                "state view belongs to another home",
            ));
        }
        let root = namespace.path.join("trees").join(&view.tree);
        let directory = Directory::open(&root)
            .map_err(|_| failure("state_ownership", "unsafe working tree"))?;
        owner_directory(&directory, id, owner)?;
        pin.revalidate_metadata()
            .map_err(|_| failure("input_drift", "state home identity changed"))?;
        current.revalidate()?;
        return Ok(
            json!({"owner":id,"schema":owner.schema,"version":owner.version,
            "root":root,"path":state_path(&root, &owner.relative(id)), "generation":current.generation_id,
            "enabled":current.generation.enabled.contains(id),"already_native_executed":false}),
        );
    }
    let transaction = Transaction::begin(home, crate::package::managed_identity()?)?;
    match command {
        Command::Checkpoint => checkpoint(transaction, options),
        Command::Rollback {
            generation,
            restore,
        } => rollback(transaction, generation, restore, options),
        Command::Clean { id, confirm } => clean(transaction, id, confirm, options),
        Command::Path(_) => unreachable!(),
    }
}

#[cfg(test)]
thread_local! { static FAULT: std::cell::Cell<u8> = const { std::cell::Cell::new(0) }; }

fn fault(point: u8) -> Result<()> {
    #[cfg(test)]
    if FAULT.get() == point {
        return Err(if point == 3 {
            io(std::io::ErrorKind::StorageFull.into())
        } else {
            failure("state_checkpoint", "injected state operation failure")
        });
    }
    let _ = point;
    Ok(())
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
