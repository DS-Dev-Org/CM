// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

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

pub(super) unsafe fn instruction(context: *mut libc::c_void) -> usize {
    let ctx = unsafe { &*context.cast::<libc::ucontext_t>() };
    #[cfg(target_arch = "x86_64")]
    return ctx.uc_mcontext.gregs[libc::REG_RIP as usize] as usize;
    #[cfg(target_arch = "aarch64")]
    return ctx.uc_mcontext.pc as usize;
}
