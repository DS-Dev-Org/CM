// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! 在应用全部写入授权、展开项目路径后，收紧本次实际启动使用的文件系统策略。
use cm_cli::runtime::ext::security::ProtectedPaths;
use codex_protocol::models::PermissionProfile;
use codex_protocol::permissions::{
    FileSystemAccessMode, FileSystemPath, FileSystemSandboxEntry, FileSystemSandboxKind,
    FileSystemSandboxPolicy, FileSystemSpecialPath, NetworkSandboxPolicy,
};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

static HOME: OnceLock<PathBuf> = OnceLock::new();

pub fn bind_home(codex_home: &Path) {
    HOME.get_or_init(|| codex_home.join("cm"));
}

fn restrict(
    mut policy: FileSystemSandboxPolicy,
    home: &Path,
    cwd: &Path,
    path: impl Fn(&Path) -> io::Result<FileSystemPath>,
) -> io::Result<FileSystemSandboxPolicy> {
    let protected = ProtectedPaths::new(home, &std::env::current_exe()?)?;
    if policy.kind == FileSystemSandboxKind::Unrestricted {
        policy = FileSystemSandboxPolicy::restricted(vec![FileSystemSandboxEntry::new(
            FileSystemPath::Special {
                value: FileSystemSpecialPath::Root,
            },
            FileSystemAccessMode::Write,
        )]);
    }
    // 移除直接授权后再计算保护范围。重复的只读规则会让 Windows 沙箱
    // 给原本就受父目录保护的 CM 私有目录额外写入 ACL。
    let entries = std::mem::take(&mut policy.entries);
    for entry in entries {
        if entry.access.can_write() {
            let dir = match &entry.path {
                FileSystemPath::Path { path } => Some(path.to_abs_path()?.as_path().to_owned()),
                FileSystemPath::Special {
                    value: FileSystemSpecialPath::Tmpdir,
                } => Some(std::env::temp_dir()),
                FileSystemPath::Special {
                    value: FileSystemSpecialPath::SlashTmp,
                } => Some(PathBuf::from("/tmp")),
                _ => None,
            };
            if let Some(dir) = dir
                && dir.is_absolute()
                && protected.contains(&dir)?
            {
                continue;
            }
        }
        policy.entries.push(entry);
    }
    // 当外层工作区仍可写时，给每个被覆盖的运行时目录单独设只读。
    for root in protected.roots() {
        if policy.can_write_local_path_with_cwd(root, cwd) {
            policy.entries.push(FileSystemSandboxEntry::new(
                path(root)?,
                FileSystemAccessMode::Read,
            ));
        }
    }
    Ok(policy)
}

pub fn protect(
    profile: PermissionProfile,
    cwd: &Path,
    path: impl Fn(&Path) -> io::Result<FileSystemPath>,
) -> PermissionProfile {
    let Some(home) = HOME.get() else {
        return profile;
    };
    if !matches!(profile, PermissionProfile::Managed { .. }) {
        return profile;
    }
    let (policy, network) = profile.to_runtime_permissions();
    match restrict(policy, home, cwd, path) {
        Ok(policy) => PermissionProfile::from_runtime_permissions(&policy, network),
        Err(err) => {
            eprintln!("CM: cannot verify sandbox paths ({err}). Denying filesystem access.");
            PermissionProfile::from_runtime_permissions(
                &FileSystemSandboxPolicy::restricted(Vec::new()),
                NetworkSandboxPolicy::Restricted,
            )
        }
    }
}
