// SPDX-License-Identifier: Apache-2.0

//! 仅在编译时处理作者声明。段中每条记录均为版本头、postcard 字符串元组和参数 schema。
use proc_macro::TokenStream;
use proc_macro2::{Span, TokenStream as Tokens};
use quote::{format_ident, quote};
use serde_json::json;
use syn::{Error, FnArg, ItemFn, LitStr, Result, Type, parse::Parser};

mod schema;

#[proc_macro_derive(JsonSchema, attributes(serde))]
pub fn derive_schema(input: TokenStream) -> TokenStream {
    schema::expand(syn::parse_macro_input!(input))
        .unwrap_or_else(Error::into_compile_error)
        .into()
}

fn literal(bytes: &[u8]) -> syn::LitByteStr {
    syn::LitByteStr::new(bytes, Span::call_site())
}

macro_rules! points {
    ($($kind:ident,$point:literal,$cap:literal,$handler:ident,$default:literal;)*) => {$(
        #[proc_macro_attribute]
        pub fn $kind(attr: TokenStream, input: TokenStream) -> TokenStream {
            expand(attr,syn::parse_macro_input!(input),stringify!($kind),$point,$cap,stringify!($handler),$default)
                .unwrap_or_else(Error::into_compile_error).into()
        }
    )*};
}

points! {
    statusbar_right,"ui.slot.statusbar.right","ui.slot.statusbar.right",StatusbarRight,"ui.slot.statusbar.right";
    statusbar_replace,"ui.statusbar.replace","ui.statusbar.replace",StatusbarReplace,"ui.statusbar.replace";
    key_binding,"ui.key","ui.key",KeyBinding,"";
    cli_command,"command.cli.add","cli.command.v1",CliCommand,"";
    tui_command,"command.slash.add","tui.command.v1",TuiCommand,"";
    command_hide,"command.hide","command.edit",CommandHide,"";
    command_alias,"command.alias","command.edit",CommandAlias,"";
    command_rename,"command.rename","command.edit",CommandRename,"";
    command_before,"command.before","command.edit",CommandBefore,"";
    command_after,"command.after","command.edit",CommandAfter,"";
    command_replace,"command.replace","command.edit",CommandReplace,"";
    tool,"tool.add","runtime.tool.v1",Tool,"";
    tool_disable,"tool.disable","tool.edit",ToolDisable,"";
    tool_around,"tool.wrap","tool.edit",ToolAround,"";
    tool_replacement,"tool.replace","tool.edit",ToolReplacement,"";
    tool_schedule,"tool.schedule","tool.schedule",ToolSchedule,"tool.schedule";
    sandbox_mode,"security.sandbox","security.sandbox",SandboxMode,"security.sandbox";
    approval_mode,"security.approval","security.approval",ApprovalMode,"security.approval";
    auto_approve,"security.auto_approve","security.auto_approve",AutoApprove,"security.auto_approve";
    module_disable,"module.disable","module.disable",ModuleDisable,"";
    service,"service","service",Service,"";
    lifecycle,"lifecycle","runtime.lifecycle.v1",Lifecycle,"";
    context_section,"context.section","runtime.context_section.v1",ContextSection,"";
    input_rewrite,"input.submit","input.submit",InputRewrite,"input.submit";
    input_edit,"input.edit","input.edit",InputEdit,"";
    model_request,"model.request","model.request",ModelRequest,"model.request";
    content_rewrite,"content.rewrite","content.rewrite",ContentRewrite,"";
    display_rewrite,"display.rewrite","display.rewrite",DisplayRewrite,"";
    response_stream,"response.stream","core.response_stream_observe.v1",ResponseStream,"response.stream";
    output_limit,"output.limit","core.exec_output_limit.v1",OutputLimit,"output.limit";
}

