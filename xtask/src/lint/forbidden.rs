// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

use std::path::Path;
use syn::Meta;
use syn::Token;
use syn::punctuated::Punctuated;
use syn::visit::Visit;

const RULES: &[(&str, &str, &str)] = &[
    (
        "include_str!(env!(",
        "Host 身份由调用方在运行时注入",
        "m0-02",
    ),
    ("CM_NATIVE_TRACE", "使用正式的诊断或跟踪接口", "m0-02"),
    ("advanced_hook", "旧钩子已退出支持范围", "m0-02"),
    ("base.base", "ABI 表使用带 struct_size 的平铺结构", "m1-01"),
    ("/proc/self/fd", "目录枚举必须使用已打开的目录句柄", "m1-02"),
];

pub(super) fn check(file: &Path, contents: &str, issues: &mut Vec<String>) {
    for (index, line) in contents.lines().enumerate() {
        for &(pattern, reason, change) in RULES {
            if line.contains(pattern)
                && !(pattern == "/proc/self/fd"
                    && file == Path::new("crates/cm-runtime/src/loader/dl/linux.rs"))
            {
                issues.push(format!(
                    "{}:{}: {pattern} 从 {change} 起禁用。{reason}",
                    file.display(),
                    index + 1
                ));
            }
        }
    }
    if file.file_name().is_some_and(|name| name == "security.rs") {
        match syn::parse_file(contents) {
            Ok(tree) => {
                let mut visitor = SecurityAttributes::default();
                visitor.visit_file(&tree);
                if visitor.ignored {
                    issues.push(format!(
                        "{}: 安全回归测试禁止使用 #[ignore]",
                        file.display()
                    ));
                }
            }
            Err(error) => issues.push(format!("{}: 无法解析安全回归测试 {error}", file.display())),
        }
    }
}

#[derive(Default)]
struct SecurityAttributes {
    ignored: bool,
}

fn applies_ignore(meta: &Meta) -> bool {
    if meta.path().is_ident("ignore") {
        return true;
    }
    let Meta::List(list) = meta else { return false };
    list.path.is_ident("cfg_attr")
        && list
            .parse_args_with(Punctuated::<Meta, Token![,]>::parse_terminated)
            .is_ok_and(|parts| parts.iter().skip(1).any(applies_ignore))
}

impl<'ast> Visit<'ast> for SecurityAttributes {
    fn visit_attribute(&mut self, attr: &'ast syn::Attribute) {
        self.ignored |= applies_ignore(&attr.meta);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_file_line_and_reason() {
        let mut issues = Vec::new();
        check(Path::new("test.rs"), "\nCM_NATIVE_TRACE\n", &mut issues);
        assert_eq!(issues.len(), 1);
        assert!(issues[0].starts_with("test.rs:2:"));
        assert!(issues[0].contains("使用正式的诊断或跟踪接口"));
    }

    #[test]
    fn only_linux_loader_may_use_the_memfd_path() {
        let mut issues = Vec::new();
        check(
            Path::new("crates/cm-runtime/src/loader/dl/linux.rs"),
            "/proc/self/fd/7",
            &mut issues,
        );
        assert!(issues.is_empty());
        check(
            Path::new("crates/cm-runtime/src/fs/sys/linux.rs"),
            "/proc/self/fd/7",
            &mut issues,
        );
        assert_eq!(issues.len(), 1);
    }

    #[test]
    fn security_regressions_cannot_be_ignored_with_any_attribute_spelling() {
        let file = Path::new("crates/cm-runtime/src/loader/security.rs");
        for attribute in [
            "#[ignore]",
            "#[ ignore = \"later\" ]",
            "#[cfg_attr(unix,\n ignore)]",
        ] {
            let code = format!("{attribute}\n#[test]\nfn archive() {{}}");
            let mut issues = Vec::new();
            check(file, &code, &mut issues);
            assert_eq!(issues.len(), 1, "{attribute}");
        }
        let mut issues = Vec::new();
        check(file, "// #[ignore]\n#[test]\nfn archive() {}", &mut issues);
        assert!(issues.is_empty());
    }
}
