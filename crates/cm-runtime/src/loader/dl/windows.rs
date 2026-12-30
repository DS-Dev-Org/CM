// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

use std::ffi::CStr;
use std::ffi::OsStr;
use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::ffi::OsStringExt;
use std::path::Path;
use std::path::PathBuf;
use std::ptr::NonNull;

use libloading::os::windows::Library;

unsafe extern "C" {
    fn cm_windows_pin_copy(bytes: *const u8, length: usize, kind: u32) -> *mut c_void;
    fn cm_windows_pin_copy_at(
        bytes: *const u8,
        length: usize,
        kind: u32,
        parent: *const u16,
    ) -> *mut c_void;
    fn cm_windows_pin_free(pin: *mut c_void);
    fn cm_windows_pin_path(pin: *const c_void) -> *const u16;
    fn cm_windows_pin_load(pin: *const c_void, dependencies: *const u16) -> *mut c_void;
}

fn wide(value: &OsStr) -> Result<Vec<u16>, String> {
    let mut result: Vec<_> = value.encode_wide().collect();
    if result.contains(&0) || result.len() >= 4096 {
        return Err("Windows path/dependency list exceeds bounds or contains NUL".into());
    }
    result.push(0);
    Ok(result)
}

pub(crate) struct Snapshot {
    pin: NonNull<c_void>,
    path: PathBuf,
}

// The snapshot owns ordinary file handles with no thread affinity.
unsafe impl Send for Snapshot {}

impl Snapshot {
    fn take(pin: *mut c_void) -> Result<Self, String> {
        let pin = NonNull::new(pin).ok_or_else(|| std::io::Error::last_os_error().to_string())?;
        let path = unsafe { cm_windows_pin_path(pin.as_ptr()) };
        let length = (0..4096).find(|&at| unsafe { *path.add(at) == 0 }).unwrap();
        let path =
            std::ffi::OsString::from_wide(unsafe { std::slice::from_raw_parts(path, length) });
        Ok(Self {
            pin,
            path: path.into(),
        })
    }

    pub(crate) fn create(bytes: &[u8], name: &CStr) -> Result<Self, String> {
        let kind = match name.to_bytes() {
            b"cm-mod-payload" => 0,
            b"cm-distribution-verifier" => 1,
            b"cm-distribution-bundle" => 2,
            _ => 3,
        };
        Self::take(unsafe { cm_windows_pin_copy(bytes.as_ptr(), bytes.len(), kind) })
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn load(self, needed: &[String]) -> Result<&'static Library, String> {
        let dependencies = wide(OsStr::new(&needed.join(",")))?;
        // Constructors can publish pointers even if loading or negotiation fails.
        let module = unsafe { cm_windows_pin_load(self.pin.as_ptr(), dependencies.as_ptr()) };
        if module.is_null() {
            return Err(std::io::Error::last_os_error().to_string());
        }
        let library = unsafe { Library::from_raw(module as _) };
        // LoadLibraryExW 已映射并核对该副本，释放用于检查的目录句柄。
        drop(self);
        Ok(Box::leak(Box::new(library)))
    }
}

pub(crate) fn prepare_snapshots(home: &Path) -> Result<(), String> {
    // 刷新父目录需要写权限，必须先于并行 DLL 快照的只读目录锁。
    crate::fs::Directory::open(home)?.child("snapshots")?;
    Ok(())
}

pub(crate) fn load_entry(
    home: &Path,
    bytes: &[u8],
    dependencies: &[String],
) -> Result<cm_abi::ModEntry, String> {
    let root = crate::fs::Directory::open(home)?;
    let staging = crate::fs::Directory::open(&root.path.join("snapshots"))?;
    root.check()?;
    let expected = crate::fs::identity(&staging.file)?;
    let path = staging.path.clone();
    let parent = wide(path.as_os_str())?;
    drop(staging);
    let snapshot = Snapshot::take(unsafe {
        cm_windows_pin_copy_at(bytes.as_ptr(), bytes.len(), 0, parent.as_ptr())
    })
    .map_err(|error| format!("Windows snapshot: {error}"))?;
    if crate::fs::identity(&crate::fs::Directory::open(&path)?.file)? != expected {
        return Err("snapshot directory identity changed".into());
    }
    let library = snapshot.load(dependencies)?;
    unsafe { library.get::<cm_abi::ModEntry>(b"cm_mod_entry\0") }
        .map(|entry| *entry)
        .map_err(|err| err.to_string())
}

pub(crate) fn encode_path(path: &Path) -> Vec<u8> {
    path.as_os_str()
        .encode_wide()
        .flat_map(u16::to_le_bytes)
        .collect()
}

impl Drop for Snapshot {
    fn drop(&mut self) {
        unsafe { cm_windows_pin_free(self.pin.as_ptr()) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_budgets_distinguish_verifiers_modules_and_bundles() {
        for (kind, limit) in [(0, 64), (1, 128), (2, 2), (3, 32)] {
            assert!(
                unsafe { cm_windows_pin_copy(b"x".as_ptr(), limit * 1024 * 1024 + 1, kind) }
                    .is_null()
            );
        }
        assert!(unsafe { cm_windows_pin_copy(b"x".as_ptr(), 1, 4) }.is_null());
        let bytes = vec![b'x'; 33 * 1024 * 1024];
        let snapshot = Snapshot::create(&bytes, c"cm-distribution-verifier").unwrap();
        let path = snapshot.path().to_owned();
        assert_eq!(std::fs::metadata(&path).unwrap().len(), bytes.len() as u64);
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        drop(snapshot);
        assert!(!path.exists());
    }
}
