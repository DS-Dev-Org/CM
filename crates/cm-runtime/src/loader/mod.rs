// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::fs;
#[cfg(not(windows))]
use std::fs::File;
use std::io::{Read, Write};
#[cfg(not(windows))]
use std::io::{Seek, SeekFrom};
#[cfg(not(windows))]
use std::os::unix::fs::MetadataExt;
use std::path::Component;
use std::path::Path;
use std::path::PathBuf;

use sha2::Digest;
use sha2::Sha256;

pub(crate) mod dl;
#[cfg(windows)]
pub(crate) use crate::fs::Information;
use crate::fs::entries;
pub(crate) use crate::fs::information;
#[cfg(windows)]
pub(crate) use crate::fs::open_lock;
pub(crate) use crate::fs::{
    Handle, Identity, Pin as InputPin, hash, identity, open_at, open_directory, read_input,
    try_lock,
};
use dl::native_dependencies;
#[cfg(test)]
mod security;
use crate::manifest::Manifest;
#[cfg(any(windows, test))]
pub(crate) use dl::snapshot_path;
pub(crate) use dl::{Snapshot, sealed_named_snapshot};

pub(crate) const MAX_MANIFEST: u64 = 64 * 1024;
pub(crate) const MAX_PAYLOAD: u64 = 64 * 1024 * 1024;
pub(crate) use cm_abi::MAX_RESOURCE_BYTES as MAX_RESOURCE;
#[cfg(all(not(windows), target_arch = "x86_64"))]
pub const TARGET: &str = "x86_64-unknown-linux-gnu";
#[cfg(all(not(windows), target_arch = "aarch64"))]
pub const TARGET: &str = "aarch64-unknown-linux-gnu";
#[cfg(all(windows, target_arch = "x86_64"))]
pub const TARGET: &str = "x86_64-pc-windows-msvc";
#[cfg(all(windows, target_arch = "aarch64"))]
pub const TARGET: &str = "aarch64-pc-windows-msvc";
#[cfg(target_arch = "x86_64")]
pub(crate) const CPU: &str = "x86-64";
#[cfg(target_arch = "aarch64")]
pub(crate) const CPU: &str = "armv8-a";

#[cfg(windows)]
pub(crate) fn windows_system_version() -> Result<String, String> {
    #[repr(C)]
    struct Version {
        size: u32,
        major: u32,
        minor: u32,
        build: u32,
        platform: u32,
        _service_pack: [u16; 128],
    }
    #[link(name = "ntdll")]
    unsafe extern "system" {
        #[link_name = "RtlGetVersion"]
        fn native_version(version: *mut Version) -> i32;
    }
    let mut version = Version {
        size: std::mem::size_of::<Version>() as u32,
        major: 0,
        minor: 0,
        build: 0,
        platform: 0,
        _service_pack: [0; 128],
    };
    if unsafe { native_version(&mut version) } != 0
        || version.platform != 2
        || version.major == 0
        || version.build == 0
    {
        return Err("cannot identify native Windows version".into());
    }
    Ok(format!(
        "{}.{}.{}",
        version.major, version.minor, version.build
    ))
}

pub(crate) fn random_bytes(bytes: &mut [u8]) -> std::io::Result<()> {
    #[cfg(not(windows))]
    {
        File::open("/dev/urandom")?.read_exact(bytes)
    }
    #[cfg(windows)]
    {
        unsafe extern "system" {
            #[link_name = "BCryptGenRandom"]
            fn random(
                algorithm: *mut std::ffi::c_void,
                bytes: *mut u8,
                length: u32,
                flags: u32,
            ) -> i32;
        }
        let length = u32::try_from(bytes.len()).map_err(std::io::Error::other)?;
        if unsafe { random(std::ptr::null_mut(), bytes.as_mut_ptr(), length, 2) } < 0 {
            return Err(std::io::Error::other("system random generator failed"));
        }
        Ok(())
    }
}

pub(crate) fn current_executable() -> std::io::Result<PathBuf> {
    #[cfg(not(windows))]
    {
        fs::canonicalize("/proc/self/exe")
    }
    #[cfg(windows)]
    {
        use std::path::Prefix;
        let path = std::env::current_exe()?;
        match path.components().next() {
            Some(Component::Prefix(prefix)) => match prefix.kind() {
                Prefix::Disk(_) => Ok(path),
                Prefix::VerbatimDisk(drive) => {
                    let mut normal = PathBuf::from(format!("{}:\\", char::from(drive)));
                    for component in path.components().skip(2) {
                        normal.push(component.as_os_str());
                    }
                    Ok(normal)
                }
                _ => Err(std::io::Error::other(
                    "Host executable must be on a local drive",
                )),
            },
            _ => Err(std::io::Error::other(
                "Host executable path is not absolute",
            )),
        }
    }
}

