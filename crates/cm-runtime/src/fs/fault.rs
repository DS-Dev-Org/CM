// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Checkpoint {
    GenerationWritten,
    BeforeDescriptorRename,
    DescriptorRenamed,
}

#[cfg(any(test, feature = "fault-injection"))]
use std::cell::Cell;

#[cfg(any(test, feature = "fault-injection"))]
#[derive(Clone, Copy)]
enum Fault {
    Rename(usize),
    Profile(Checkpoint),
    #[cfg(feature = "fault-injection")]
    Copy(std::io::ErrorKind),
    #[cfg(feature = "fault-injection")]
    Count,
}

#[cfg(any(test, feature = "fault-injection"))]
thread_local! { static FAULT: Cell<Option<Fault>> = const { Cell::new(None) }; }

#[cfg(any(test, feature = "fault-injection"))]
fn with_fault<T>(fault: Fault, operation: impl FnOnce() -> T) -> T {
    struct Restore(Option<Fault>);

    impl Drop for Restore {
        fn drop(&mut self) {
            FAULT.set(self.0);
        }
    }

    let _restore = Restore(FAULT.replace(Some(fault)));
    operation()
}

/// 在当前线程的操作中，令第 `ordinal` 次原子重命名在提交前失败。
#[cfg(any(test, feature = "fault-injection"))]
pub fn fail_before_rename<T>(ordinal: std::num::NonZeroUsize, operation: impl FnOnce() -> T) -> T {
    with_fault(Fault::Rename(ordinal.get()), operation)
}

#[cfg(feature = "fault-injection")]
pub fn fail_switch<T>(committed: bool, operation: impl FnOnce() -> T) -> T {
    with_fault(
        Fault::Profile(if committed {
            Checkpoint::DescriptorRenamed
        } else {
            Checkpoint::BeforeDescriptorRename
        }),
        operation,
    )
}

#[cfg(feature = "fault-injection")]
pub fn fail_copy<T>(kind: std::io::ErrorKind, operation: impl FnOnce() -> T) -> T {
    with_fault(Fault::Copy(kind), operation)
}

#[cfg(feature = "fault-injection")]
pub(crate) fn before_copy() -> Result<(), String> {
    if let Some(Fault::Copy(kind)) = FAULT.get() {
        return Err(std::io::Error::from(kind).to_string());
    }
    Ok(())
}

#[cfg(feature = "fault-injection")]
thread_local! { static HASHES: Cell<usize> = const { Cell::new(0) }; }

#[cfg(feature = "fault-injection")]
pub fn count_package_hashes<T>(operation: impl FnOnce() -> T) -> (T, usize) {
    HASHES.set(0);
    let value = with_fault(Fault::Count, operation);
    (value, HASHES.get())
}

#[cfg(feature = "fault-injection")]
pub(crate) fn hashed(path: &std::path::Path) {
    if matches!(FAULT.get(), Some(Fault::Count))
        && path.ancestors().any(|p| {
            p.file_name()
                .is_some_and(|n| n == "store" || n == "package")
        })
    {
        HASHES.set(HASHES.get() + 1);
    }
}

#[cfg(test)]
pub(crate) fn at_profile_checkpoint<T>(point: Checkpoint, operation: impl FnOnce() -> T) -> T {
    with_fault(Fault::Profile(point), operation)
}

pub(super) fn before_rename() -> Result<(), String> {
    #[cfg(any(test, feature = "fault-injection"))]
    if let Some(Fault::Rename(remaining)) = FAULT.get() {
        if remaining == 1 {
            FAULT.set(None);
            return Err("injected pre-rename failure".into());
        }
        FAULT.set(Some(Fault::Rename(remaining - 1)));
    }
    Ok(())
}

pub(crate) fn profile_checkpoint(point: Checkpoint) -> Result<(), String> {
    #[cfg(any(test, feature = "fault-injection"))]
    if matches!(FAULT.get(), Some(Fault::Profile(at)) if at == point) {
        return Err(if point == Checkpoint::DescriptorRenamed {
            "committed: injected post-rename sync failure".into()
        } else {
            "injected pre-commit failure".into()
        });
    }
    let _ = point;
    Ok(())
}
