// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! 一个进程独占一个映射；最多 4 个原生 worker 各占一个槽。
//! 正常路径写入固定大小记录。异常路径仅向当前线程的槽写入原子整数。
use super::sys;
use crate::{
    fs::{self, Directory},
    loader,
};
use std::{
    ffi::OsStr,
    io,
    path::Path,
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicUsize, Ordering},
    },
};

const MAGIC: usize = 0x434d_4201;
const N: usize = 8;

#[repr(C)]
struct Slot {
    fault: sys::Fault,
    start: usize,
    end: usize,
    owner: [u8; 128],
    callback: [u8; 320],
    generation: [u8; 64],
}
#[repr(C)]
struct Page {
    magic: usize,
    clean: AtomicUsize,
    slots: [Slot; N],
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Incident {
    pub owner: String,
    pub callback: String,
    pub generation: String,
    pub instruction: usize,
    pub address: usize,
    pub code: usize,
    pub in_module: bool,
    pub code_range: (usize, usize),
}

fn string(bytes: &[u8]) -> Option<String> {
    std::str::from_utf8(bytes.split(|&b| b == 0).next()?)
        .ok()
        .map(str::to_owned)
}
fn fill(dest: &mut [u8], s: &str) {
    dest.fill(0);
    let n = dest.len().min(s.len());
    dest[..n].copy_from_slice(&s.as_bytes()[..n]);
}

impl Page {
    fn incident(&self) -> Option<Incident> {
        if self.magic != MAGIC || self.clean.load(Ordering::Acquire) != 0 {
            return None;
        }
        let slot = self
            .slots
            .iter()
            .find(|s| s.fault.code.load(Ordering::Acquire) != 0)?;
        let instruction = slot.fault.instruction.load(Ordering::Relaxed);
        let located = self
            .slots
            .iter()
            .find(|s| (s.start..s.end).contains(&instruction));
        let module = located.unwrap_or(slot);
        let owner = string(&module.owner)?;
        let generation = string(&module.generation)?;
        let callback = string(&slot.callback)?;
        if !loader::identifier(&owner)
            || !loader::digest(&generation)
            || callback.is_empty()
            || callback.chars().any(char::is_control)
        {
            return None;
        }
        Some(Incident {
            owner,
            callback,
            generation,
            instruction,
            address: slot.fault.address.load(Ordering::Relaxed),
            code: slot.fault.code.load(Ordering::Acquire),
            code_range: (module.start, module.end),
            in_module: located.is_some(),
        })
    }
}

pub(super) struct Journal {
    page: *mut Page,
    busy: Mutex<[bool; N]>,
    _lease: fs::Handle,
}
// 页由文件锁独占。busy 锁只分配槽，线程退出回调前始终独占选中的槽。
unsafe impl Send for Journal {}
unsafe impl Sync for Journal {}

fn io_error(e: io::Error) -> String {
    e.to_string()
}

impl Journal {
    pub fn open(
        home: &Path,
        mut recover: impl FnMut(&Directory, Incident) -> Result<(), String>,
    ) -> Result<Self, String> {
        static INSTALLED: OnceLock<Result<(), String>> = OnceLock::new();
        INSTALLED
            .get_or_init(|| sys::install().map_err(io_error))
            .clone()?;
        let dir = Directory::open(home)?.child("crash")?;
        let mut active = None;
        for n in 0..64 {
            let name = if n == 0 {
                "breadcrumb".to_owned()
            } else {
                format!("breadcrumb.{n}")
            };
            if active.is_some() && !dir.path.join(&name).try_exists().map_err(io_error)? {
                continue;
            }
            let file = fs::open_lock(&dir.file, OsStr::new(&name), true).map_err(io_error)?;
            match fs::try_lock(&file, true) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => continue,
                Err(e) => return Err(e.to_string()),
            }
            let len = size_of::<Page>();
            let size = file.metadata().map_err(io_error)?.len();
            if size != 0 && size != len as u64 {
                return Err("invalid breadcrumb length".into());
            }
            if size == 0 {
                file.set_len(len as u64).map_err(io_error)?;
            }
            let page = sys::map(&file, len).map_err(io_error)?.cast::<Page>();
            let incident = unsafe { (*page).incident() };
            if let Some(incident) = incident
                && let Err(e) = recover(&dir, incident)
            {
                unsafe { sys::unmap(page.cast(), len) };
                return Err(e);
            }
            unsafe {
                page.write_bytes(0, 1);
                (*page).magic = MAGIC;
            }
            let journal = Self {
                page,
                busy: Mutex::new([false; N]),
                _lease: file,
            };
            if active.is_none() {
                active = Some(journal)
            }
        }
        active.ok_or_else(|| "no free crash journal".into())
    }

    pub fn call<T>(
        &self,
        owner: &str,
        generation: &str,
        callback: &str,
        range: (usize, usize),
        body: impl FnOnce() -> T,
    ) -> T {
        let index = {
            let mut busy = self.busy.lock().unwrap();
            let index = busy
                .iter()
                .position(|b| !*b)
                .expect("bounded CM worker pool");
            busy[index] = true;
            index
        };
        // 只构造当前槽的引用，避免并发修改整个 Page。
        let slot = unsafe {
            &mut *std::ptr::addr_of_mut!((*self.page).slots)
                .cast::<Slot>()
                .add(index)
        };
        fill(&mut slot.owner, owner);
        fill(&mut slot.generation, generation);
        fill(&mut slot.callback, callback);
        (slot.start, slot.end) = range;
        let before = sys::active(&slot.fault);
        let result = body();
        sys::active(before);
        slot.fault.code.store(0, Ordering::Release);
        slot.owner.fill(0);
        slot.callback.fill(0);
        slot.generation.fill(0);
        slot.start = 0;
        slot.end = 0;
        self.busy.lock().unwrap()[index] = false;
        result
    }
    pub fn clean(&self) {
        unsafe { (*self.page).clean.store(1, Ordering::Release) }
    }
}
impl Drop for Journal {
    fn drop(&mut self) {
        self.clean();
        unsafe { sys::unmap(self.page.cast(), size_of::<Page>()) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn callbacks_are_scoped_and_address_resolves_the_image() {
        let temp = cm_test_support::TempHome::new().unwrap();
        let root = temp.path().join("cm");
        crate::runtime::create_home(&root).unwrap();
        let journal = Journal::open(&root, |_, _| panic!("fresh home")).unwrap();
        let second = Journal::open(&root, |_, _| panic!("active home")).unwrap();
        assert!(root.join("crash/breadcrumb.1").is_file());
        drop(second);
        let pc = std::hint::black_box::<fn()>(callbacks_are_scoped_and_address_resolves_the_image)
            as usize;
        let range = sys::code_range(pc).unwrap();
        let generation = "1".repeat(64);
        journal.call("example", &generation, "tool.wrap", range, || {
            sys::simulate(pc);
        });
        let page = unsafe { &*journal.page };
        assert!(page.incident().is_none());
        assert_eq!(page.slots[0].owner, [0; 128]);
        assert_eq!(page.slots[0].fault.instruction.load(Ordering::Relaxed), pc);
        journal.clean();
        assert_eq!(page.clean.load(Ordering::Acquire), 1);
    }
}