#[cfg(windows)]
pub(crate) fn executable_hash(path: &Path) -> Result<String, String> {
    let parent = open_directory(path.parent().ok_or("missing executable parent")?)?;
    let mut file = open_at(
        &parent,
        path.file_name().ok_or("missing executable name")?,
        false,
    )?;
    let before: Information = information(&file)?;
    if !before.regular {
        return Err("Host executable must be a regular file".into());
    }
    let mut digest = Sha256::new();
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let length = file.read(&mut buffer).map_err(|e| e.to_string())?;
        if length == 0 {
            break;
        }
        digest.update(&buffer[..length]);
    }
    if before != information(&file)? {
        return Err("Host executable changed while hashing".into());
    }
    Ok(format!("{:x}", digest.finalize()))
}

#[cfg(not(windows))]
pub(crate) fn executable_hash(path: &Path) -> Result<String, String> {
    let mut file = File::open(path).map_err(|e| e.to_string())?;
    let metadata = file.metadata().map_err(|e| e.to_string())?;
    if !metadata.is_file() {
        return Err("Host executable must be a regular file".into());
    }
    let mut buffer = [0_u8; 64 * 1024];
    let mut previous = None;
    for _ in 0..2 {
        let mut digest = Sha256::new();
        loop {
            let length = file.read(&mut buffer).map_err(|e| e.to_string())?;
            if length == 0 {
                break;
            }
            digest.update(&buffer[..length]);
        }
        let current = file.metadata().map_err(|e| e.to_string())?;
        if metadata.dev() != current.dev()
            || metadata.ino() != current.ino()
            || metadata.len() != current.len()
            || metadata.mtime() != current.mtime()
            || metadata.mtime_nsec() != current.mtime_nsec()
        {
            return Err("Host executable changed while hashing".into());
        }
        let digest = format!("{:x}", digest.finalize());
        if file_stamp(&metadata) == file_stamp(&current) || previous.as_ref() == Some(&digest) {
            return Ok(digest);
        }
        // Linking a shared executable changes ctime; confirm its bytes with a second full read.
        previous = Some(digest);
        file.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
    }
    Err("Host executable changed while hashing".into())
}

#[cfg(not(windows))]
fn file_stamp(metadata: &fs::Metadata) -> (u64, u64, u64, i64, i64, i64, i64) {
    (
        metadata.dev(),
        metadata.ino(),
        metadata.len(),
        metadata.mtime(),
        metadata.mtime_nsec(),
        metadata.ctime(),
        metadata.ctime_nsec(),
    )
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Inventory {
    pub packages: BTreeMap<String, Identity>,
    root: Option<Identity>,
}

pub(crate) fn inventory(home: &Path) -> Result<Inventory, String> {
    if !home.is_absolute() {
        return Err("CM profile must be absolute".into());
    }
    let root = home.join("mods");
    match fs::symlink_metadata(&root) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Inventory {
                packages: BTreeMap::new(),
                root: None,
            });
        }
        Err(e) => return Err(e.to_string()),
        Ok(_) => {}
    }
    let directory = open_directory(&root)?;
    let mut packages = BTreeMap::new();
    for entry in entries(&directory)? {
        let name = entry?
            .into_string()
            .map_err(|_| "package path is not UTF-8")?;
        if packages.len() >= 32 {
            return Err("runtime set exceeds 32 packages".into());
        }
        let package = open_at(&directory, std::ffi::OsStr::new(&name), false)?;
        let metadata = information(&package)?;
        if !name.ends_with(".cmod") || !metadata.regular || metadata.links != 1 {
            return Err(".cmod must be a regular file with one link".into());
        }
        packages.insert(name, metadata.identity);
    }
    Ok(Inventory {
        packages,
        root: Some(identity(&directory)?),
    })
}

pub(crate) fn payload_path(package: &Path, relative: &str) -> Result<PathBuf, String> {
    let path = Path::new(relative);
    if relative.is_empty()
        || relative.len() > 512
        || relative.contains(['\\', ':', '"', '<', '>', '|', '?', '*'])
        || relative.chars().any(char::is_control)
        || path.components().count() > 16
        || path.is_absolute()
        || !path
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
    {
        return Err("input must be a bounded package-relative normal path".into());
    }
    if relative.split('/').any(|part| {
        if part.is_empty() || part.ends_with(['.', ' ']) {
            return true;
        }
        let stem = part
            .split('.')
            .next()
            .unwrap_or(part)
            .trim_end()
            .to_ascii_uppercase();
        ["CON", "AUX", "PRN", "NUL", "CONIN$", "CONOUT$"].contains(&stem.as_str())
            || stem
                .strip_prefix("COM")
                .or_else(|| stem.strip_prefix("LPT"))
                .is_some_and(|suffix| {
                    matches!(
                        suffix,
                        "0" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
                    )
                })
    }) {
        return Err("input path must use its canonical relative spelling".into());
    }
    let native: PathBuf = path.components().map(|part| part.as_os_str()).collect();
    Ok(package.join(native))
}

