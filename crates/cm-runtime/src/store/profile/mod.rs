// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! Immutable package generations; only cm-profile.json changes at activation.
use std::collections::{BTreeMap, BTreeSet};
#[cfg(not(windows))]
use std::ffi::CString;
#[cfg(windows)]
use std::ffi::OsStr;
#[cfg(not(windows))]
use std::os::fd::AsRawFd;
#[cfg(not(windows))]
use std::os::unix::ffi::OsStrExt;
#[cfg(not(windows))]
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

use crate::LoadError;
use crate::loader::Handle as File;
use crate::loader::{self, InputPin};
use crate::package::ManagedHost;

mod directory;
pub(crate) use directory::{Directory, discard};

const LIMIT: u64 = 4 * 1024 * 1024;
const OWNER: &[u8] = b"{\"schema_version\":1,\"domain\":\"cm.home.v1\"}\n";
static TEMP: AtomicU64 = AtomicU64::new(0);

#[cfg(test)]
thread_local! { static FAULT: std::cell::Cell<u8> = const { std::cell::Cell::new(0) }; }

fn fault(point: u8) -> Result<(), LoadError> {
    #[cfg(test)]
    if FAULT.get() == point {
        return Err(failure(if point == 4 {
            "committed: injected post-rename sync failure"
        } else {
            "injected pre-commit failure"
        }));
    }
    let _ = point;
    Ok(())
}

pub(crate) fn failure(message: &str) -> LoadError {
    LoadError::input(
        if message.starts_with("committed:") {
            "committed_durability"
        } else {
            "managed_profile"
        },
        "",
        message,
    )
}

pub(crate) fn canonical<T: Serialize>(value: &T) -> Vec<u8> {
    crate::config::json_bytes(&serde_json::to_value(value).expect("profile DTO serializes"))
}

pub(crate) fn object_path(home: &Path, sha256: &str) -> PathBuf {
    home.join("store").join("objects").join(sha256)
}

