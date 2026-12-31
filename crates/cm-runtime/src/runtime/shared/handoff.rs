// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

use super::*;
use crate::settings::{MAX_TEXT, valid_text};
use serde_json::Value;

type Receipt = ([u8; 16], u32, String, String);

fn receipt(plan: &plan::PreparedPlan, session: [u8; 16], worker: u32) -> io::Result<Receipt> {
    for id in plan.settings.slots.keys() {
        let module = plan.plan().mods.get(id).ok_or_else(invalid)?;
        if module.payload_sha256.is_none() {
            return Err(invalid());
        }
    }
    Ok((
        session,
        worker,
        loader::hash(&plan::lock::canonical(plan.plan())),
        loader::hash(&serde_json::to_vec(&plan.settings.slots)?),
    ))
}

// 两端独立收集 BTreeMap 中的归属、字段和条目。管道只按核对过的顺序传值。
pub(super) struct Handoff {
    expected: Receipt,
    values: Vec<String>,
}

impl Handoff {
    pub(super) fn prepare(
        plan: &plan::PreparedPlan,
        session: [u8; 16],
        worker: u32,
    ) -> io::Result<Option<Self>> {
        if !crate::fs::keyring::VIA_PARENT {
            return Ok(None);
        }
        let expected = receipt(plan, session, worker)?;
        let mut values = Vec::new();
        for (id, keys) in &plan.settings.slots {
            let bytes = plan.config_bytes.get(id).ok_or_else(invalid)?;
            let mut config: Value = serde_json::from_slice(bytes).map_err(|_| invalid())?;
            for key in keys.keys() {
                let Value::String(value) = config.get_mut(key).ok_or_else(invalid)?.take() else {
                    return Err(invalid());
                };
                if value.is_empty() || !valid_text(&value) {
                    return Err(invalid());
                }
                values.push(value);
            }
        }
        Ok(Some(Self { expected, values }))
    }

    pub(super) fn send(self, input: &mut impl Write, output: &mut impl Read) -> io::Result<()> {
        if wire::read::<Receipt>(output)? != Some(self.expected) {
            return Err(invalid());
        }
        for value in self.values {
            write_frame(input, &value.len(), value.as_bytes())?;
        }
        wire::write(input, &0_u64)
    }
}

fn read_value(input: &mut impl Read) -> io::Result<String> {
    let size = wire::read::<u64>(input)?.ok_or_else(invalid)?;
    if !(1..=MAX_TEXT as u64).contains(&size) {
        return Err(invalid());
    }
    let value = String::from_utf8(wire::body(input, size)?).map_err(|_| invalid())?;
    valid_text(&value).then_some(value).ok_or_else(invalid)
}

pub(super) fn receive(
    plan: &mut plan::PreparedPlan,
    session: [u8; 16],
    input: &mut impl Read,
) -> io::Result<()> {
    if !crate::fs::keyring::VIA_PARENT {
        return Ok(());
    }
    let proof = receipt(plan, session, std::process::id())?;
    wire::write(&mut io::stdout().lock(), &proof)?;
    for (id, keys) in &plan.settings.slots {
        let bytes = plan.config_bytes.get_mut(id).ok_or_else(invalid)?;
        let mut config: Value = serde_json::from_slice(bytes).map_err(|_| invalid())?;
        for key in keys.keys() {
            let field = config.get_mut(key).ok_or_else(invalid)?;
            if field.as_str() != Some("") {
                return Err(invalid());
            }
            *field = Value::String(read_value(input)?);
        }
        *bytes = config::json_bytes(&config);
    }
    if wire::read::<u64>(input)? != Some(0) {
        return Err(invalid());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mismatched_receipt_sends_no_fields() {
        let expected = ([1; 16], 9, "plan".to_owned(), "slots".to_owned());
        for reply in [
            ([2; 16], 9, "plan", "slots"),
            ([1; 16], 8, "plan", "slots"),
            ([1; 16], 9, "other", "slots"),
            ([1; 16], 9, "plan", "other"),
        ] {
            let handoff = Handoff {
                expected: expected.clone(),
                values: vec!["fixture".to_owned()],
            };
            let mut response = Vec::new();
            wire::write(&mut response, &reply).unwrap();
            let mut sent = Vec::new();
            assert!(handoff.send(&mut sent, &mut response.as_slice()).is_err());
            assert!(sent.is_empty());
        }
    }

    #[test]
    fn bounded_field_rejects_invalid_input() {
        let read = |size, bytes: &[u8]| {
            let mut frame = Vec::new();
            write_frame(&mut frame, &size, bytes).unwrap();
            read_value(&mut frame.as_slice())
        };
        assert!(read(MAX_TEXT, &[b'a'; MAX_TEXT]).is_ok());
        assert!(read(MAX_TEXT + 1, &[b'a'; MAX_TEXT + 1]).is_err());
        assert!(read(0, &[]).is_err());
        assert!(read(2, b"x").is_err());
        assert!(read(1, b"\n").is_err());
        assert!(read(1, &[0xff]).is_err());
    }
}
