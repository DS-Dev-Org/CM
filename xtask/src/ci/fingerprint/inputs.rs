// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! 源码默认纳入。只排除有明确测试条件的外部模块，其他读取边会重新纳入。
use std::path::Path;
use syn::{Expr, Lit, Meta, Token, punctuated::Punctuated, visit::Visit};

use super::relative;

#[derive(Default)]
pub(super) struct Extra {
    pub files: Vec<String>,
    pub vars: Vec<String>,
    pub runtime: Vec<String>,
    pub dynamic: bool,
    tests: Vec<String>,
    implicit: Vec<String>,
    depth: usize,
}

fn needs_test(meta: &Meta) -> bool {
    meta.path().is_ident("test")
        || matches!(meta, Meta::List(list)
        if list.path.is_ident("all") && list.parse_args_with(Punctuated::<Meta, Token![,]>::parse_terminated)
            .is_ok_and(|items| items.iter().any(needs_test)))
}

impl<'ast> Visit<'ast> for Extra {
    fn visit_expr_call(&mut self, node: &'ast syn::ExprCall) {
        if let Expr::Path(path) = &*node.func
            && path
                .path
                .segments
                .last()
                .is_some_and(|s| s.ident == "var" || s.ident == "var_os")
            && let Some(Expr::Lit(syn::ExprLit {
                lit: Lit::Str(key), ..
            })) = node.args.first()
            && matches!(
                key.value().as_str(),
                "ImageVersion" | "ImageOS" | "ImageRelease" | "CM_CONTAINER_DIGEST"
            )
        {
            self.runtime.push(key.value());
        }
        syn::visit::visit_expr_call(self, node);
    }

    fn visit_item_mod(&mut self, node: &'ast syn::ItemMod) {
        if node.content.is_some() {
            self.depth += 1;
            syn::visit::visit_item_mod(self, node);
            self.depth -= 1;
            return;
        }
        let test = self.depth == 0
            && node.attrs.iter().any(|attr| {
                attr.path().is_ident("cfg")
                    && attr.parse_args::<Meta>().is_ok_and(|m| needs_test(&m))
            });
        let mut explicit = false;
        for attr in &node.attrs {
            if attr.path().is_ident("cfg_attr") {
                self.dynamic = true;
            }
            if !attr.path().is_ident("path") {
                continue;
            }
            explicit = true;
            match &attr.meta {
                Meta::NameValue(n) if self.depth == 0 => {
                    if let Expr::Lit(expr) = &n.value
                        && let Lit::Str(path) = &expr.lit
                    {
                        if test {
                            self.tests.push(path.value());
                        } else {
                            self.files.push(path.value());
                        }
                    } else {
                        self.dynamic = true;
                    }
                }
                _ => self.dynamic = true,
            }
        }
        if !explicit && !test {
            self.implicit.push(node.ident.to_string());
        }
    }

    fn visit_macro(&mut self, node: &'ast syn::Macro) {
        let Some(name) = node.path.segments.last() else {
            self.dynamic = true;
            return;
        };
        let list = match name.ident.to_string().as_str() {
            "include" | "include_str" | "include_bytes" => &mut self.files,
            "env" | "option_env" => &mut self.vars,
            // 已核对的标准宏及工作区宏。宏调用的参数也可能包含嵌入表达式。
            "addr_of_mut" | "addr_of" | "anyhow" | "asm" | "assert_eq" | "assert_ne" | "assert"
            | "bracketed" | "bytes" | "cfg" | "compile_error" | "concat" | "debug" | "ensure"
            | "enums" | "eprintln" | "export_mod" | "format_ident" | "format" | "json_schema"
            | "json" | "macro_rules" | "matches" | "offset_of" | "panic" | "parse_macro_input"
            | "parse_quote" | "point" | "points" | "print" | "println" | "prop_assert_eq"
            | "prop_assert" | "proptest" | "quote" | "scalars" | "schema_for" | "stringify"
            | "structs" | "thread_local" | "Token" | "unreachable" | "vec" | "warn"
            | "wire_values" | "write" | "writeln" | "debug_assert" | "debug_assert_eq" | "file"
            | "line" | "column" | "todo" | "unimplemented" | "format_args" | "cfg_if" => {
                let body = node.tokens.to_string();
                if [
                    "include !",
                    "include_str !",
                    "include_bytes !",
                    "env !",
                    "option_env !",
                ]
                .iter()
                .any(|name| body.contains(name))
                {
                    if let Ok(args) =
                        node.parse_body_with(Punctuated::<Expr, Token![,]>::parse_terminated)
                    {
                        for expr in &args {
                            self.visit_expr(expr);
                        }
                    } else {
                        self.dynamic = true;
                    }
                }
                return;
            }
            _ => {
                self.dynamic = true;
                return;
            }
        };
        match node.parse_body::<syn::LitStr>() {
            Ok(s) => list.push(s.value()),
            Err(_) => self.dynamic = true,
        }
    }
}

impl Extra {
    pub(super) fn parse(text: &str) -> Self {
        let mut extra = Self::default();
        match syn::parse_file(text) {
            Ok(syntax) => extra.visit_file(&syntax),
            Err(_) => extra.dynamic = true,
        }
        extra
    }

    pub(super) fn test_files(&self, path: &str) -> impl Iterator<Item = String> {
        let parent = Path::new(path).parent().unwrap();
        self.tests
            .iter()
            .filter_map(move |name| relative(&parent.join(name)))
    }

    pub(super) fn possible_module(&self, path: &str) -> bool {
        self.implicit.iter().any(|name| {
            path.ends_with(&format!("/{name}.rs")) || path.ends_with(&format!("/{name}/mod.rs"))
        })
    }
}
