// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

use std::path::Path;
use std::process::ExitCode;

mod ci;
mod r#gen;
mod lint;
mod upstream;

fn main() -> ExitCode {
    if std::env::var_os("CM_GENERATED_PROJECT_TRACE").is_some()
        || (std::env::var_os("CM_WORKSPACE_TRACE").is_some()
            && std::env::args_os()
                .nth(1)
                .is_some_and(|a| Path::new(&a).file_stem().is_some_and(|s| s == "rustc")))
    {
        return ci::measure_command();
    }
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("xtask 在 workspace 根目录下");
    let args: Vec<_> = std::env::args().skip(1).collect();
    let result = match args.as_slice() {
        [command, flag] if command == "lint" && flag == "--host-ci" => lint::audit_host(root),
        [command] if command == "lint" => lint::run(root),
        [command, args @ ..] if command == "gen" => r#gen::run(root, args),
        [command, args @ ..] if command == "ci" => ci::run(root, args),
        [command, action] if command == "upstream" => upstream::run(root, action),
        _ => Err("用法 cargo xtask <lint|gen|upstream|ci>".into()),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}