pub(crate) fn identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b))
}

pub(crate) fn version(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".+-".contains(&b))
}

pub(crate) fn digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub(crate) fn read_manifest(package: &Path) -> Result<(Manifest, InputPin), crate::LoadError> {
    let (bytes, pin) = read_input(&package.join("mod.toml"), MAX_MANIFEST)
        .map_err(|e| crate::LoadError::input("manifest_parse", "", &e))?;
    let manifest = crate::manifest::parse(&bytes)?;
    Ok((manifest, pin))
}

pub(crate) const MAX_PACKAGE: u64 = 128 * 1024 * 1024;
const MAX_ENTRIES: usize = 256;

pub(crate) struct Candidate {
    pub path: PathBuf,
    pub manifest: Manifest,
    pub manifest_sha256: String,
    pub content_sha256: String,
    pub pins: Vec<InputPin>,
    pub tree: Option<BTreeSet<String>>,
    pub(crate) files: BTreeMap<String, Vec<u8>>,
}

pub(crate) struct InstallationSnapshot {
    pub id: String,
    pub sha256: String,
    pub files: BTreeMap<String, Vec<u8>>,
    pub archive: Option<(u64, String)>,
    pub pins: Vec<InputPin>,
    pub tree: Option<BTreeSet<String>>,
}

/// Same parser and native preflight as startup; never calls dlopen or an entry point.
pub(crate) fn installation_snapshot(
    package: &Path,
) -> Result<InstallationSnapshot, crate::LoadError> {
    snapshot(candidate(package)?, package)
}

pub(crate) fn stored_snapshot(path: &Path) -> Result<InstallationSnapshot, crate::LoadError> {
    snapshot(stored_candidate(path)?, path)
}

fn snapshot(candidate: Candidate, path: &Path) -> Result<InstallationSnapshot, crate::LoadError> {
    let id = &candidate.manifest.id;
    candidate
        .verify()
        .map_err(|e| crate::LoadError::input("installation", id, &e))?;
    for pin in &candidate.pins {
        pin.revalidate()
            .map_err(|e| crate::LoadError::input("input_drift", id, &e))?;
    }
    if candidate
        .tree
        .as_ref()
        .is_some_and(|before| directory_entries(path).as_ref() != Ok(before))
    {
        return Err(crate::LoadError::input(
            "input_drift",
            id,
            "installation snapshot changed",
        ));
    }
    let archive = if candidate.tree.is_none() {
        candidate
            .pins
            .first()
            .map(|pin| (pin.size(), pin.sha256().to_owned()))
    } else {
        None
    };
    Ok(InstallationSnapshot {
        id: candidate.manifest.id,
        sha256: candidate.content_sha256,
        files: candidate.files,
        archive,
        pins: candidate.pins,
        tree: candidate.tree,
    })
}
pub(crate) fn index_native_dependencies(
    snapshot: &InstallationSnapshot,
) -> Result<Vec<String>, crate::LoadError> {
    let manifest = crate::manifest::parse(&snapshot.files["mod.toml"])?;
    let Some(binary) = &manifest.binary else {
        return Ok(Vec::new());
    };
    let mut needed = native_dependencies(binary, &snapshot.files[&binary.path])
        .map_err(|e| crate::LoadError::input("index_native", &manifest.id, &e))?;
    needed.sort();
    needed.dedup();
    Ok(needed)
}

impl Candidate {
    pub(crate) fn entry(&self, home: &Path) -> Result<cm_abi::ModEntry, String> {
        let binary = self
            .manifest
            .binary
            .as_ref()
            .ok_or("missing native payload")?;
        if self.manifest.format_version != crate::manifest::FORMAT {
            return Err("mod.toml: native loading requires format 4 and cm_api".into());
        }
        let bytes = &self.files[&binary.path];
        let dependencies = native_dependencies(binary, bytes)?;
        dl::load_entry(home, bytes, &dependencies)
    }

    pub(crate) fn snapshot_size(&self) -> usize {
        self.files.values().map(Vec::len).sum()
    }