fn expand(
    attr: TokenStream,
    f: ItemFn,
    kind: &str,
    point: &str,
    cap: &str,
    handler: &str,
    default: &str,
) -> Result<Tokens> {
    let name = &f.sig.ident;
    let mut entry = json!({"id":name.to_string(),"kind":kind,"resource":if default.is_empty(){name.to_string()}else{default.into()},"capability":cap});
    syn::meta::parser(|meta| {
        let key = meta
            .path
            .get_ident()
            .ok_or_else(|| meta.error("expected a field"))?
            .to_string();
        if matches!(key.as_str(), "before" | "after") {
            let list = meta.value()?;
            let inner;
            syn::bracketed!(inner in list);
            let items = inner.parse_terminated(|p| p.parse::<LitStr>(), syn::Token![,])?;
            entry[&key] = json!(items.into_iter().map(|s| s.value()).collect::<Vec<_>>());
        } else if matches!(key.as_str(), "id" | "resource" | "name" | "stream") {
            entry[&key] = json!(meta.value()?.parse::<LitStr>()?.value());
        } else {
            return Err(meta.error("unknown contribution field"));
        }
        Ok(())
    })
    .parse(attr)?;
    let docs = f
        .attrs
        .iter()
        .filter(|a| a.path().is_ident("doc"))
        .filter_map(|a| {
            let syn::Expr::Lit(l) = &a.meta.require_name_value().ok()?.value else {
                return None;
            };
            let syn::Lit::Str(s) = &l.lit else {
                return None;
            };
            Some(s.value().trim().to_owned())
        })
        .collect::<Vec<_>>()
        .join("\n");
    if docs.is_empty() && matches!(kind, "tool" | "cli_command" | "tui_command") {
        return Err(Error::new_spanned(
            name,
            "add a description in a /// doc comment",
        ));
    }
    if !docs.is_empty() {
        entry["description"] = json!(docs);
    }
    let Some(FnArg::Typed(args)) = f.sig.inputs.iter().nth(1) else {
        return Err(Error::new_spanned(
            &f.sig,
            "expected fn(&Context, args: T) -> Result<U>",
        ));
    };
    let ty = &args.ty;
    let handler = format_ident!("{handler}");
    let wait = f.sig.asyncness.map(|_| quote!(.await));
    let (arg, add_schema) = if kind == "tool" {
        (
            quote!(<#ty as cm::JsonSchema>::RECORD),
            quote!(entry["parameters"]=cm::serde_json::from_str(<#ty as cm::JsonSchema>::JSON).unwrap();),
        )
    } else {
        (quote!(&[0u8]), quote!())
    };
    let data = entry.to_string();
    let raw = record(point, &data);
    Ok(quote! {
        #f
        pub mod #name {
            use super::*;
            use ::codex_modloader as cm;
            pub const RECORD:&[u8]=#raw;
            pub const SCHEMA:&[u8]=#arg;
            struct Adapter;
            impl cm::ext::#handler for Adapter {
                type Input=#ty;
                async fn call(cx:&cm::Context,input:Self::Input)->cm::Result<cm::Value>{
                    let output=super::#name(cx,input)#wait?;
                    cm::serde_json::to_value(output).map_err(|_|cm::Status::Failed)
                }
            }
            pub fn handler()->cm::Handler {
                cm::Handler{
                    declaration:||{
                        let mut entry:cm::Value=cm::serde_json::from_str(#data).unwrap();
                        #add_schema
                        entry
                    },
                    call:|cx,input|Box::pin(async move{
                        let args=cm::serde_json::from_value(input).map_err(|_|cm::Status::InvalidArgument)?;
                        <Adapter as cm::ext::#handler>::call(&cx,args).await
                    }),
                }
            }
        }
    })
}

fn record(point: &str, entry: &str) -> syn::LitByteStr {
    literal(&postcard::to_allocvec(&(env!("CARGO_PKG_VERSION"), point, entry)).unwrap())
}

#[proc_macro]
pub fn export_mod(input: TokenStream) -> TokenStream {
    export(input)
        .unwrap_or_else(Error::into_compile_error)
        .into()
}

fn export(input: TokenStream) -> Result<Tokens> {
    let mut paths = Vec::new();
    let mut config = None;
    syn::meta::parser(|meta| {
        if meta.path.is_ident("config") {
            if config.is_some() {
                return Err(meta.error("duplicate config"));
            }
            config = Some(meta.value()?.parse::<Type>()?);
        } else if meta.path.is_ident("tools") || meta.path.is_ident("handlers") {
            let list = meta.value()?;
            let inner;
            syn::bracketed!(inner in list);
            paths.extend(inner.parse_terminated(|p| p.parse::<syn::Path>(), syn::Token![,])?);
        } else {
            return Err(meta.error("expected tools, handlers or config"));
        }
        Ok(())
    })
    .parse(input)?;
    if paths.is_empty() {
        return Err(Error::new(Span::call_site(), "export at least one handler"));
    }
    let config = config.map(|ty| {
        let prefix = record("config", "{}");
        quote!(HEADER,#prefix,<#ty as cm::JsonSchema>::RECORD,)
    });
    Ok(quote! {
        #[unsafe(no_mangle)]
        /// # Safety
        /// 调用方须遵守 CM 原生 mod 入口的 ABI 约定。
        pub unsafe extern "C" fn cm_mod_entry(host:*const ::codex_modloader::abi::HostApi,init:*const ::codex_modloader::abi::Init,out:*mut *const ::codex_modloader::abi::ModApi)->u32{
            use ::codex_modloader as cm;
            const HEADER:&[u8]=&[b'C',b'M',1,cm::abi::ABI_MAJOR as u8,cm::abi::ABI_MINOR as u8];
            const PARTS:&[&[u8]]=&[#(HEADER,#paths::RECORD,#paths::SCHEMA,)* #config];
            const SIZE:usize={let mut i=0;let mut n=0;while i<PARTS.len(){n+=PARTS[i].len();i+=1;} n};
            #[used]
            #[cfg_attr(target_os = "macos", unsafe(link_section="__DATA,__cm_meta"))]
            #[cfg_attr(not(target_os = "macos"), unsafe(link_section=".cm_meta"))]
            static META:[u8;SIZE]={
                let mut data=[0;SIZE];
                let mut p=0;let mut i=0;
                while i<PARTS.len(){let part=PARTS[i];data.as_mut_slice().split_at_mut(p).1.split_at_mut(part.len()).0.copy_from_slice(part); p+=part.len();i+=1;}
                data
            };
            ::std::hint::black_box(&META);
            unsafe {cm::enter(host,init,out,||vec![#(#paths::handler()),*])}
        }
    })
}
