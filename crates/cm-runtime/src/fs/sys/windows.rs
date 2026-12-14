// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

use std::ffi::OsString;
use std::ffi::{OsStr, c_void};
use std::fs::File;
use std::io;
use std::io::Read;
use std::io::Seek;
use std::io::SeekFrom;
use std::io::Write;
use std::ops::Deref;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::ffi::OsStringExt;
use std::os::windows::io::FromRawHandle;
use std::path::Path;
use std::path::PathBuf;
use std::ptr::NonNull;
use std::sync::Arc;

use windows_sys::Wdk::Storage::FileSystem::{
    FILE_RENAME_INFORMATION, FileRenameInformation, NtSetInformationFile,
};
use windows_sys::Win32::Foundation::{ERROR_INVALID_NAME, HANDLE, RtlNtStatusToDosError};
use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;

use super::{Information, PrivateMetadata};
use crate::fs::Directory;

pub(crate) fn check_private_directory(file: &Handle) -> Result<(), String> {
    file.check_private()
}

pub(crate) fn adopt_private_directory(file: &Handle) -> Result<(), String> {
    file.check_private()
}

impl Directory {
    pub(crate) fn remove_entry(
        &self,
        name: &OsStr,
        expected: super::Identity,
        directory: bool,
        snapshot: bool,
    ) -> Result<(), String> {
        if !snapshot || directory {
            return self.remove(name, expected, directory);
        }
        self.check()?;
        self.file.remove_kind(name, expected, 2)?;
        self.sync()
    }

    pub(crate) fn snapshots() -> Result<Self, String> {
        let file = crate::fs::Handle::snapshot_root()?;
        let path = file.path().to_owned();
        Ok(Self { file, path })
    }

    pub(crate) fn run_snapshot_child(
        &self,
        name: &str,
        command: &mut std::process::Command,
    ) -> Result<std::process::ExitStatus, String> {
        let stage = self.staging(name)?;
        let expected = crate::fs::identity(&stage.file)?;
        let path = stage.path.clone();
        drop(stage);
        let stage = Self::open(&path)?;
        if crate::fs::identity(&stage.file)? != expected {
            return Err("snapshot staging identity changed before launch".into());
        }
        let status = command.env("CM_WINDOWS_SNAPSHOT_ROOT", &path).status();
        drop(stage);
        discard(self, name, expected).map_err(|error| {
            format!(
                "snapshot cleanup failed; retained {}: {error}",
                path.display()
            )
        })?;
        status.map_err(|error| format!("snapshot child launch failed: {error}"))
    }

    pub(crate) fn create_home(path: &Path) -> Result<Self, String> {
        let parent = crate::fs::open_directory(path.parent().ok_or("missing home parent")?)?;
        let file = parent.create_home(path.file_name().ok_or("missing home name")?)?;
        let result = Self {
            file,
            path: path.into(),
        };
        result
            .check()
            .map_err(|error| format!("committed: private home created; {error}"))?;
        Ok(result)
    }

    pub(crate) fn child_mode(&self, name: &str, create_only: bool) -> Result<Self, String> {
        self.check()?;
        let result = Self {
            file: self.file.create_directory(OsStr::new(name), create_only)?,
            path: self.path.join(name),
        };
        result.check()?;
        self.file.sync_private_directory()?;
        self.check()?;
        Ok(result)
    }

    // The caller must flush, revalidate, and discard its staging tree on failure.
    pub(crate) fn create_output(&self, name: &str) -> Result<crate::fs::Handle, String> {
        self.check()?;
        self.file.create_output(OsStr::new(name))
    }

    pub(crate) fn writer_file(&self, create: bool) -> Result<crate::fs::Handle, String> {
        self.check()?;
        crate::fs::open_lock(&self.file, OsStr::new(".cm-write.lock"), create)
            .map_err(|error| error.to_string())
    }

    pub(crate) fn remove(
        &self,
        name: &OsStr,
        expected: crate::fs::Identity,
        directory: bool,
    ) -> Result<(), String> {
        self.check()?;
        self.file.remove(name, expected, directory)?;
        self.file
            .sync_private_directory()
            .and_then(|()| self.check())
            .map_err(|error| format!("committed: private removal completed; {error}"))
    }
}

