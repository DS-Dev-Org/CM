// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! 同一条状态栏，两条实际绘制路径。只在绘制函数内开启 Callgrind。
use arc_swap::ArcSwap;
use cm_abi as abi;
use cm_runtime::ui::{Buffer, Frame, Rect, Span, Surface};
use std::{env, fs, hint::black_box, process::Command};

const AREA: Rect = Rect::new(0, 0, 80, 1);

struct Case {
    slot: ArcSwap<Surface>,
    text: Span<'static>,
}
impl Case {
    fn new() -> Self {
        let text = format!("{:>32}", "Context left 75% | Model GPT-5");
        let (slot, region) = Surface::preview("usage");
        slot.footer(AREA, &mut Buffer::empty(AREA), || |_| {});
        let cells: Vec<_> = text
            .as_bytes()
            .iter()
            .map(|ch| abi::Cell {
                glyph: abi::Bytes { data: ch, len: 1 },
                style: abi::CellStyle {
                    foreground: abi::COLOR_DEFAULT,
                    background: abi::COLOR_DEFAULT,
                    attributes: 0,
                },
                flags: 0,
                hyperlink_id: 0,
            })
            .collect();
        let raw = abi::CanvasFrame {
            columns: 32,
            row_count: 1,
            first_row: 0,
            cell_count: cells.len(),
            cells: cells.as_ptr(),
            cursor: abi::Cursor {
                column: 0,
                row: 0,
                shape: 0,
                visible: 0,
            },
            hyperlinks: std::ptr::null(),
            hyperlink_count: 0,
        };
        // text 和 cells 在整个复制期间存活。
        region.publish(unsafe { Frame::copy(&raw) }.unwrap());
        Self {
            slot: ArcSwap::from_pointee(slot),
            text: Span::raw(text),
        }
    }
    fn draw(&self, buf: &mut Buffer, slot: bool) {
        if slot {
            self.slot.load().footer(AREA, buf, || |_| {});
        } else {
            // Codex render_context_right 对单个 span 使用的宽度计算和写入原语。
            let width = self.text.width() as u16;
            buf.set_span(AREA.right() - width, AREA.y, &self.text, width);
        }
    }
}

#[inline(never)]
#[unsafe(no_mangle)]
fn cm_statusbar_frame(case: &Case, buf: &mut Buffer, slot: bool) {
    case.draw(buf, slot);
    black_box(buf);
}

fn count(name: &str) -> u64 {
    let dir = cm_test_support::TempHome::new().unwrap();
    let out = dir.path().join("instructions");
    let status = Command::new("valgrind")
        .args([
            "--quiet",
            "--tool=callgrind",
            "--collect-atstart=no",
            "--toggle-collect=cm_statusbar_frame",
        ])
        .arg(format!("--callgrind-out-file={}", out.display()))
        .arg(env::current_exe().unwrap())
        .args(["--frame", name])
        .status()
        .unwrap();
    assert!(status.success(), "Callgrind failed for {name}");
    let report = fs::read_to_string(out).unwrap();
    let field = report
        .lines()
        .find_map(|s| s.strip_prefix("events:"))
        .unwrap()
        .split_whitespace()
        .position(|s| s == "Ir")
        .unwrap();
    let total = report
        .lines()
        .find_map(|s| s.strip_prefix("totals:"))
        .unwrap()
        .split_whitespace()
        .nth(field)
        .unwrap()
        .parse()
        .unwrap();
    assert!(total > 0, "no instructions collected for {name}");
    total
}

fn main() {
    let case = Case::new();
    let mut expected = Buffer::empty(AREA);
    let mut actual = Buffer::empty(AREA);
    case.draw(&mut expected, false);
    case.draw(&mut actual, true);
    assert_eq!(expected, actual, "status cells or styles differ");
    let mut args = env::args().skip(1);
    if args.next().as_deref() == Some("--frame") {
        let slot = match args.next().as_deref() {
            Some("mod") => true,
            Some("builtin") => false,
            _ => panic!("unknown case"),
        };
        let mut buf = Buffer::empty(AREA);
        cm_statusbar_frame(&case, &mut buf, slot);
        assert_eq!(buf, expected);
        return;
    }
    if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        let builtin = count("builtin");
        let slot = count("mod");
        println!(
            "{}",
            serde_json::json!({"builtin":builtin,"mod":slot,"event":"Ir","frames":1,"columns":32})
        );
    } else {
        println!("Statusbar buffers match. Instruction counting requires Linux x64.");
    }
}
