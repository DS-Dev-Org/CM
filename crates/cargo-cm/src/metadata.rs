// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

use super::Result;
use cm_runtime::{author, ext};
use object::{Object, ObjectSection};
use serde_json::Value;

#[derive(Default)]
pub(super) struct Metadata {
    pub contributions: Vec<Value>,
    pub config: Option<Value>,
}

pub(super) fn read(bytes: &[u8]) -> Result<Metadata> {
    let file = object::File::parse(bytes)?;
    let macho = file.format() == object::BinaryFormat::MachO;
    let mut sections = file.sections().filter(|s| {
        if macho {
            s.segment_name() == Ok(Some("__DATA")) && s.name() == Ok("__cm_meta")
        } else {
            s.name() == Ok(".cm_meta")
        }
    });
    let section = sections
        .next()
        .ok_or("missing .cm_meta, use codex_modloader::export_mod!")?;
    if sections.next().is_some() {
        return Err("duplicate .cm_meta".into());
    }
    let entry: &[u8] = if macho {
        b"_cm_mod_entry"
    } else {
        b"cm_mod_entry"
    };
    if !file.exports()?.iter().any(|e| e.name() == entry) {
        return Err("missing cm_mod_entry export".into());
    }
    decode(section.data()?)
}

fn decode(mut bytes: &[u8]) -> Result<Metadata> {
    let mut result = Metadata::default();
    if bytes.len() > 128 * 1024 {
        return Err(".cm_meta exceeds limit".into());
    }
    while bytes.first().is_some_and(|b| *b != 0) {
        let Some((&[b'C', b'M', 1, major, minor], rest)) = bytes.split_at_checked(5) else {
            return Err(
                "unsupported .cm_meta version, update the SDK and cargo-cm together".into(),
            );
        };
        if u32::from(major) != author::ABI_MAJOR || u32::from(minor) != author::ABI_MINOR {
            return Err("incompatible .cm_meta ABI".into());
        }
        let ((sdk, point, raw, schema), remaining) =
            postcard::take_from_bytes::<(&str, &str, &str, &str)>(rest)
                .map_err(|_| "invalid .cm_meta record")?;
        if sdk != env!("CARGO_PKG_VERSION") {
            return Err(format!(
                "incompatible .cm_meta SDK {sdk:?}, expected {}",
                env!("CARGO_PKG_VERSION")
            )
            .into());
        }
        bytes = remaining;
        if point == "config" {
            if result
                .config
                .replace(serde_json::from_str(schema)?)
                .is_some()
            {
                return Err("duplicate config schema".into());
            }
            continue;
        }
        let mut c: Value = serde_json::from_str(raw)?;
        let kind: ext::Kind = serde_json::from_value(c["kind"].clone())?;
        let extension = ext::point(&kind);
        if extension.id != point || c["capability"] != extension.capability {
            return Err("invalid .cm_meta extension point".into());
        }
        if kind == ext::Kind::Tool {
            c["parameters"] = serde_json::from_str(schema)?;
        } else if !schema.is_empty() {
            return Err("unexpected .cm_meta schema".into());
        }
        result.contributions.push(c);
    }
    if result.contributions.is_empty() || bytes.iter().any(|b| *b != 0) {
        return Err("invalid .cm_meta padding or empty section".into());
    }
    Ok(result)
}

#[test]
fn malformed_metadata_fails_closed() {
    let mut header = b"CM\x01\x01\x00".to_vec();
    for len in 0..=header.len() {
        assert!(decode(&header[..len]).is_err());
    }
    header[2] = 255;
    assert!(
        decode(&header)
            .err()
            .unwrap()
            .to_string()
            .contains("version")
    );
    header[2] = 1;
    header.extend(postcard::to_allocvec(&("future", "tool.add", "{}", "")).unwrap());
    assert!(
        decode(&header)
            .err()
            .unwrap()
            .to_string()
            .contains("incompatible")
    );
}