pub(crate) fn discard(
    parent: &Directory,
    name: &str,
    expected: crate::fs::Identity,
) -> Result<(), String> {
    parent.check()?;
    let file = crate::fs::open_at(&parent.file, OsStr::new(name), true)?;
    if crate::fs::identity(&file)? != expected {
        return Err("staging directory identity changed".into());
    }
    let stage = Directory {
        file,
        path: parent.path.join(name),
    };
    stage.check()?;
    let names = crate::fs::entries(&stage.file)?.collect::<Result<Vec<_>, _>>()?;
    for name in names {
        if let Ok(file) = crate::fs::open_at(&stage.file, &name, true) {
            file.check_private()?;
            let expected = crate::fs::identity(&file)?;
            drop(file);
            discard(
                &stage,
                name.to_str().ok_or("non-UTF8 staging name")?,
                expected,
            )?;
        } else {
            let file = crate::fs::open_at(&stage.file, &name, false)?;
            file.check_private()?;
            let expected = crate::fs::identity(&file)?;
            drop(file);
            stage.remove(&name, expected, false)?;
        }
    }
    stage.check()?;
    drop(stage);
    parent.remove(OsStr::new(name), expected, true)
}

pub(crate) fn entries(
    file: &Handle,
) -> Result<impl Iterator<Item = Result<OsString, String>>, String> {
    let entries = std::fs::read_dir(file.path()).map_err(|error| error.to_string())?;
    Ok(entries.map(|entry| {
        entry
            .map(|entry| entry.file_name())
            .map_err(|e| e.to_string())
    }))
}

pub(crate) fn entry_is_dir(file: &Handle, name: &OsStr) -> Result<bool, String> {
    use std::os::windows::fs::MetadataExt;
    use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
    if Path::new(name).file_name() != Some(name) {
        return Err("expected a single file name".into());
    }
    let metadata = std::fs::symlink_metadata(file.path().join(name)).map_err(|e| e.to_string())?;
    if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err("links and special files are forbidden".into());
    }
    Ok(metadata.is_dir())
}

pub(crate) fn try_lock(file: &Handle, exclusive: bool) -> io::Result<()> {
    file.check_private().map_err(io::Error::other)?;
    if exclusive {
        file.try_lock()
    } else {
        file.try_lock_shared()
    }
    .map_err(Into::into)
}

#[repr(C)]
struct NativeInformation {
    volume: u64,
    id: [u8; 16],
    size: i64,
    modified: i64,
    changed: i64,
    links: u32,
    attributes: u32,
}

unsafe extern "C" {
    fn cm_windows_snapshot_root() -> *mut c_void;
    fn cm_windows_directory_open(path: *const u16) -> *mut std::ffi::c_void;
    fn cm_windows_child_open(
        parent: *const std::ffi::c_void,
        name: *const u16,
        directory: i32,
    ) -> *mut std::ffi::c_void;
    fn cm_windows_checkpoint_open(parent: *const c_void, name: *const u16) -> *mut c_void;
    fn cm_windows_file_information(
        pin: *const std::ffi::c_void,
        info: *mut NativeInformation,
    ) -> i32;
    fn cm_windows_pin_duplicate(pin: *const std::ffi::c_void) -> *mut std::ffi::c_void;
    fn cm_windows_pin_path(pin: *const std::ffi::c_void) -> *const u16;
    fn cm_windows_pin_free(pin: *mut std::ffi::c_void);
    fn cm_windows_private_check(pin: *const std::ffi::c_void) -> i32;
    fn cm_windows_private_metadata(
        pin: *const std::ffi::c_void,
        attributes: *mut u32,
        text: *mut u16,
        capacity: usize,
    ) -> i32;
    fn cm_windows_private_copy_metadata(
        target: *const std::ffi::c_void,
        source: *const std::ffi::c_void,
    ) -> i32;
    fn cm_windows_private_create(
        parent: *const std::ffi::c_void,
        name: *const u16,
    ) -> *mut std::ffi::c_void;
    fn cm_windows_private_write(
        parent: *const std::ffi::c_void,
        name: *const u16,
        bytes: *const u8,
        length: usize,
    ) -> i32;
    fn cm_windows_private_directory(
        parent: *const std::ffi::c_void,
        name: *const u16,
        create_only: i32,
    ) -> *mut std::ffi::c_void;
    fn cm_windows_private_sync(directory: *const std::ffi::c_void) -> i32;
    fn cm_windows_home_create(
        parent: *const std::ffi::c_void,
        name: *const u16,
        created: *mut i32,
    ) -> *mut std::ffi::c_void;
    fn cm_windows_private_publish(
        parent: *const std::ffi::c_void,
        source: *const u16,
        target: *const u16,
    ) -> i32;
    fn cm_windows_private_replace(
        parent: *const std::ffi::c_void,
        source: *const u16,
        target: *const u16,
        volume: u64,
        id: *const u8,
    ) -> i32;
    fn cm_windows_private_remove(
        parent: *const std::ffi::c_void,
        name: *const u16,
        volume: u64,
        id: *const u8,
        directory: i32,
    ) -> i32;
    fn cm_windows_lock_open(
        parent: *const std::ffi::c_void,
        name: *const u16,
        create: i32,
    ) -> *mut std::ffi::c_void;
}