    pub(crate) fn verify(&self) -> Result<(), String> {
        let manifest = &self.manifest;
        if let Some(binary) = &manifest.binary {
            let payload = self
                .files
                .get(&binary.path)
                .ok_or("package: declared payload is missing")?;
            if payload.len() as u64 != binary.size || hash(payload) != binary.sha256 {
                return Err("payload size or SHA-256 mismatch".into());
            }
            native_dependencies(binary, payload)
                .map_err(|error| format!("{}: {error}", binary.path))?;
        }
        for resource in &manifest.resources {
            let bytes = self
                .files
                .get(&resource.path)
                .ok_or("package: declared resource is missing")?;
            if resource.size > MAX_RESOURCE
                || bytes.len() as u64 != resource.size
                || hash(bytes) != resource.sha256
            {
                return Err(format!(
                    "resource size or SHA-256 mismatch: {}",
                    resource.path
                ));
            }
            if manifest.format_version == crate::manifest::FORMAT
                && native_resource(&resource.path, bytes)
            {
                return Err(format!(
                    "resources: executable attachment {}",
                    resource.path
                ));
            }
        }
        if manifest.format_version == crate::manifest::FORMAT
            && self.files.len()
                != 1 + usize::from(manifest.binary.is_some()) + manifest.resources.len()
        {
            return Err("package: undeclared attachments".into());
        }
        Ok(())
    }
}

fn native_resource(path: &str, bytes: &[u8]) -> bool {
    let suffix = Path::new(path).extension().and_then(|part| part.to_str());
    suffix.is_some_and(|suffix| {
        ["dll", "so", "dylib", "exe"]
            .iter()
            .any(|reserved| suffix.eq_ignore_ascii_case(reserved))
    }) || matches!(
        bytes.get(..4),
        Some(
            b"\x7fELF"
                | b"\xfe\xed\xfa\xce"
                | b"\xce\xfa\xed\xfe"
                | b"\xfe\xed\xfa\xcf"
                | b"\xcf\xfa\xed\xfe"
                | b"\xca\xfe\xba\xbe"
                | b"\xbe\xba\xfe\xca"
                | b"\xca\xfe\xba\xbf"
                | b"\xbf\xba\xfe\xca"
        )
    ) || bytes.starts_with(b"MZ")
}

fn walk(
    directory: &Handle,
    prefix: &str,
    depth: usize,
    entries: &mut BTreeSet<String>,
) -> Result<(), String> {
    if depth > 16 {
        return Err("package: directory depth limit".into());
    }
    for item in crate::fs::entries(directory)? {
        let item = item?;
        let dir = crate::fs::entry_is_dir(directory, &item)
            .map_err(|error| format!("package: {error}"))?;
        let name = item.into_string().map_err(|_| "package: non-UTF8 path")?;
        let path = format!("{prefix}{name}");
        payload_path(Path::new("/package"), &path)?;
        if !entries.insert(if dir {
            format!("{path}/")
        } else {
            path.clone()
        }) || entries.len() > MAX_ENTRIES
        {
            return Err("package: duplicate path or entry limit".into());
        }
        if dir {
            walk(
                &open_at(directory, std::ffi::OsStr::new(&name), true)?,
                &format!("{path}/"),
                depth + 1,
                entries,
            )?;
        }
    }
    Ok(())
}

pub(crate) fn directory_entries(package: &Path) -> Result<BTreeSet<String>, String> {
    let mut entries = BTreeSet::new();
    walk(&open_directory(package)?, "", 0, &mut entries)?;
    validate_entry_paths(&entries)?;
    Ok(entries)
}

pub(crate) fn candidate(package: &Path) -> Result<Candidate, crate::LoadError> {
    let invalid = |message: String| crate::LoadError::input("manifest_parse", "", &message);
    if package.extension().is_none_or(|s| s != "cmod") {
        return Err(invalid("package: expected a .cmod archive".into()));
    }
    let (bytes, pin) = read_input(package, MAX_PACKAGE).map_err(invalid)?;
    let files = zip_files(&bytes, MAX_PACKAGE).map_err(invalid)?;
    let raw = files
        .get("mod.toml")
        .ok_or_else(|| invalid("package: mod.toml is missing".into()))?;
    if raw.len() as u64 > MAX_MANIFEST {
        return Err(invalid("manifest: byte limit".into()));
    }
    let manifest = crate::manifest::parse(raw)?;
    let manifest_sha256 = hash(raw);
    collect_candidate(package, manifest, manifest_sha256, files, vec![pin], None)
}

