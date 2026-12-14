// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

use std::{
    io,
    os::fd::AsRawFd,
    ptr,
    sync::atomic::{AtomicPtr, Ordering},
};

pub(crate) fn map(file: &std::fs::File, len: usize) -> io::Result<*mut u8> {
    let p = unsafe {
        libc::mmap(
            ptr::null_mut(),
            len,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_SHARED,
            file.as_raw_fd(),
            0,
        )
    };
    if p == libc::MAP_FAILED {
        return Err(io::Error::last_os_error());
    }
    Ok(p.cast())
}
pub(crate) unsafe fn unmap(p: *mut u8, len: usize) {
    unsafe {
        libc::munmap(p.cast(), len);
    }
}
pub(crate) fn code_range(pc: usize) -> Option<(usize, usize)> {
    let maps = std::fs::read_to_string("/proc/self/maps").ok()?;
    maps.lines().find_map(|row| {
        let mut fields = row.split_whitespace();
        let (lo, hi) = fields.next()?.split_once('-')?;
        if !fields.next()?.contains('x') {
            return None;
        }
        let start = usize::from_str_radix(lo, 16).ok()?;
        let end = usize::from_str_radix(hi, 16).ok()?;
        (start..end).contains(&pc).then_some((start, end))
    })
}

const SIGNALS: [i32; 5] = [
    libc::SIGSEGV,
    libc::SIGBUS,
    libc::SIGILL,
    libc::SIGFPE,
    libc::SIGABRT,
];
static PREVIOUS: [AtomicPtr<libc::sigaction>; 32] = [const { AtomicPtr::new(ptr::null_mut()) }; 32];

pub(crate) fn install() -> io::Result<()> {
    for sig in SIGNALS {
        unsafe {
            let mut previous = Box::new(std::mem::zeroed::<libc::sigaction>());
            if libc::sigaction(sig, ptr::null(), previous.as_mut()) != 0 {
                return Err(io::Error::last_os_error());
            }
            let mut action = std::mem::zeroed::<libc::sigaction>();
            action.sa_sigaction = signal as *const () as usize;
            action.sa_flags = libc::SA_SIGINFO | libc::SA_ONSTACK;
            action.sa_mask = previous.sa_mask;
            PREVIOUS[sig as usize].store(Box::into_raw(previous), Ordering::Release);
            if libc::sigaction(sig, &action, ptr::null_mut()) != 0 {
                return Err(io::Error::last_os_error());
            }
        }
    }
    Ok(())
}

unsafe extern "C" fn signal(sig: i32, info: *mut libc::siginfo_t, context: *mut libc::c_void) {
    unsafe {
        let ctx = &*context.cast::<libc::ucontext_t>();
        #[cfg(target_arch = "x86_64")]
        let pc = ctx.uc_mcontext.gregs[libc::REG_RIP as usize] as usize;
        #[cfg(target_arch = "aarch64")]
        let pc = ctx.uc_mcontext.pc as usize;
        super::record(pc, (*info).si_addr() as usize, sig as usize);
        // 只为上述五个信号安装。原处理器在安装之前发布，进程存活期间不释放。
        let previous = &*PREVIOUS.get_unchecked(sig as usize).load(Ordering::Acquire);
        let handler = previous.sa_sigaction;
        if handler == libc::SIG_DFL {
            libc::sigaction(sig, previous, ptr::null_mut());
            libc::raise(sig);
        } else if handler != libc::SIG_IGN {
            if previous.sa_flags & libc::SA_SIGINFO != 0 {
                let chain: unsafe extern "C" fn(i32, *mut libc::siginfo_t, *mut libc::c_void) =
                    std::mem::transmute(handler);
                chain(sig, info, context);
            } else {
                let chain: unsafe extern "C" fn(i32) = std::mem::transmute(handler);
                chain(sig);
            }
        }
    }
}