struct Pin(NonNull<std::ffi::c_void>);

// The immutable pin contains only Windows handles; Arc closes them after the final reader.
unsafe impl Send for Pin {}
unsafe impl Sync for Pin {}

impl Drop for Pin {
    fn drop(&mut self) {
        unsafe { cm_windows_pin_free(self.0.as_ptr()) };
    }
}

pub(crate) struct Handle {
    file: File,
    pin: Arc<Pin>,
    path: PathBuf,
}

impl Handle {
    pub(crate) fn snapshot_root() -> Result<Self, String> {
        Self::take(unsafe { cm_windows_snapshot_root() })
    }

    pub(crate) fn private_metadata(&self) -> Result<(u32, String), String> {
        let mut text = vec![0; 4096];
        let mut attributes = 0;
        if unsafe {
            cm_windows_private_metadata(
                self.pin.0.as_ptr(),
                &mut attributes,
                text.as_mut_ptr(),
                text.len(),
            )
        } == 0
        {
            return Err(io::Error::last_os_error().to_string());
        }
        let length = text
            .iter()
            .position(|value| *value == 0)
            .ok_or("unterminated private metadata")?;
        Ok((
            attributes,
            String::from_utf16(&text[..length]).map_err(|e| e.to_string())?,
        ))
    }

    // Only use on unpublished output; failure can leave partially copied metadata.
    pub(crate) fn copy_metadata(&self, source: &Self) -> Result<(), String> {
        let target = self.pin.0.as_ptr();
        let source = source.pin.0.as_ptr();
        let result = unsafe { cm_windows_private_copy_metadata(target, source) };
        if result != 1 {
            let error = io::Error::last_os_error();
            return Err(format!("private metadata copy failed ({result}): {error}"));
        }
        Ok(())
    }

    pub(crate) fn check_private(&self) -> Result<(), String> {
        if unsafe { cm_windows_private_check(self.pin.0.as_ptr()) } == 0 {
            return Err(io::Error::last_os_error().to_string());
        }
        Ok(())
    }

    pub(crate) fn create_file(&self, name: &OsStr, bytes: &[u8]) -> Result<(), String> {
        let name = wide(name)?;
        if unsafe {
            cm_windows_private_write(
                self.pin.0.as_ptr(),
                name.as_ptr(),
                bytes.as_ptr(),
                bytes.len(),
            )
        } == 0
        {
            return Err(io::Error::last_os_error().to_string());
        }
        Ok(())
    }

    pub(crate) fn create_output(&self, name: &OsStr) -> Result<Self, String> {
        let name = wide(name)?;
        Self::take(unsafe { cm_windows_private_create(self.pin.0.as_ptr(), name.as_ptr()) })
    }

    pub(crate) fn create_directory(&self, name: &OsStr, create_only: bool) -> Result<Self, String> {
        let name = wide(name)?;
        Self::take(unsafe {
            cm_windows_private_directory(self.pin.0.as_ptr(), name.as_ptr(), i32::from(create_only))
        })
    }

    pub(crate) fn create_home(&self, name: &OsStr) -> Result<Self, String> {
        let name = wide(name)?;
        let mut created = 0;
        let raw =
            unsafe { cm_windows_home_create(self.pin.0.as_ptr(), name.as_ptr(), &mut created) };
        Self::take(raw).map_err(|error| {
            if created != 0 {
                format!("committed: private home created; {error}")
            } else {
                error
            }
        })
    }

    pub(crate) fn sync_private_directory(&self) -> Result<(), String> {
        if unsafe { cm_windows_private_sync(self.pin.0.as_ptr()) } == 0 {
            let error = io::Error::last_os_error();
            return Err(format!("private directory flush failed: {error}"));
        }
        Ok(())
    }

