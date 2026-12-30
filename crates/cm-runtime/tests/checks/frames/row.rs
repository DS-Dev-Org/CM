// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

use super::{FAULTS, Header, WAIT};
use cm_abi as abi;
use cm_runtime::runtime::Hub;
use cm_runtime::ui::{Buffer, Rect, Surface, decode};
use ratatui_core::style::{Color, Modifier};
use std::time::Duration;

const TEXT: &str = "Meter ready";
const WIDTH: u16 = TEXT.len() as u16;
const DEFAULT: u32 = abi::COLOR_DEFAULT;

fn cell(out: &mut Vec<u8>, glyph: &str, flags: u32, fg: u32, bg: u32, style: u32) {
    for value in [flags, fg, bg, style, glyph.len() as u32] {
        out.extend(value.to_le_bytes());
    }
    out.extend(glyph.as_bytes());
}

pub(super) async fn native(hub: &Hub) -> Vec<u8> {
    let area = Rect::new(0, 0, WIDTH, 1);
    let mut buf = Buffer::empty(area);
    tokio::time::timeout(WAIT, async {
        loop {
            assert!(hub.ui().footer(area, &mut buf, || |_| {}).is_empty());
            if buf.content.iter().map(|c| c.symbol()).collect::<String>() == TEXT {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let mut row = WIDTH.to_le_bytes().to_vec();
    for c in buf.content {
        let style = (Color::Reset, Color::Reset, Modifier::empty());
        assert_eq!((c.fg, c.bg, c.modifier), style);
        cell(&mut row, c.symbol(), 0, DEFAULT, DEFAULT, 0);
    }
    row
}

pub(super) fn styled() -> Vec<u8> {
    let mut row = WIDTH.to_le_bytes().to_vec();
    let (wide, bold) = (abi::CELL_WIDE, abi::STYLE_BOLD);
    cell(&mut row, "界", wide, 0x123456, DEFAULT, bold);
    cell(&mut row, "", abi::CELL_CONTINUATION, DEFAULT, DEFAULT, 0);
    for _ in 2..WIDTH {
        cell(&mut row, ".", 0, DEFAULT, DEFAULT, 0);
    }
    row
}

pub(super) fn check(mut header: Header<'_>, input: &mut &[u8]) {
    let (_, region) = Surface::preview(header.owner);
    let area = Rect::new(0, 0, WIDTH, 1);
    let draw = || {
        let mut buf = Buffer::empty(area);
        region.render(area, &mut buf, || |_| {});
        buf
    };
    draw();
    region.publish(decode(header.receive(input).unwrap(), WIDTH).unwrap());
    header.handle += 1;
    let previous = draw();
    let first = &previous.content[0];
    assert_eq!(first.symbol(), "界");
    assert_eq!(first.fg, Color::Rgb(0x12, 0x34, 0x56));
    assert_eq!(first.modifier, Modifier::BOLD);
    for _ in FAULTS {
        if let Some(frame) = header.receive(input).and_then(|data| decode(data, WIDTH)) {
            region.publish(frame);
        }
        assert_eq!(draw(), previous);
    }
    region.publish(decode(header.receive(input).unwrap(), WIDTH).unwrap());
    let text: String = draw().content.iter().map(|c| c.symbol()).collect();
    assert_eq!(text, TEXT);
}

#[test]
fn rejects_invalid_cells_before_publish() {
    for (glyph, flags, fg, style) in [
        ("界", abi::CELL_WIDE, DEFAULT, 0),
        ("", abi::CELL_CONTINUATION, DEFAULT, 0),
        ("界", 0, DEFAULT, 0),
        ("x", 0, 0x1000000, 0),
        ("x", 0, DEFAULT, 16),
        ("\n", 0, DEFAULT, 0),
    ] {
        let mut data = 1_u16.to_le_bytes().to_vec();
        cell(&mut data, glyph, flags, fg, DEFAULT, style);
        assert!(decode(&data, 1).is_none());
    }
    let mut data = 1_u16.to_le_bytes().to_vec();
    cell(&mut data, "x", 0, DEFAULT, DEFAULT, 0);
    assert!(decode(&data, 1).is_some());
    assert!(decode(&data, 2).is_none());
    assert!(decode(&data[..data.len() - 1], 1).is_none());
    data.push(0);
    assert!(decode(&data, 1).is_none());
    let mut data = 1_u16.to_le_bytes().to_vec();
    let long = format!("x{}", "\u{301}".repeat(32));
    cell(&mut data, &long, 0, DEFAULT, DEFAULT, 0);
    assert!(decode(&data, 1).is_none());
}
