// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

use std::{io, os::windows::io::AsRawHandle, ptr};
use windows_sys::Win32::{
    Foundation::{
        CloseHandle, EXCEPTION_ACCESS_VIOLATION, EXCEPTION_ILLEGAL_INSTRUCTION,
        EXCEPTION_IN_PAGE_ERROR, EXCEPTION_INT_DIVIDE_BY_ZERO, EXCEPTION_STACK_OVERFLOW,
    },
    System::{
        Diagnostics::Debug::{
            AddVectoredExceptionHandler, EXCEPTION_CONTINUE_SEARCH, EXCEPTION_POINTERS,
        },
        Memory::*,
    },
};

pub(crate) fn map(file: &std::fs::File, len: usize) -> io::Result<*mut u8> {
    unsafe {
        let handle = CreateFileMappingW(
            file.as_raw_handle(),
            ptr::null(),
            PAGE_READWRITE,
            0,
            0,
            ptr::null(),
        );
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        let view = MapViewOfFile(handle, FILE_MAP_WRITE, 0, 0, len);
        let err = io::Error::last_os_error();
        CloseHandle(handle);
        if view.Value.is_null() {
            return Err(err);
        }
        Ok(view.Value.cast())
    }
}
pub(crate) unsafe fn unmap(ptr: *mut u8, _len: usize) {
    unsafe {
        UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: ptr.cast() });
    }
}
pub(crate) fn code_range(pc: usize) -> Option<(usize, usize)> {
    let mut region = MEMORY_BASIC_INFORMATION::default();
    if unsafe { VirtualQuery(pc as *const _, &mut region, size_of_val(&region)) } == 0 {
        return None;
    }
    // PE 同一代码段可能因重定位和页面保护属性拆成多个相邻区域。
    let image = region.AllocationBase;
    let mut cursor = image as usize;
    let mut bounds = None;
    while unsafe { VirtualQuery(cursor as *const _, &mut region, size_of_val(&region)) } != 0
        && region.AllocationBase == image
    {
        let base = region.BaseAddress as usize;
        let end = base.checked_add(region.RegionSize)?;
        if end <= cursor {
            break;
        }
        if region.Protect
            & (PAGE_EXECUTE | PAGE_EXECUTE_READ | PAGE_EXECUTE_READWRITE | PAGE_EXECUTE_WRITECOPY)
            != 0
        {
            let start = bounds
                .filter(|&(_, hi)| hi == base)
                .map_or(base, |(lo, _)| lo);
            bounds = Some((start, end));
        } else if cursor > pc {
            break;
        }
        cursor = end;
    }
    bounds.filter(|&(lo, hi)| (lo..hi).contains(&pc))
}
pub(crate) fn install() -> io::Result<()> {
    if unsafe { AddVectoredExceptionHandler(1, Some(exception)) }.is_null() {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

unsafe extern "system" fn exception(info: *mut EXCEPTION_POINTERS) -> i32 {
    let info = unsafe { &*(*info).ExceptionRecord };
    let code = info.ExceptionCode;
    if matches!(
        code,
        EXCEPTION_ACCESS_VIOLATION
            | EXCEPTION_IN_PAGE_ERROR
            | EXCEPTION_ILLEGAL_INSTRUCTION
            | EXCEPTION_STACK_OVERFLOW
            | EXCEPTION_INT_DIVIDE_BY_ZERO
    ) {
        let pc = info.ExceptionAddress as usize;
        let address = if info.NumberParameters >= 2 {
            info.ExceptionInformation[1]
        } else {
            pc
        };
        super::record(pc, address, code as u32 as usize);
    }
    EXCEPTION_CONTINUE_SEARCH
}