// 托管存储把验证后的归档内容解包到私有内容寻址目录。
pub(crate) fn stored_candidate(package: &Path) -> Result<Candidate, crate::LoadError> {
    let invalid = |message: String| crate::LoadError::input("manifest_parse", "", &message);
    let (manifest, pin) = read_manifest(package)?;
    let manifest_sha256 = pin.sha256().to_owned();
    let tree = directory_entries(package).map_err(invalid)?;
    let mut files = BTreeMap::new();
    let mut pins = vec![pin];
    let mut total = 0_u64;
    for path in tree.iter().filter(|s| !s.ends_with('/')) {
        let (bytes, input) = read_input(
            &payload_path(package, path).map_err(invalid)?,
            attachment_limit(&manifest, path),
        )
        .map_err(invalid)?;
        total += bytes.len() as u64;
        if total > MAX_PACKAGE {
            return Err(invalid("package: total byte limit".into()));
        }
        pins.push(input);
        files.insert(path.clone(), bytes);
    }
    if files
        .get("mod.toml")
        .is_none_or(|raw| hash(raw) != manifest_sha256)
    {
        return Err(invalid("manifest: changed during package snapshot".into()));
    }
    collect_candidate(package, manifest, manifest_sha256, files, pins, Some(tree))
}

fn attachment_limit(manifest: &Manifest, path: &str) -> u64 {
    if manifest
        .binary
        .as_ref()
        .is_some_and(|binary| path == binary.path)
    {
        MAX_PAYLOAD
    } else if path == "mod.toml" {
        MAX_MANIFEST
    } else {
        MAX_RESOURCE
    }
}

/// 使用受验证的目录快照生成可发布的 .cmod 文件名和 ZIP 字节。
pub fn pack_cmod(source: &Path) -> Result<(String, Vec<u8>), crate::LoadError> {
    let candidate = stored_candidate(source)?;
    let manifest = &candidate.manifest;
    let invalid = |message: &str| crate::LoadError::input("package_write", &manifest.id, message);
    if manifest.format_version != crate::manifest::FORMAT {
        return Err(invalid("format_version: .cmod writing requires format 4"));
    }
    candidate.verify().map_err(|error| invalid(&error))?;
    let platform = match &manifest.binary {
        None => "any",
        Some(binary) => binary
            .platform()
            .ok_or_else(|| invalid("binary.target: unsupported package platform"))?,
    };
    let archive_name = format!("{}-{}-{platform}.cmod", manifest.id, manifest.version);
    let options = zip::write::SimpleFileOptions::default();
    let mut archive = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    for (path, bytes) in &candidate.files {
        archive
            .start_file(path, options)
            .map_err(|error| invalid(&error.to_string()))?;
        archive
            .write_all(bytes)
            .map_err(|error| invalid(&error.to_string()))?;
    }
    let bytes = archive
        .finish()
        .map_err(|error| invalid(&error.to_string()))?
        .into_inner();
    if bytes.len() as u64 > MAX_PACKAGE {
        return Err(invalid("package: archive byte limit"));
    }
    for pin in &candidate.pins {
        pin.revalidate().map_err(|error| invalid(&error))?;
    }
    if candidate.tree.as_ref() != directory_entries(source).ok().as_ref() {
        return Err(invalid("package: changed during archive generation"));
    }
    Ok((archive_name, bytes))
}

fn collect_candidate(
    package: &Path,
    manifest: Manifest,
    manifest_sha256: String,
    files: BTreeMap<String, Vec<u8>>,
    pins: Vec<InputPin>,
    tree: Option<BTreeSet<String>>,
) -> Result<Candidate, crate::LoadError> {
    let invalid =
        |message: String| crate::LoadError::input("manifest_parse", &manifest.id, &message);
    if files
        .iter()
        .any(|(path, bytes)| bytes.len() as u64 > attachment_limit(&manifest, path))
    {
        return Err(invalid("package: attachment byte limit".into()));
    }
    let identities: BTreeMap<_, _> = files
        .iter()
        .map(|(path, bytes)| (path, (bytes.len(), hash(bytes))))
        .collect();
    let content_sha256 =
        hash(&serde_json::to_vec(&identities).expect("content identities serialize"));
    Ok(Candidate {
        path: package.to_owned(),
        manifest,
        manifest_sha256,
        content_sha256,
        pins,
        tree,
        files,
    })
}

