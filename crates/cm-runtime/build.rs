// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

fn main() {
    // 无原生输入时也显式声明依赖，避免 Cargo 默认扫描整个包。
    println!("cargo:rerun-if-changed=build.rs");
    #[cfg(windows)]
    {
        if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
            return;
        }
        let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let source = manifest.join("native/windows-loader.c");
        println!("cargo:rerun-if-changed={}", source.display());
        println!(
            "cargo:rerun-if-changed={}",
            source.with_extension("h").display()
        );
        cc::Build::new()
            .file(source)
            .flag("/utf-8")
            .flag("/std:c11")
            .warnings_into_errors(true)
            .compile("cm_windows_loader");
        println!("cargo:rustc-link-lib=bcrypt");
    }
}
