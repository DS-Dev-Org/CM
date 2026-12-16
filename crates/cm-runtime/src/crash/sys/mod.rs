// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! 只在故障线程已有活动记录时写原子字段。映射和地址解析都在正常路径完成。
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(unix)]
mod unix;
#[cfg(unix)]
pub(super) use unix::{install, map, unmap};
#[cfg(windows)]
mod windows;
#[cfg(target_os = "linux")]
pub(super) use linux::code_range;
#[cfg(target_os = "linux")]
use linux::instruction;
#[cfg(target_os = "macos")]
pub(super) use macos::code_range;
#[cfg(target_os = "macos")]
use macos::instruction;
use std::sync::atomic::{AtomicUsize, Ordering};
#[cfg(windows)]
pub(super) use windows::*;

#[repr(C)]
pub(super) struct Fault {
    pub instruction: AtomicUsize,
    pub address: AtomicUsize,
    pub code: AtomicUsize,
}

thread_local! {
    // 常量 TLS，不使用析构、堆分配或锁。
    static ACTIVE:std::cell::Cell<*const Fault>=const{std::cell::Cell::new(std::ptr::null())};
}
pub(super) fn active(pointer: *const Fault) -> *const Fault {
    #[cfg(target_os = "macos")]
    macos::prepare_thread();
    ACTIVE.replace(pointer)
}

fn record(instruction: usize, address: usize, code: usize) {
    ACTIVE.with(|slot| {
        // 映射所有者存活到本线程退回宿主、撤销 ACTIVE 之后。
        if let Some(fault) = unsafe { slot.get().as_ref() } {
            fault.instruction.store(instruction, Ordering::Relaxed);
            fault.address.store(address, Ordering::Relaxed);
            fault.code.store(code, Ordering::Release);
        }
    })
}

#[cfg(test)]
pub(super) fn simulate(pc: usize) {
    record(pc, 0, 1)
}
