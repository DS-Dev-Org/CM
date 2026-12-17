// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

use std::{io, ptr};

unsafe extern "C" {
    fn getsegmentdata(
        header: *const libc::c_void,
        name: *const libc::c_char,
        size: *mut libc::c_ulong,
    ) -> *const u8;
}

// 在装载时查询 dyld，不在信号处理器里遍历镜像或访问文件。
pub(crate) fn code_range(pc: usize) -> Option<(usize, usize)> {
    let mut info: libc::Dl_info = unsafe { std::mem::zeroed() };
    if unsafe { libc::dladdr(pc as *const _, &mut info) } == 0 || info.dli_fbase.is_null() {
        return None;
    }
    let mut size = 0;
    let start = unsafe { getsegmentdata(info.dli_fbase, c"__TEXT".as_ptr(), &mut size) } as usize;
    let end = start.checked_add(size as usize)?;
    (start != 0 && (start..end).contains(&pc)).then_some((start, end))
}

pub(super) unsafe fn instruction(context: *mut libc::c_void) -> usize {
    // Darwin 把寄存器上下文作为指针传入，而非内嵌结构。
    let ctx = unsafe { &*context.cast::<libc::ucontext_t>() };
    let Some(state) = (unsafe { ctx.uc_mcontext.as_ref() }) else {
        return 0;
    };
    #[cfg(target_arch = "aarch64")]
    return state.__ss.__pc as usize;
    #[cfg(target_arch = "x86_64")]
    return state.__ss.__rip as usize;
}

struct AlternateStack(Box<[u8]>);

impl AlternateStack {
    fn install() -> io::Result<Option<Self>> {
        let mut previous = unsafe { std::mem::zeroed::<libc::stack_t>() };
        if unsafe { libc::sigaltstack(ptr::null(), &mut previous) } != 0 {
            return Err(io::Error::last_os_error());
        }
        // Rust 创建的线程通常已经有栈溢出处理器，保留宿主注册的备用栈。
        if previous.ss_flags & libc::SS_DISABLE == 0 {
            return Ok(None);
        }
        let mut bytes = vec![0; libc::SIGSTKSZ].into_boxed_slice();
        let stack = libc::stack_t {
            ss_sp: bytes.as_mut_ptr().cast(),
            ss_size: bytes.len(),
            ss_flags: 0,
        };
        if unsafe { libc::sigaltstack(&stack, ptr::null_mut()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Some(Self(bytes)))
    }
}

impl Drop for AlternateStack {
    fn drop(&mut self) {
        let mut stack = unsafe { std::mem::zeroed::<libc::stack_t>() };
        if unsafe { libc::sigaltstack(ptr::null(), &mut stack) } == 0 {
            if stack.ss_sp != self.0.as_mut_ptr().cast() {
                return;
            }
            stack.ss_flags = libc::SS_DISABLE;
            if unsafe { libc::sigaltstack(&stack, ptr::null_mut()) } == 0 {
                return;
            }
        }
        // 注销失败时系统仍可能引用这块内存。
        Box::leak(std::mem::take(&mut self.0));
    }
}

thread_local! {
    static STACK: Option<AlternateStack> = AlternateStack::install().expect("CM signal stack");
}

pub(super) fn prepare_thread() {
    STACK.with(|_| {});
}

#[cfg(test)]
#[test]
fn workers_have_an_alternate_signal_stack() {
    std::thread::spawn(|| {
        prepare_thread();
        let mut s = unsafe { std::mem::zeroed::<libc::stack_t>() };
        assert_eq!(unsafe { libc::sigaltstack(ptr::null(), &mut s) }, 0);
        assert_eq!(s.ss_flags & libc::SS_DISABLE, 0);
        assert!(!s.ss_sp.is_null());
        assert!(s.ss_size >= libc::MINSIGSTKSZ);
    })
    .join()
    .unwrap();
}
