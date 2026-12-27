// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! 两个独立作者项目没有共同的 Cargo 父进程。只在本次 nextest 的临时目录中协调。
use std::fs::{File, OpenOptions, TryLockError};
use std::io;
use std::path::Path;
use std::time::{Duration, Instant};

pub(super) struct Permit {
    _lock: File,
    pub(super) kind: &'static str,
    pub(super) wait: Duration,
    pub(super) slot: Option<usize>,
}

fn file(root: &Path, name: &str) -> io::Result<File> {
    OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(root.join(name))
}

pub(super) fn acquire(
    root: &Path,
    slots: Option<std::num::NonZeroUsize>,
    compiler: bool,
    builds: bool,
) -> io::Result<Option<Permit>> {
    let start = Instant::now();
    let mut slot = None;
    let (lock, kind) = match (slots, compiler, builds) {
        (Some(n), true, true) => {
            // 只在真正的 rustc 前取得一个名额。外层 Cargo 等待子进程时不占名额。
            let lock = 'available: loop {
                for i in 0..n.get() {
                    let f = file(root, &format!("rustc-{i}.lock"))?;
                    match f.try_lock() {
                        Ok(()) => {
                            slot = Some(i);
                            break 'available f;
                        }
                        Err(TryLockError::WouldBlock) => continue,
                        Err(TryLockError::Error(e)) => return Err(e),
                    }
                }
                std::thread::sleep(Duration::from_millis(10));
            };
            (lock, "slot")
        }
        (None, false, true) => {
            // 无法共享时只串行化可能触发构建的调用。元数据、普通用例不排队。
            let f = file(root, "author-cargo.lock")?;
            f.lock()?;
            (f, "exclusive")
        }
        _ => return Ok(None),
    };
    Ok(Some(Permit {
        _lock: lock,
        kind,
        wait: start.elapsed(),
        slot,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::num::NonZeroUsize;
    use std::sync::Barrier;

    #[test]
    fn two_projects_share_four_slots_and_unrelated_work_does_not_queue() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let jobs = NonZeroUsize::new(4);
        let full = Barrier::new(3);
        let release = Barrier::new(3);
        std::thread::scope(|scope| {
            for _ in 0..2 {
                scope.spawn(|| {
                    let permits: Vec<_> = (0..2)
                        .map(|_| acquire(root, jobs, true, true).unwrap().unwrap())
                        .collect();
                    full.wait();
                    release.wait();
                    drop(permits);
                });
            }
            full.wait();
            let blocked = (0..4).all(|i| {
                matches!(
                    file(root, &format!("rustc-{i}.lock")).unwrap().try_lock(),
                    Err(TryLockError::WouldBlock)
                )
            });
            release.wait();
            assert!(blocked);
        });
        let pending = acquire(root, None, false, true).unwrap().unwrap();
        assert!(matches!(
            file(root, "author-cargo.lock").unwrap().try_lock(),
            Err(TryLockError::WouldBlock)
        ));
        assert!(acquire(root, None, false, false).unwrap().is_none());
        assert!(acquire(root, None, true, true).unwrap().is_none());
        drop(pending);
        assert!(acquire(root, None, false, true).unwrap().is_some());
    }
}
