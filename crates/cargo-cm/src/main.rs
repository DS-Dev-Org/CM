// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

fn main() -> std::process::ExitCode {
    match cargo_cm::run(std::env::args().skip(1).collect()) {
        Ok(0) => std::process::ExitCode::SUCCESS,
        Ok(code) => std::process::exit(code),
        Err(error) => {
            eprintln!("cargo cm: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}