    pub(crate) fn rename(
        &self,
        source: &OsStr,
        target: &OsStr,
        expected: Option<super::Identity>,
    ) -> Result<bool, String> {
        let source = wide(source)?;
        let target = wide(target)?;
        match unsafe {
            if let Some((volume, id)) = expected {
                cm_windows_private_replace(
                    self.pin.0.as_ptr(),
                    source.as_ptr(),
                    target.as_ptr(),
                    volume,
                    id.as_ptr(),
                )
            } else {
                cm_windows_private_publish(self.pin.0.as_ptr(), source.as_ptr(), target.as_ptr())
            }
        } {
            1 => Ok(true),
            0 => Ok(false),
            -2 => Err(format!(
                "committed: namespace publication completed; {}",
                io::Error::last_os_error()
            )),
            code => {
                let error = io::Error::last_os_error();
                let operation = match code {
                    -3 => "source open",
                    -4 => "permission validation",
                    -5 => "target preparation",
                    -6 => "rename",
                    _ => "parent validation",
                };
                Err(format!("namespace publication {operation} failed: {error}"))
            }
        }
    }

    pub(crate) fn remove(
        &self,
        name: &OsStr,
        expected: super::Identity,
        directory: bool,
    ) -> Result<(), String> {
        self.remove_kind(name, expected, i32::from(directory))
    }

    fn remove_kind(
        &self,
        name: &OsStr,
        expected: super::Identity,
        kind: i32,
    ) -> Result<(), String> {
        let name = wide(name)?;
        match unsafe {
            cm_windows_private_remove(
                self.pin.0.as_ptr(),
                name.as_ptr(),
                expected.0,
                expected.1.as_ptr(),
                kind,
            )
        } {
            1 => Ok(()),
            -2 => Err(format!(
                "committed: private removal completed; {}",
                io::Error::last_os_error()
            )),
            code => {
                let error = io::Error::last_os_error();
                let operation = match code {
                    -3 => "source open",
                    -4 => "permission validation",
                    -5 => "identity validation",
                    -6 => "disposition",
                    _ => "parent validation",
                };
                Err(format!("private removal {operation} failed: {error}"))
            }
        }
    }

    fn take(raw: *mut std::ffi::c_void) -> Result<Self, String> {
        let pin = Arc::new(Pin(
            NonNull::new(raw).ok_or_else(|| io::Error::last_os_error().to_string())?
        ));
        let raw = unsafe { cm_windows_pin_duplicate(pin.0.as_ptr()) };
        if raw.is_null() {
            return Err(io::Error::last_os_error().to_string());
        }
        let file = unsafe { File::from_raw_handle(raw) };
        let path = unsafe { cm_windows_pin_path(pin.0.as_ptr()) };
        let mut length = 0;
        while length < 4096 && unsafe { *path.add(length) } != 0 {
            length += 1;
        }
        if length == 4096 {
            return Err("pinned input path exceeds its bound".into());
        }
        let path = OsString::from_wide(unsafe { std::slice::from_raw_parts(path, length) });
        Ok(Self {
            file,
            pin,
            path: path.into(),
        })
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn try_clone(&self) -> io::Result<Self> {
        Ok(Self {
            file: self.file.try_clone()?,
            pin: Arc::clone(&self.pin),
            path: self.path.clone(),
        })
    }
}

impl Deref for Handle {
    type Target = File;

    fn deref(&self) -> &File {
        &self.file
    }
}

impl Read for Handle {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        self.file.read(bytes)
    }
}

impl Seek for Handle {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        self.file.seek(position)
    }
}

impl Write for Handle {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.file.write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

fn wide(value: &OsStr) -> Result<Vec<u16>, String> {
    let mut value: Vec<_> = value.encode_wide().collect();
    if value.is_empty() || value.len() >= 4096 || value.contains(&0) {
        return Err("invalid Windows input path".into());
    }
    value.push(0);
    Ok(value)
}

pub(crate) fn open_directory(path: &Path) -> Result<Handle, String> {
    let path = wide(path.as_os_str())?;
    Handle::take(unsafe { cm_windows_directory_open(path.as_ptr()) })
}

pub(crate) fn open_at(parent: &Handle, name: &OsStr, directory: bool) -> Result<Handle, String> {
    let name = wide(name)?;
    Handle::take(unsafe {
        cm_windows_child_open(parent.pin.0.as_ptr(), name.as_ptr(), i32::from(directory))
    })
}

pub(crate) fn open_lock(parent: &Handle, name: &OsStr, create: bool) -> io::Result<Handle> {
    let name = wide(name).map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
    let raw =
        unsafe { cm_windows_lock_open(parent.pin.0.as_ptr(), name.as_ptr(), i32::from(create)) };
    if raw.is_null() {
        return Err(io::Error::last_os_error());
    }
    Handle::take(raw).map_err(io::Error::other)
}

pub(crate) fn information(file: &Handle) -> Result<Information, String> {
    let mut info = std::mem::MaybeUninit::uninit();
    if unsafe { cm_windows_file_information(file.pin.0.as_ptr(), info.as_mut_ptr()) } == 0 {
        return Err(io::Error::last_os_error().to_string());
    }
    let info: NativeInformation = unsafe { info.assume_init() };
    Ok(Information {
        identity: (info.volume, info.id),
        size: u64::try_from(info.size).map_err(|_| "negative input length")?,
        modified: (info.modified, 0),
        changed: (info.changed, 0),
        regular: info.attributes & 0x10 == 0,
        links: u64::from(info.links),
        attributes: info.attributes,
    })
}

pub(crate) fn private_metadata(file: &Handle) -> io::Result<PrivateMetadata> {
    let before = information(file).map_err(io::Error::other)?;
    let (attributes, descriptor) = file.private_metadata().map_err(io::Error::other)?;
    let information = information(file).map_err(io::Error::other)?;
    if before != information || attributes != information.attributes {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "state metadata changed while reading",
        ));
    }
    Ok(PrivateMetadata {
        information,
        descriptor,
    })
}

