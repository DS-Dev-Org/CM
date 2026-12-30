// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

use crate::{LoadError, config::Options};
use std::path::Path;

mod launcher;
mod metadata;
pub(crate) mod mod_install;
pub(crate) mod profile;
mod upgrade;

#[cfg(windows)]
pub use launcher::supervise_windows;
pub use metadata::Command as Inspect;
/// 管理命令可显示的 JSON 报告。
pub type Report = serde_json::Value;
pub use mod_install::Command as Change;
#[cfg(feature = "mod-host-prototype")]
pub use profile::WorkerChange;

pub struct OpenOptions<'a> {
    pub home: &'a Path,
    pub config: &'a Options,
}

pub struct Store<'a>(pub(crate) OpenOptions<'a>);

impl<'a> Store<'a> {
    pub fn open(options: OpenOptions<'a>) -> Result<Self, LoadError> {
        if !options.home.is_absolute() || options.home.parent().is_none() {
            return Err(profile::failure(
                "CM home must be an absolute independent directory",
            ));
        }
        profile::validate_environment(options.home)?;
        Ok(Self(options))
    }

    pub fn rollback(&self, generation: &str, restore: Option<&str>) -> Result<Report, LoadError> {
        crate::state::run(
            self.0.home,
            crate::state::Command::Rollback {
                generation,
                restore,
            },
            self.0.config,
        )
    }
}
