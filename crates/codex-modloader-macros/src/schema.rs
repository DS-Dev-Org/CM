// SPDX-License-Identifier: Apache-2.0

use proc_macro2::TokenStream;
use quote::quote;
use serde_json::{Value, json};
use syn::{Data, DeriveInput, Error, Fields, GenericArgument, PathArguments, Result, Type};

// schemars 不是 const。编译时为宿主配置协议支持的字段生成 schema，不调用作者代码。
fn primitive<T: schemars::JsonSchema>() -> Value {
    let mut s = schemars::SchemaGenerator::default()
        .subschema_for::<T>()
        .to_value();
    s.as_object_mut().unwrap().remove("format");
    s
}

fn field(ty: &Type) -> Result<(Value, bool)> {
    let error = || Error::new_spanned(ty, "expected a CM scalar, Option<T> or Vec<T>");
    let Type::Path(p) = ty else {
        return Err(error());
    };
    let last = p.path.segments.last().ok_or_else(error)?;
    macro_rules! scalars {
        ($($t:ty),*) => {match last.ident.to_string().as_str() {
            $(stringify!($t)=>primitive::<$t>(),)*
            "Option"|"Vec"=>{
                let PathArguments::AngleBracketed(args)=&last.arguments else{return Err(error())};
                let Some(GenericArgument::Type(inner))=args.args.first() else{return Err(error())};
                let (schema,optional)=field(inner)?;
                if optional{return Err(error());}
                if last.ident=="Option"{return Ok((schema,true))}
                json!({"type":"array","items":schema})
            }
            _=>return Err(error()),
        }};
    }
    Ok((
        scalars!(
            String, bool, u8, u16, u32, u64, usize, i8, i16, i32, i64, isize, f32, f64
        ),
        false,
    ))
}

fn schema(input: &DeriveInput) -> Result<Value> {
    let Data::Struct(data) = &input.data else {
        return Err(Error::new_spanned(input, "expected a struct"));
    };
    let Fields::Named(fields) = &data.fields else {
        return Err(Error::new_spanned(input, "expected named fields"));
    };
    let mut default = false;
    for attr in input.attrs.iter().filter(|a| a.path().is_ident("serde")) {
        attr.parse_nested_meta(|m| {
            if m.path.is_ident("crate") {
                m.value()?.parse::<syn::LitStr>()?;
            } else if m.path.is_ident("default") {
                default = true;
            } else if !m.path.is_ident("deny_unknown_fields") {
                return Err(m.error("unsupported CM schema attribute"));
            }
            Ok(())
        })?;
    }
    let mut properties = json!({});
    let mut required = Vec::new();
    for f in &fields.named {
        let mut name = f
            .ident
            .as_ref()
            .unwrap()
            .to_string()
            .trim_start_matches("r#")
            .to_owned();
        let (value, optional) = field(&f.ty)?;
        let mut needed = !default && !optional;
        for attr in f.attrs.iter().filter(|a| a.path().is_ident("serde")) {
            attr.parse_nested_meta(|m| {
                if m.path.is_ident("rename") {
                    name = m.value()?.parse::<syn::LitStr>()?.value();
                } else if m.path.is_ident("default") {
                    needed = false;
                    if m.input.peek(syn::Token![=]) {
                        m.value()?.parse::<syn::LitStr>()?;
                    }
                } else {
                    return Err(m.error("unsupported CM field attribute"));
                }
                Ok(())
            })?;
        }
        if properties.get(&name).is_some() {
            return Err(Error::new_spanned(f, "duplicate field"));
        }
        properties[&name] = value;
        if needed {
            required.push(name)
        }
    }
    Ok(schemars::json_schema!({"type":"object","properties":properties,"required":required,"additionalProperties":false}).to_value())
}

pub fn expand(input: DeriveInput) -> Result<TokenStream> {
    let name = &input.ident;
    let json = schema(&input)?.to_string();
    let bytes = super::literal(&postcard::to_allocvec(&json).unwrap());
    Ok(quote! {
        impl ::codex_modloader::JsonSchema for #name {
            const JSON:&'static str=#json;
            const RECORD:&'static [u8]=#bytes;
        }
    })
}

#[test]
fn schema_uses_rust_types_and_serde_names() {
    let s=schema(&syn::parse_quote!{struct Settings { #[serde(rename="count")] limit:u32, names:Option<Vec<String>> }}).unwrap();
    assert_eq!(s["required"], json!(["count"]));
    assert_eq!(s["properties"]["count"]["minimum"], 0);
    assert_eq!(s["properties"]["names"]["items"]["type"], "string");
    assert!(schema(&syn::parse_quote! {struct Args {x:Unsupported}}).is_err());
}
