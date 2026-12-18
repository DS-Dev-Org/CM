// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! 在实际运行编译的进程中取值。不可用时交回构建工具自行调度。
use serde_json::{Value, json};
use std::{io, num::NonZeroUsize, process::Command, sync::OnceLock};

pub(super) struct Capacity(io::Result<NonZeroUsize>);

pub(super) fn current() -> &'static Capacity {
    static LOCAL: OnceLock<Capacity> = OnceLock::new();
    LOCAL.get_or_init(|| Capacity(std::thread::available_parallelism()))
}

impl Capacity {
    pub(super) fn count(&self) -> Option<NonZeroUsize> {
        self.0.as_ref().ok().copied()
    }

    pub(super) fn configure(&self, command: &mut Command) {
        match &self.0 {
            Ok(n) => {
                command.env("CARGO_BUILD_JOBS", n.to_string());
            }
            Err(_) => {
                command.env_remove("CARGO_BUILD_JOBS");
            }
        }
    }

    pub(super) fn record(&self, row: &mut Value) {
        let count = self.count().map(|n| n.get());
        row["cpu_source"] = json!("std::thread::available_parallelism");
        row["logical_cpu"] = json!(count);
        row["cargo_build_jobs"] = json!(count);
        row["cpu_error"] = json!(self.0.as_ref().err().map(|e| format!("{:?}", e.kind())));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probe_controls_cargo_and_mbx_with_no_extra_cap_or_fallback_value() {
        for n in [1, 4, 6, 12, 0] {
            let probe =
                Capacity(NonZeroUsize::new(n).ok_or_else(|| io::ErrorKind::Unsupported.into()));
            let mut row = json!({});
            probe.record(&mut row);
            for tool in ["cargo", "mbx"] {
                let mut cmd = Command::new(tool);
                cmd.env("CARGO_BUILD_JOBS", "99")
                    .env("CARGO_MAKEFLAGS", "--jobserver-auth=3,4");
                probe.configure(&mut cmd);
                let value = |name: &str| {
                    cmd.get_envs()
                        .find(|(key, _)| *key == name)
                        .and_then(|(_, value)| value)
                        .and_then(|v| v.to_str())
                };
                assert_eq!(value("CARGO_MAKEFLAGS"), Some("--jobserver-auth=3,4"));
                assert_eq!(
                    value("CARGO_BUILD_JOBS"),
                    NonZeroUsize::new(n).map(|v| v.to_string()).as_deref()
                );
            }
            assert_eq!(row["logical_cpu"], json!(NonZeroUsize::new(n)));
            assert_eq!(row["logical_cpu"], row["cargo_build_jobs"]);
            assert_eq!(row["cpu_error"].is_null(), n != 0);
            if n == 0 {
                assert_eq!(row["cpu_error"], "Unsupported");
            }
        }
    }
}