pub(crate) fn validate_environment(home: &Path) -> Result<(), LoadError> {
    for name in ["LD_PRELOAD", "LD_AUDIT", "LD_LIBRARY_PATH"] {
        if std::env::var_os(name).is_some() {
            return Err(failure(
                "managed execution rejects loader and remote executor environment overrides",
            ));
        }
    }
    if std::env::vars_os()
        .any(|(name, _)| name.as_encoded_bytes().starts_with(b"CODEX_EXEC_SERVER_"))
        || present(&home.join("environments.toml"))?
    {
        return Err(failure(
            "managed execution does not support executor environment overrides or environments.toml",
        ));
    }
    Ok(())
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Generation {
    pub schema_version: u32,
    pub domain: String,
    pub installed: BTreeMap<String, String>,
    pub enabled: BTreeSet<String>,
    pub consumed: BTreeSet<String>,
    pub config_sha256: Option<String>,
    pub lock_sha256: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<crate::state::View>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub provenance: BTreeMap<String, crate::provenance::Proof>,
}

impl Default for Generation {
    fn default() -> Self {
        Self {
            schema_version: 1,
            domain: "cm.generation.v1".into(),
            installed: BTreeMap::new(),
            enabled: BTreeSet::new(),
            consumed: BTreeSet::new(),
            config_sha256: None,
            lock_sha256: String::new(),
            state: None,
            provenance: BTreeMap::new(),
        }
    }
}

impl Generation {
    pub(crate) fn validate(&self) -> Result<(), String> {
        let format = match (self.schema_version, self.domain.as_str(), &self.state) {
            (1, "cm.generation.v1", None) => true,
            (2, "cm.generation.v2", Some(state)) => state.validate().is_ok(),
            _ => false,
        };
        if !format
            || self.provenance.len() > 32
            || self
                .provenance
                .iter()
                .any(|(id, proof)| self.installed.get(id) != Some(&proof.object_sha256))
            || self.installed.len() > 32
            || self.consumed.len() > 4096
            || self
                .installed
                .iter()
                .any(|(id, sha)| !loader::identifier(id) || !loader::digest(sha))
            || self
                .enabled
                .iter()
                .any(|id| !self.installed.contains_key(id))
            || self.consumed.iter().any(|sha| !loader::digest(sha))
            || self
                .config_sha256
                .as_deref()
                .is_some_and(|s| !loader::digest(s))
            || (!self.lock_sha256.is_empty() && !loader::digest(&self.lock_sha256))
        {
            return Err("invalid managed generation".into());
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Active {
    pub schema_version: u32,
    pub domain: String,
    pub host: ManagedHost,
    pub generation: String,
}

#[derive(Clone)]
pub(crate) struct Snapshot {
    pub generation: Generation,
    pub host: ManagedHost,
    pub generation_id: String,
    home: PathBuf,
    root_identity: loader::Identity,
    pins: Vec<InputPin>,
}

impl Snapshot {
    pub(crate) fn packages(&self) -> Vec<(String, PathBuf, String)> {
        self.generation
            .installed
            .iter()
            .map(|(id, sha)| (id.clone(), object_path(&self.home, sha), sha.clone()))
            .collect()
    }

    pub(crate) fn revalidate(&self) -> Result<(), LoadError> {
        let directory = Directory::open(&self.home).map_err(|e| failure(&e))?;
        if identity(&directory.file)? != self.root_identity {
            return Err(failure("managed home identity changed"));
        }
        for pin in &self.pins {
            pin.revalidate().map_err(|e| failure(&e))?;
        }
        Ok(())
    }

    pub(crate) fn candidate(
        home: &Path,
        host: ManagedHost,
        generation: Generation,
    ) -> Result<Self, LoadError> {
        generation.validate().map_err(|e| failure(&e))?;
        let mut pins = crate::provenance::verify_generation(home, &generation)?;
        let directory = Directory::open(home).map_err(|e| failure(&e))?;
        let (marker, pin) =
            loader::read_input(&home.join(".cm-owner"), 128).map_err(|e| failure(&e))?;
        if marker != OWNER {
            return Err(failure("invalid CM ownership marker"));
        }
        pins.push(pin);
        Ok(Self {
            generation_id: loader::hash(&canonical(&generation)),
            generation,
            host,
            home: home.into(),
            root_identity: identity(&directory.file)?,
            pins,
        })
    }
}

fn identity(file: &File) -> Result<loader::Identity, LoadError> {
    loader::identity(file).map_err(|error| failure(&error))
}

fn present(path: &Path) -> Result<bool, LoadError> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(failure(&e.to_string())),
    }
}

pub(crate) fn managed(home: &Path) -> Result<bool, LoadError> {
    if !present(&home.join(".cm-owner"))? {
        if present(&home.join("cm-profile.json"))? {
            return Err(failure(
                "unmarked managed descriptor; refusing profile takeover",
            ));
        }
        return Ok(false);
    }
    Directory::open(home).map_err(|e| failure(&e))?;
    let (bytes, _) = loader::read_input(&home.join(".cm-owner"), 128).map_err(|e| failure(&e))?;
    if bytes != OWNER {
        return Err(failure("invalid CM ownership marker"));
    }
    Ok(true)
}

pub(crate) fn snapshot(home: &Path) -> Result<Option<Snapshot>, LoadError> {
    snapshot_for(home, true)
}

pub(crate) fn snapshot_for(home: &Path, honor_launch: bool) -> Result<Option<Snapshot>, LoadError> {
    if !managed(home)? {
        return Ok(None);
    }
    let (active, active_pin) = read_active(home)?;
    if active.host != crate::package::managed_identity()? {
        return Err(failure("active descriptor/Host identity mismatch"));
    }
    snapshot_record(home, honor_launch, active, active_pin).map(Some)
}

fn read_active(home: &Path) -> Result<(Active, InputPin), LoadError> {
    let (bytes, active_pin) =
        loader::read_input(&home.join("cm-profile.json"), LIMIT).map_err(|e| failure(&e))?;
    let active: Active =
        serde_json::from_slice(&bytes).map_err(|_| failure("invalid active descriptor"))?;
    if active.schema_version != 1
        || active.domain != "cm.profile.v1"
        || !loader::digest(&active.generation)
        || canonical(&active) != bytes
    {
        return Err(failure("active descriptor/Host identity mismatch"));
    }
    Ok((active, active_pin))
}

fn snapshot_record(
    home: &Path,
    honor_launch: bool,
    active: Active,
    active_pin: InputPin,
) -> Result<Snapshot, LoadError> {
    let generation_id = match std::env::var_os("CM_MANAGED_GENERATION").filter(|_| honor_launch) {
        Some(value) => {
            if std::env::var_os("CM_MANAGED_HOME").as_deref() != Some(home.as_os_str()) {
                return Err(failure("managed launch home mismatch"));
            }
            let value = value
                .into_string()
                .map_err(|_| failure("non-UTF8 generation identity"))?;
            if !loader::digest(&value) {
                return Err(failure("invalid launch generation"));
            }
            value
        }
        None => active.generation,
    };
    let path = home.join("store").join("generations").join(&generation_id);
    let (bytes, generation_pin) = loader::read_input(&path, LIMIT).map_err(|e| failure(&e))?;
    if loader::hash(&bytes) != generation_id {
        return Err(failure("generation digest mismatch"));
    }
    let generation: Generation =
        serde_json::from_slice(&bytes).map_err(|_| failure("invalid generation"))?;
    generation.validate().map_err(|e| failure(&e))?;
    if generation.lock_sha256.is_empty() {
        return Err(failure("generation has no validated lock identity"));
    }
    if canonical(&generation) != bytes {
        return Err(failure("noncanonical generation"));
    }
    let mut result = Snapshot::candidate(home, active.host, generation)?;
    result.generation_id = generation_id;
    result.pins.extend([active_pin, generation_pin]);
    Ok(result)
}

pub(crate) struct UpgradeSource {
    pub snapshot: Snapshot,
    pub package: crate::package::PackagePin,
    root: Directory,
    writer: File,
}

impl UpgradeSource {
    pub(crate) fn open(home: &Path) -> Result<Self, LoadError> {
        if !managed(home)? {
            return Err(failure(
                "upgrade source must be an existing managed profile",
            ));
        }
        let root = Directory::open(home).map_err(|e| failure(&e))?;
        let writer = root.writer_file(false).map_err(|e| failure(&e))?;
        acquire_writer(&writer).map_err(|e| failure(&e))?;
        let (active, pin) = read_active(home)?;
        let package = crate::package::PackagePin::capture(&active.host)?;
        let snapshot = snapshot_record(home, false, active, pin)?;
        Ok(Self {
            snapshot,
            package,
            root,
            writer,
        })
    }

    pub(crate) fn revalidate(&self) -> Result<(), LoadError> {
        self.root.check().map_err(|e| failure(&e))?;
        let current = self.root.writer_file(false).map_err(|e| failure(&e))?;
        if identity(&self.writer)? != identity(&current)? {
            return Err(failure("source write lock identity changed"));
        }
        self.snapshot.revalidate()?;
        self.package.revalidate()
    }
}

fn acquire_writer(file: &File) -> Result<(), String> {
    loader::try_lock(file, true).map_err(|_| "profile write lock is busy or unsafe".into())
}

pub(crate) fn temporary(kind: &str) -> String {
    format!(
        ".{kind}.{}.{}.tmp",
        std::process::id(),
        TEMP.fetch_add(1, Ordering::Relaxed)
    )
}

#[cfg(windows)]
fn temporary_identity(directory: &Directory, name: &str) -> Result<loader::Identity, LoadError> {
    let file = loader::open_at(&directory.file, OsStr::new(name), false)
        .map_err(|error| failure(&error))?;
    identity(&file)
}

pub(crate) struct Transaction {
    pub root: Directory,
    pub objects: Directory,
    pub generations: Directory,
    pub next: Generation,
    pub host: ManagedHost,
    lock: File,
    old: Option<InputPin>,
    pinned_inputs: Vec<InputPin>,
    pinned_directories: Vec<Directory>,
    pub(crate) state_guard: Option<crate::state::Guard>,
}

impl Transaction {
    pub(crate) fn pin_inputs(&mut self, pins: Vec<InputPin>) {
        self.pinned_inputs.extend(pins);
    }

    pub(crate) fn revalidate(&self) -> Result<(), LoadError> {
        for directory in [&self.root, &self.objects, &self.generations]
            .into_iter()
            .chain(self.pinned_directories.iter())
        {
            directory.check().map_err(|e| failure(&e))?;
        }
        let current_lock = self.root.writer_file(false).map_err(|e| failure(&e))?;
        if identity(&self.lock)? != identity(&current_lock)? {
            return Err(failure("write lock identity changed"));
        }
        for pin in &self.pinned_inputs {
            pin.revalidate().map_err(|e| failure(&e))?;
        }
        if let Some(old) = &self.old {
            old.revalidate().map_err(|e| failure(&e))?;
        } else if present(&self.root.path.join("cm-profile.json"))? {
            return Err(failure("concurrent active descriptor appeared"));
        }
        Ok(())
    }

    pub(crate) fn begin(home: &Path, host: ManagedHost) -> Result<Self, LoadError> {
        Self::begin_mode(home, host, false)
    }

    pub(crate) fn begin_candidate(home: &Path, host: ManagedHost) -> Result<Self, LoadError> {
        Self::begin_mode(home, host, true)
    }

    fn begin_mode(home: &Path, host: ManagedHost, fresh: bool) -> Result<Self, LoadError> {
        let result = (|| -> Result<Self, String> {
            if !home.is_absolute() || home.parent().is_none() {
                return Err("CM home must be an absolute independent directory".into());
            }
            let package = host
                .executable
                .parent()
                .and_then(Path::parent)
                .ok_or("missing Host root")?;
            let official = std::env::var_os("HOME")
                .or_else(|| std::env::var_os("USERPROFILE"))
                .map(PathBuf::from)
                .map(|p| p.join(".codex"));
            if home.starts_with(package)
                || package.starts_with(home)
                || official
                    .as_ref()
                    .is_some_and(|p| home.starts_with(p) || p.starts_with(home))
            {
                return Err("CM home overlaps Host package or official profile".into());
            }
            if !home.exists() {
                #[cfg(not(windows))]
                {
                    let parent =
                        loader::open_directory(home.parent().ok_or("missing home parent")?)?;
                    let name =
                        CString::new(home.file_name().ok_or("missing home name")?.as_bytes())
                            .map_err(|e| e.to_string())?;
                    if unsafe { libc::mkdirat(parent.as_raw_fd(), name.as_ptr(), 0o700) } != 0 {
                        return Err(std::io::Error::last_os_error().to_string());
                    }
                    parent.sync_all().map_err(|e| e.to_string())?;
                }
                #[cfg(windows)]
                Directory::create_home(home)?;
            }
            let raw = loader::open_directory(home)?;
            if fresh && managed(home).map_err(|e| e.to_string())? {
                return Err("upgrade destination is already managed".into());
            }
            if !managed(home).map_err(|e| e.to_string())? {
                #[cfg(not(windows))]
                let enumeration = PathBuf::from(format!("/proc/self/fd/{}", raw.as_raw_fd()));
                #[cfg(windows)]
                let enumeration = raw.path();
                if std::fs::read_dir(enumeration)
                    .map_err(|e| e.to_string())?
                    .next()
                    .is_some()
                {
                    return Err("refusing to adopt a nonempty, unmarked profile".into());
                }
                #[cfg(not(windows))]
                if raw.metadata().map_err(|e| e.to_string())?.uid() != unsafe { libc::geteuid() }
                    || unsafe { libc::fchmod(raw.as_raw_fd(), 0o700) } != 0
                {
                    return Err("cannot own private CM home".into());
                }
                #[cfg(windows)]
                raw.check_private()?;
                let root = Directory {
                    file: raw,
                    path: home.into(),
                };
                root.create_file(".cm-owner", OWNER)?;
                root.sync()?;
            }
            let root = Directory::open(home)?;
            let lock = root.writer_file(true)?;
            acquire_writer(&lock)?;
            let store = root.child("store")?;
            let objects = store.child("objects")?;
            let generations = store.child("generations")?;
            let inbox = root.child("mods")?;
            let (marker, owner_pin) = loader::read_input(&home.join(".cm-owner"), 128)?;
            if marker != OWNER {
                return Err("invalid CM ownership marker".into());
            }
            let old = if present(&home.join("cm-profile.json")).map_err(|e| e.to_string())? {
                Some(loader::read_input(&home.join("cm-profile.json"), LIMIT)?.1)
            } else {
                None
            };
            let active = if old.is_some() {
                snapshot_for(home, false).map_err(|e| e.to_string())?
            } else {
                None
            };
            if let Some(old) = &old {
                old.revalidate()?;
            }
            let mut pinned_inputs = vec![owner_pin];
            let next = if let Some(active) = active {
                pinned_inputs.extend(active.pins);
                active.generation
            } else {
                Generation::default()
            };
            Ok(Self {
                root,
                objects,
                generations,
                host,
                lock,
                old,
                next,
                pinned_inputs,
                pinned_directories: vec![store, inbox],
                state_guard: None,
            })
        })();
        result.map_err(|e| failure(&e))
    }

    pub(crate) fn commit(
        self,
        options: &crate::config::Options,
    ) -> Result<serde_json::Value, LoadError> {
        self.commit_checked(options, |_| Ok(()))
    }

    fn prepare(
        &mut self,
        options: &crate::config::Options,
    ) -> Result<crate::runtime_plan::PreparedPlan, LoadError> {
        let config = self.root.path.join("cm-runtime.toml");
        self.next.validate().map_err(|e| failure(&e))?;
        self.next.config_sha256 = if present(&config)? {
            Some(
                loader::read_input(&config, loader::MAX_MANIFEST)
                    .map_err(|e| failure(&e))?
                    .1
                    .sha256,
            )
        } else {
            None
        };
        let snapshot = Snapshot::candidate(&self.root.path, self.host.clone(), self.next.clone())?;
        let prepared = crate::runtime_plan::prepare_managed(&self.root.path, options, snapshot)?;
        prepared.revalidate()?;
        self.revalidate()?;
        Ok(prepared)
    }

    pub(crate) fn preview(
        &mut self,
        options: &crate::config::Options,
    ) -> Result<crate::runtime_plan::PreparedPlan, LoadError> {
        let prepared = self.prepare(options)?;
        crate::state::preview(&self.root.path, &self.next, prepared.state_contracts())?;
        prepared.revalidate()?;
        self.revalidate()?;
        Ok(prepared)
    }

    pub(crate) fn commit_checked(
        mut self,
        options: &crate::config::Options,
        check: impl Fn(&crate::runtime_plan::PreparedPlan) -> Result<(), LoadError>,
    ) -> Result<serde_json::Value, LoadError> {
        let prepared = self.prepare(options)?;
        crate::state::reconcile(&mut self, prepared.state_contracts())?;
        let mut next = self.next.clone();
        next.lock_sha256 = loader::hash(&crate::mod_lock::canonical(prepared.plan()));
        let bytes = canonical(&next);
        if bytes.len() as u64 > LIMIT {
            return Err(failure("generation exceeds byte limit"));
        }
        let generation = loader::hash(&bytes);
        let name = temporary("generation");
        self.generations
            .create_file(&name, &bytes)
            .map_err(|e| failure(&e))?;
        #[cfg(windows)]
        let generation_identity = temporary_identity(&self.generations, &name)?;
        let publication = self.generations.publish(&name, &generation);
        if publication.is_err() {
            #[cfg(not(windows))]
            {
                let temporary = CString::new(name.as_str()).expect("temporary name");
                unsafe {
                    libc::unlinkat(self.generations.file.as_raw_fd(), temporary.as_ptr(), 0);
                }
            }
            #[cfg(windows)]
            let _ = self
                .generations
                .remove(OsStr::new(&name), generation_identity, false);
        }
        let published = publication.map_err(|e| failure(&e))?;
        if !published {
            #[cfg(not(windows))]
            {
                let c_name = CString::new(name).expect("temporary name");
                unsafe {
                    libc::unlinkat(self.generations.file.as_raw_fd(), c_name.as_ptr(), 0);
                }
            }
            #[cfg(windows)]
            self.generations
                .remove(OsStr::new(&name), generation_identity, false)
                .map_err(|error| failure(&error))?;
            let (existing, _) = loader::read_input(&self.generations.path.join(&generation), LIMIT)
                .map_err(|e| failure(&e))?;
            if existing != bytes {
                return Err(failure("existing generation differs from its address"));
            }
        }
        fault(2)?;
        let active = Active {
            schema_version: 1,
            domain: "cm.profile.v1".into(),
            host: self.host.clone(),
            generation,
        };
        let name = temporary("profile");
        #[cfg(windows)]
        let mut profile_identity = None;
        let result = (|| -> Result<(), LoadError> {
            self.root
                .create_file(&name, &canonical(&active))
                .map_err(|e| failure(&e))?;
            #[cfg(windows)]
            {
                profile_identity = Some(temporary_identity(&self.root, &name)?);
            }
            prepared.revalidate()?;
            self.revalidate()?;
            fault(3)?;
            if let Some(guard) = &self.state_guard {
                guard.revalidate()?;
            }
            check(&prepared)?;
            #[cfg(not(windows))]
            {
                let source = CString::new(name.as_str()).expect("temporary name");
                if unsafe {
                    libc::renameat(
                        self.root.file.as_raw_fd(),
                        source.as_ptr(),
                        self.root.file.as_raw_fd(),
                        c"cm-profile.json".as_ptr(),
                    )
                } != 0
                {
                    return Err(failure("active descriptor rename failed"));
                }
            }
            #[cfg(windows)]
            self.root
                .replace_file(
                    &name,
                    "cm-profile.json",
                    self.old.as_ref().map(InputPin::identity),
                )
                .map_err(|error| failure(&error))?;
            fault(4)?;
            self.root.sync().map_err(|_| {
                failure("committed: active descriptor renamed; directory durability is uncertain")
            })?;
            Ok(())
        })();
        if result.is_err() {
            #[cfg(not(windows))]
            {
                let source = CString::new(name).expect("temporary name");
                unsafe {
                    libc::unlinkat(self.root.file.as_raw_fd(), source.as_ptr(), 0);
                }
            }
            #[cfg(windows)]
            if let Some(expected) = profile_identity {
                let _ = self.root.remove(OsStr::new(&name), expected, false);
            }
        }
        result?;
        Ok(
            serde_json::json!({"schema_version":1, "committed":true, "generation":active.generation,
            "installed":next.installed, "enabled":next.enabled, "restart_required":true,
            "data_preserved":true, "already_native_executed":false}),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(not(windows))]
    use std::os::unix::fs::DirBuilderExt;

    fn root() -> PathBuf {
        crate::host::bind_fixture();
        let path = std::env::temp_dir().join(temporary("cm-profile-test"));
        #[cfg(windows)]
        Directory::create_home(&path).unwrap();
        #[cfg(not(windows))]
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&path)
            .unwrap();
        path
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
        let home = root();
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
        for point in [2, 3, 4] {
            let home = root();
            let mut transaction = Transaction::begin(&home, host()).unwrap();
            let old = b"old descriptor bytes";
            transaction
                .root
                .create_file("cm-profile.json", old)
                .unwrap();
            transaction.old = Some(
                loader::read_input(&home.join("cm-profile.json"), LIMIT)
                    .unwrap()
                    .1,
            );
            FAULT.set(point);
            let error = transaction
                .commit(&crate::config::Options::default())
                .unwrap_err();
            FAULT.set(0);
            let bytes = std::fs::read(home.join("cm-profile.json")).unwrap();
            if point < 4 {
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
        for name in ["cm-profile.json", ".cm-owner", ".cm-write.lock"] {
            let home = root();
            let mut transaction = Transaction::begin(&home, host()).unwrap();
            let old = b"old descriptor bytes";
            transaction
                .root
                .create_file("cm-profile.json", old)
                .unwrap();
            transaction.old = Some(
                loader::read_input(&home.join("cm-profile.json"), LIMIT)
                    .unwrap()
                    .1,
            );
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
            assert_eq!(std::fs::read(home.join("cm-profile.json")).unwrap(), old);
            std::fs::remove_dir_all(home).unwrap();
        }
    }

    #[test]
    fn distribution_sidecar_and_verifier_pins_are_revalidated_before_commit() {
        for name in ["receipt.json", "proof.jsonl", "gh"] {
            for change in ["replace", "edit", "remove"] {
                let home = root();
                let source = root();
                let mut transaction = Transaction::begin(&home, host()).unwrap();
                let old = b"accepted profile";
                transaction
                    .root
                    .create_file("cm-profile.json", old)
                    .unwrap();
                transaction.old = Some(
                    loader::read_input(&home.join("cm-profile.json"), LIMIT)
                        .unwrap()
                        .1,
                );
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
                assert_eq!(std::fs::read(home.join("cm-profile.json")).unwrap(), old);
                std::fs::remove_dir_all(home).unwrap();
                std::fs::remove_dir_all(source).unwrap();
            }
        }
    }

    #[test]
    fn cas_publication_never_replaces_existing_content() {
        let home = root();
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
        let home = root();
        let source = root();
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
        assert!(!home.join("cm-profile.json").exists());
        assert_eq!(std::fs::read(&path).unwrap(), b"pinned source");
        assert!(Transaction::begin_candidate(&home, host()).is_err());
        std::fs::remove_dir_all(home).unwrap();
        std::fs::remove_dir_all(source).unwrap();
    }
}
