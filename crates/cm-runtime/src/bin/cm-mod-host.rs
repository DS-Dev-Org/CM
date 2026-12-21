// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

#[path = "cm-mod-host/protocol.rs"]
mod protocol;
use std::io::{self, IsTerminal};
use std::process::ExitCode;

fn main() -> ExitCode {
    if std::env::args_os().len() != 1
        || io::stdin().is_terminal()
        || io::stdout().is_terminal()
        || protocol::serve(io::stdin().lock(), io::stdout().lock()).is_err()
    {
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}