// zip's index replaces duplicate names; check the bounded ZIP envelope before it allocates an index.
fn zip_directory(bytes: &[u8]) -> Result<usize, String> {
    let bad = || "package: unsupported or malformed ZIP envelope".to_string();
    let u16_at = |at: usize| -> Result<usize, String> {
        Ok(u16::from_le_bytes(bytes.get(at..at + 2).ok_or_else(bad)?.try_into().unwrap()) as usize)
    };
    let u32_at = |at: usize| -> Result<usize, String> {
        Ok(u32::from_le_bytes(bytes.get(at..at + 4).ok_or_else(bad)?.try_into().unwrap()) as usize)
    };
    if bytes.len() as u64 > MAX_PACKAGE {
        return Err("package: archive byte limit".into());
    }
    let end = (bytes.len().saturating_sub(65557)..bytes.len().saturating_sub(21))
        .rev()
        .find(|&i| {
            bytes.get(i..i + 4) == Some(b"PK\x05\x06")
                && u16_at(i + 20).is_ok_and(|len| i + 22 + len == bytes.len())
        })
        .ok_or_else(bad)?;
    let count = u16_at(end + 10)?;
    let start = u32_at(end + 16)?;
    if count == 0
        || count > MAX_ENTRIES
        || u16_at(end + 4)? != 0
        || u16_at(end + 6)? != 0
        || u16_at(end + 8)? != count
        || start.checked_add(u32_at(end + 12)?) != Some(end)
        || end.saturating_sub(start) > 1024 * 1024
    {
        return Err(bad());
    }
    let mut position = start;
    let mut names = BTreeSet::new();
    let mut ranges = Vec::new();
    for _ in 0..count {
        if bytes.get(position..position + 4) != Some(b"PK\x01\x02") {
            return Err(bad());
        }
        let flags = u16_at(position + 8)?;
        let method = u16_at(position + 10)?;
        let name_len = u16_at(position + 28)?;
        let extra = u16_at(position + 30)?;
        let comment = u16_at(position + 32)?;
        let local = u32_at(position + 42)?;
        let name = bytes
            .get(position + 46..position + 46 + name_len)
            .ok_or_else(bad)?;
        let data_end = local
            .checked_add(30 + name_len + u16_at(local + 28)?)
            .and_then(|n| n.checked_add(u32_at(position + 20).ok()?))
            .ok_or_else(bad)?;
        if !names.insert(name) {
            return Err(format!(
                "package: duplicate ZIP entry {:?}",
                String::from_utf8_lossy(name)
            ));
        }
        if flags & (1 | 64 | 8192) != 0
            || ![0, 8].contains(&method)
            || u16_at(position + 34)? != 0
            || local >= start
            || bytes.get(local..local + 4) != Some(b"PK\x03\x04")
            || u16_at(local + 6)? != flags
            || u16_at(local + 8)? != method
            || u16_at(local + 26)? != name_len
            || bytes.get(local + 30..local + 30 + name_len) != Some(name)
            || data_end > start
            || ranges.iter().any(|&(a, b)| local < b && a < data_end)
            || (flags & 8 == 0
                && (u32_at(local + 14)? != u32_at(position + 16)?
                    || u32_at(local + 18)? != u32_at(position + 20)?
                    || u32_at(local + 22)? != u32_at(position + 24)?))
        {
            return Err(bad());
        }
        ranges.push((local, data_end));
        position = position
            .checked_add(46 + name_len + extra + comment)
            .ok_or_else(bad)?;
        if position > end {
            return Err(bad());
        }
    }
    if position != end || ranges.iter().map(|&(start, _)| start).min() != Some(0) {
        return Err(bad());
    }
    Ok(count)
}

pub(crate) fn zip_files(
    bytes: &[u8],
    max_unpacked: u64,
) -> Result<BTreeMap<String, Vec<u8>>, String> {
    let count = zip_directory(bytes)?;
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(bytes))
        .map_err(|_| "package: invalid ZIP directory")?;
    if zip.len() != count || zip.offset() != 0 {
        return Err("package: duplicate ZIP entry or prefixed archive".into());
    }
    let mut files = BTreeMap::new();
    let mut entries = BTreeSet::new();
    let mut total = 0_u64;
    for index in 0..zip.len() {
        let mut file = zip
            .by_index(index)
            .map_err(|_| "package: unreadable/encrypted ZIP entry")?;
        let raw = std::str::from_utf8(file.name_raw())
            .map_err(|_| "package: non-UTF8 ZIP path")?
            .to_string();
        let path = raw.strip_suffix('/').unwrap_or(&raw);
        payload_path(Path::new("/package"), path)
            .map_err(|error| format!("package: invalid ZIP entry {raw:?}: {error}"))?;
        if !entries.insert(raw.clone())
            || file.encrypted()
            || ![
                zip::CompressionMethod::Stored,
                zip::CompressionMethod::Deflated,
            ]
            .contains(&file.compression())
            || file
                .unix_mode()
                .is_some_and(|mode| ![0, 0o100000, 0o040000].contains(&(mode & 0o170000)))
            || file.unix_mode().is_some_and(|mode| {
                (mode & 0o170000 == 0o040000) != file.is_dir() && mode & 0o170000 != 0
            })
            || (file.is_dir() && file.size() != 0)
        {
            return Err(format!(
                "package: invalid ZIP entry type/path/method {raw:?}"
            ));
        }
        if file.is_dir() {
            continue;
        }
        if !file.is_file() || file.size() > MAX_PAYLOAD {
            return Err("package: ZIP entry limit".into());
        }
        total = total
            .checked_add(file.size())
            .ok_or("package: ZIP byte overflow")?;
        if total > max_unpacked {
            return Err("package: ZIP total byte limit".into());
        }
        let expected = file.size();
        let mut data = Vec::new();
        (&mut file)
            .take(expected + 1)
            .read_to_end(&mut data)
            .map_err(|_| "package: ZIP data/CRC failure")?;
        if data.len() as u64 != expected {
            return Err("package: ZIP actual size mismatch".into());
        }
        files.insert(raw, data);
    }
    validate_entry_paths(&entries)?;
    Ok(files)
}

