// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

use std::error::Error;
use std::fs;

fn main() -> Result<(), Box<dyn Error>> {
    let path = "../../upstream.toml";
    println!("cargo:rerun-if-changed={path}");
    let pin: toml::Table = toml::from_str(&fs::read_to_string(path)?)?;
    let version = pin
        .get("tag")
        .and_then(toml::Value::as_str)
        .and_then(|tag| tag.strip_prefix("rust-v"))
        .ok_or("missing Codex release tag in upstream.toml")?;
    println!("cargo:rustc-env=CM_UPSTREAM_VERSION={version}");
    Ok(())
}