pub(crate) fn snapshot_file(parent: &Handle, name: &OsStr) -> Result<Handle, String> {
    let name = wide(name)?;
    let file =
        Handle::take(unsafe { cm_windows_checkpoint_open(parent.pin.0.as_ptr(), name.as_ptr()) })?;
    file.check_private()?;
    Ok(file)
}

pub(crate) fn copy_metadata(dst: &Handle, src: &Handle) -> Result<(), String> {
    dst.copy_metadata(src)
}

pub(crate) fn reflink(src: &Handle, dst: &Handle, size: u64) -> bool {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::System::{
        IO::DeviceIoControl,
        Ioctl::{DUPLICATE_EXTENTS_DATA, FSCTL_DUPLICATE_EXTENTS_TO_FILE},
    };
    if size == 0 || dst.set_len(size).is_err() {
        return false;
    }
    let request = DUPLICATE_EXTENTS_DATA {
        FileHandle: src.as_raw_handle(),
        SourceFileOffset: 0,
        TargetFileOffset: 0,
        ByteCount: size as i64,
    };
    let mut returned = 0;
    unsafe {
        DeviceIoControl(
            dst.as_raw_handle(),
            FSCTL_DUPLICATE_EXTENTS_TO_FILE,
            std::ptr::from_ref(&request).cast(),
            std::mem::size_of_val(&request) as u32,
            std::ptr::null_mut(),
            0,
            &mut returned,
            std::ptr::null_mut(),
        ) != 0
    }
}

pub(crate) fn private_regular(parent: &Handle, name: &OsStr) -> Result<Handle, String> {
    let file = open_at(parent, name, false)?;
    file.check_private()?;
    Ok(file)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cm_windows_rename_handle(
    handle: HANDLE,
    name: *const u16,
    length: usize,
    replace: i32,
) -> u32 {
    const MAX_NAME: usize = 255;
    const HEADER: usize = std::mem::size_of::<FILE_RENAME_INFORMATION>();
    if !(1..=MAX_NAME).contains(&length) {
        return ERROR_INVALID_NAME;
    }
    #[repr(C)]
    union Buffer {
        info: FILE_RENAME_INFORMATION,
        bytes: [u8; HEADER + MAX_NAME * std::mem::size_of::<u16>()],
    }
    let mut buffer = Buffer {
        bytes: [0; HEADER + MAX_NAME * std::mem::size_of::<u16>()],
    };
    let info = std::ptr::from_mut(&mut buffer).cast::<FILE_RENAME_INFORMATION>();
    let name_bytes = length * std::mem::size_of::<u16>();
    let mut status = IO_STATUS_BLOCK::default();
    // C 持有已验证的句柄并提供单个 UTF-16 文件名。空 RootDirectory 使重命名留在原父目录。
    let result = unsafe {
        (*info).Anonymous.ReplaceIfExists = replace != 0;
        (*info).FileNameLength = name_bytes as u32;
        let target = info
            .cast::<u8>()
            .add(std::mem::offset_of!(FILE_RENAME_INFORMATION, FileName))
            .cast();
        std::ptr::copy_nonoverlapping(name, target, length);
        NtSetInformationFile(
            handle,
            &mut status,
            info.cast::<c_void>(),
            (HEADER + name_bytes) as u32,
            FileRenameInformation,
        )
    };
    if result < 0 {
        unsafe { RtlNtStatusToDosError(result) }
    } else {
        0
    }
}