fn validate_entry_paths(entries: &BTreeSet<String>) -> Result<(), String> {
    let mut folded = BTreeMap::new();
    for path in entries {
        let bare = path.strip_suffix('/').unwrap_or(path);
        if bare != path && entries.contains(bare) {
            return Err(format!("package: file/directory collision {bare:?}"));
        }
        let mut component = Some(bare);
        while let Some(part) = component {
            if part != bare && entries.contains(part) {
                return Err(format!("package: file/directory collision {part:?}"));
            }
            if folded
                .insert(part.to_uppercase(), part)
                .is_some_and(|old| old != part)
            {
                return Err(format!("package: case collision {part:?}"));
            }
            if folded.len() > MAX_ENTRIES {
                return Err("package: logical entry limit".into());
            }
            component = part.rsplit_once('/').map(|(parent, _)| parent);
        }
    }
    Ok(())
}

pub(crate) fn sealed_snapshot(bytes: &[u8]) -> Result<Snapshot, String> {
    sealed_named_snapshot(bytes, c"cm-mod-payload")
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        #[test]
        fn zip_round_trips_bounded_files(data in prop::collection::btree_map(
            "[a-z]{1,12}/[0-9]{1,4}\\.txt", prop::collection::vec(any::<u8>(), 0..256), 1..8,
        )) {
            let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
            for (path, bytes) in &data {
                writer.start_file(path, zip::write::SimpleFileOptions::default()
                    .compression_method(zip::CompressionMethod::Deflated)).unwrap();
                writer.write_all(bytes).unwrap();
            }
            let bytes = writer.finish().unwrap().into_inner();
            let decoded = zip_files(&bytes, MAX_PACKAGE).unwrap();
            prop_assert_eq!(decoded, data);
        }
    }

    #[test]
    fn paths_and_known_metadata_reject_before_native() {
        let base = Path::new("/managed/package");
        for value in [
            "",
            "/tmp/x.so",
            "../x.so",
            "bin/../../x.so",
            "a\\b.so",
            "a:b.so",
            "a\0b.so",
            "a//b.so",
            "a/./b.so",
        ] {
            assert!(payload_path(base, value).is_err());
        }
        assert!(!identifier(""));
        assert!(!identifier("../escape"));
        assert!(!identifier("MixedCase"));
        assert!(identifier("test.mod-1"));
        assert!(!version("^1.0"));
    }

    #[test]
    fn packed_data_mod_has_one_portable_name_and_no_payload() {
        let scratch = cm_test_support::TempHome::new().unwrap();
        let root = scratch.path().join("source");
        fs::create_dir(&root).unwrap();
        let content = b"accent = 'green'\n";
        fs::write(root.join("theme.toml"), content).unwrap();
        fs::write(
            root.join("mod.toml"),
            format!(
                r#"
format_version = 4
id = "test.theme"
version = "1.2.3"
kind = "sdk"
cm_api = "^1.0"
[[resources]]
path = "theme.toml"
size = {}
sha256 = "{}"
[compat]
abi_major = 1
abi_minor_min = 0
abi_minor_max = 0
host_api_min = "0.0.0"
required_capabilities = []
[provenance]
repository = "https://example.com/theme"
revision = "{}"
license = "Apache-2.0"
release_notes = "Portable theme fixture"
"#,
                content.len(),
                hash(content),
                "a".repeat(40)
            ),
        )
        .unwrap();
        let (name, zip) = pack_cmod(&root).unwrap();
        assert_eq!(name, "test.theme-1.2.3-any.cmod");
        let path = scratch.path().join(name);
        fs::write(&path, zip).unwrap();
        let package = installation_snapshot(&path).unwrap();
        assert_eq!(package.files.len(), 2);
        assert_eq!(package.files["theme.toml"], content);
        assert!(index_native_dependencies(&package).unwrap().is_empty());

        fs::write(root.join("unexpected.bin"), b"undeclared").unwrap();
        assert!(pack_cmod(&root).unwrap_err().message.contains("undeclared"));
    }

    #[test]
    fn seals_pin_bytes_and_disallow_writes() {
        let snapshot = sealed_snapshot(b"verified bytes").unwrap();
        let path = snapshot_path(&snapshot);
        assert_eq!(fs::read(&path).unwrap(), b"verified bytes");
        #[cfg(not(windows))]
        {
            let mut writer = fs::OpenOptions::new().write(true).open(path).unwrap();
            assert!(writer.write_all(b"changed bytes!").is_err());
        }
        #[cfg(windows)]
        assert!(fs::OpenOptions::new().write(true).open(path).is_err());
    }

    #[test]
    fn executable_hash_tracks_bytes_across_link_changes() {
        let base = std::env::temp_dir().join(format!("cm-executable-hash-{}", std::process::id()));
        fs::create_dir_all(&base).unwrap();
        let path = base.join("host");
        let link = base.join("installation");
        fs::write(&path, b"original executable").unwrap();
        let expected = hash(b"original executable");
        assert_eq!(executable_hash(&path).unwrap(), expected);
        fs::hard_link(&path, &link).unwrap();
        #[cfg(not(windows))]
        assert_eq!(executable_hash(&path).unwrap(), expected);
        #[cfg(windows)]
        assert!(executable_hash(&path).is_err());
        fs::remove_file(&link).unwrap();
        assert_eq!(executable_hash(&path).unwrap(), expected);
        fs::write(&path, b"modified executable").unwrap();
        assert_ne!(executable_hash(&path).unwrap(), expected);
        fs::remove_file(&path).unwrap();
        fs::remove_dir(&base).unwrap();
    }

    #[test]
    fn current_executable_has_a_stable_native_identity() {
        let path = current_executable().unwrap();
        assert!(path.is_absolute());
        assert_eq!(
            executable_hash(&path).unwrap(),
            executable_hash(&path).unwrap()
        );
    }

    #[test]
    fn operating_system_randomness_is_available() {
        let mut first = [0; 32];
        let mut second = [0; 32];
        random_bytes(&mut first).unwrap();
        random_bytes(&mut second).unwrap();
        assert_ne!(first, [0; 32]);
        assert_ne!(first, second);
        #[cfg(windows)]
        assert!(crate::manifest::windows_version(&windows_system_version().unwrap()).is_some());
    }

    #[test]
    fn descriptor_reads_reject_symlinks_and_identity_drift() {
        let base = std::env::temp_dir().join(format!("cm-pin-{}", std::process::id()));
        fs::create_dir_all(&base).unwrap();
        let path = base.join("input");
        fs::write(&path, b"old").unwrap();
        let (_, pin) = read_input(&path, 3).unwrap();
        assert!(pin.revalidate().is_ok());
        fs::rename(&path, base.join("old")).unwrap();
        fs::write(&path, b"old").unwrap();
        assert!(pin.revalidate().is_err());
        #[cfg(not(windows))]
        {
            std::os::unix::fs::symlink(&path, base.join("link")).unwrap();
            assert!(read_input(&base.join("link"), 3).is_err());
            std::os::unix::fs::symlink(&base, base.join("directory-link")).unwrap();
            assert!(read_input(&base.join("directory-link/input"), 3).is_err());
        }
        #[cfg(windows)]
        {
            fs::hard_link(&path, base.join("link")).unwrap();
            assert!(read_input(&path, 3).is_err());
            assert!(read_input(&base.join("link"), 3).is_err());
        }
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn resource_at_the_abi_limit_is_readable() {
        let base = std::env::temp_dir().join(format!("cm-resource-limit-{}", std::process::id()));
        fs::create_dir_all(&base).unwrap();
        let path = base.join("resource");
        fs::File::create(&path)
            .unwrap()
            .set_len(MAX_RESOURCE)
            .unwrap();
        assert_eq!(
            read_input(&path, MAX_RESOURCE).unwrap().0.len() as u64,
            MAX_RESOURCE
        );
        fs::File::create(&path)
            .unwrap()
            .set_len(MAX_RESOURCE + 1)
            .unwrap();
        assert!(read_input(&path, MAX_RESOURCE).is_err());
        fs::remove_file(path).unwrap();
        fs::remove_dir(base).unwrap();
    }
}
