// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! 状态栏区域只接收一整行。验证、字形转换和样式解析都在生产端完成。
use super::{Buffer, Color, Modifier, Rect, Style};
use arc_swap::ArcSwapOption;
use cm_abi as abi;
use ratatui_core::buffer::Cell;
use std::io::Read;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

const MAX_COLUMNS: u16 = 4096;
const GRACE: Duration = Duration::from_millis(50);
const TIMEOUT: Duration = Duration::from_millis(500);
type Wake = Box<dyn Fn(Duration) + Send + Sync>;

struct View {
    width: u16,
    changed: Instant,
    wake: Wake,
}

pub struct Frame {
    cells: Vec<Cell>,
    wide: Vec<bool>,
    published: Instant,
}

fn rgb(raw: u32) -> Option<Color> {
    if raw == abi::COLOR_DEFAULT {
        return Some(Color::Reset);
    }
    let [tag, r, g, b] = raw.to_be_bytes();
    (tag == 0).then_some(Color::Rgb(r, g, b))
}

impl Frame {
    /// # Safety
    /// ABI 提供的格子和字节在此函数返回前必须可读且保持不变。
    pub unsafe fn copy(raw: &abi::CanvasFrame) -> Option<Self> {
        if raw.first_row != 0
            || raw.row_count != 1
            || raw.columns == 0
            || raw.columns > MAX_COLUMNS.into()
            || raw.cell_count != raw.columns as usize
            || raw.cells.is_null()
            || !raw.cells.is_aligned()
            || raw.cursor.visible != 0
            || raw.hyperlink_count != 0
        {
            return None;
        }
        let row = unsafe { std::slice::from_raw_parts(raw.cells, raw.cell_count) };
        if !abi::valid_continuations(row, row.len()) {
            return None;
        }
        let mut cells = Vec::with_capacity(row.len());
        let mut wide = Vec::with_capacity(row.len());
        for c in row {
            if c.flags & !(abi::CELL_CONTINUATION | abi::CELL_WIDE) != 0 || c.hyperlink_id != 0 {
                return None;
            }
            wide.push(c.flags == abi::CELL_WIDE);
            let mut cell = Cell::default();
            if c.flags != abi::CELL_CONTINUATION {
                let glyph = c.glyph;
                if glyph.len == 0 || glyph.len > 64 || glyph.data.is_null() {
                    return None;
                }
                let bytes = unsafe { std::slice::from_raw_parts(glyph.data, glyph.len) };
                let s = std::str::from_utf8(bytes).ok()?;
                if s.chars().any(char::is_control)
                    || s.graphemes(true).count() != 1
                    || s.width() != 1 + usize::from(c.flags == abi::CELL_WIDE)
                {
                    return None;
                }
                let mut style = Style::default()
                    .fg(rgb(c.style.foreground)?)
                    .bg(rgb(c.style.background)?);
                let mut flags = c.style.attributes;
                for (mask, attr) in [
                    (abi::STYLE_BOLD, Modifier::BOLD),
                    (abi::STYLE_ITALIC, Modifier::ITALIC),
                    (abi::STYLE_UNDERLINE, Modifier::UNDERLINED),
                    (abi::STYLE_REVERSE, Modifier::REVERSED),
                ] {
                    if flags & mask != 0 {
                        style = style.add_modifier(attr);
                        flags &= !mask;
                    }
                }
                if flags != 0 {
                    return None;
                }
                cell.set_symbol(s).set_style(style);
            }
            cells.push(cell);
        }
        Some(Self {
            cells,
            wide,
            published: Instant::now(),
        })
    }
}

fn word(input: &mut &[u8]) -> Option<u32> {
    let mut bytes = [0; 4];
    input.read_exact(&mut bytes).ok()?;
    Some(u32::from_le_bytes(bytes))
}

pub fn decode(mut data: &[u8], width: u16) -> Option<Frame> {
    let mut count = [0; 2];
    data.read_exact(&mut count).ok()?;
    if !(1..=4096).contains(&width) || u16::from_le_bytes(count) != width {
        return None;
    }
    let mut cells = Vec::with_capacity(usize::from(width));
    for _ in 0..width {
        let flags = word(&mut data)?;
        let style = abi::CellStyle {
            foreground: word(&mut data)?,
            background: word(&mut data)?,
            attributes: word(&mut data)?,
        };
        let len = word(&mut data)? as usize;
        let colors = (style.foreground, style.background, style.attributes);
        if len > 64
            || (flags == abi::CELL_CONTINUATION
                && colors != (abi::COLOR_DEFAULT, abi::COLOR_DEFAULT, 0))
        {
            return None;
        }
        let (glyph, rest) = data.split_at_checked(len)?;
        data = rest;
        cells.push(abi::Cell {
            glyph: abi::Bytes {
                data: glyph.as_ptr(),
                len,
            },
            style,
            flags,
            hyperlink_id: 0,
        });
    }
    if !data.is_empty() {
        return None;
    }
    let raw = abi::CanvasFrame {
        columns: width.into(),
        first_row: 0,
        row_count: 1,
        cells: cells.as_ptr(),
        cell_count: cells.len(),
        cursor: abi::Cursor {
            column: 0,
            row: 0,
            shape: 0,
            visible: 0,
        },
        hyperlinks: std::ptr::null(),
        hyperlink_count: 0,
    };
    // SAFETY: 格子来自本地 Vec，字形只借用已核对长度的输入切片，copy 返回前均有效。
    unsafe { Frame::copy(&raw) }
}

#[cfg(feature = "shared-host")]
impl Frame {
    pub(crate) fn encode(&self) -> Vec<u8> {
        let color = |c| match c {
            Color::Rgb(r, g, b) => u32::from_be_bytes([0, r, g, b]),
            _ => abi::COLOR_DEFAULT,
        };
        let mut bytes = (self.cells.len() as u16).to_le_bytes().to_vec();
        for (i, cell) in self.cells.iter().enumerate() {
            let (flags, glyph) = if self.wide[i] {
                (abi::CELL_WIDE, cell.symbol())
            } else if i != 0 && self.wide[i - 1] {
                (abi::CELL_CONTINUATION, "")
            } else {
                (0, cell.symbol())
            };
            let mut style = 0;
            for (mask, attr) in [
                (abi::STYLE_BOLD, Modifier::BOLD),
                (abi::STYLE_ITALIC, Modifier::ITALIC),
                (abi::STYLE_UNDERLINE, Modifier::UNDERLINED),
                (abi::STYLE_REVERSE, Modifier::REVERSED),
            ] {
                if cell.modifier.contains(attr) {
                    style |= mask;
                }
            }
            for word in [
                flags,
                color(cell.fg),
                color(cell.bg),
                style,
                glyph.len() as u32,
            ] {
                bytes.extend(word.to_le_bytes());
            }
            bytes.extend(glyph.as_bytes());
        }
        bytes
    }
}

pub(crate) enum Input {
    Resize,
    Key(String),
}

impl Input {
    pub(crate) fn message(self, columns: u16) -> Vec<u8> {
        match self {
            Self::Resize => serde_json::json!({"event":"resize","columns":columns,"rows":1}),
            Self::Key(key) => {
                serde_json::json!({"event":"key","key":key,"columns":columns,"rows":1})
            }
        }
        .to_string()
        .into_bytes()
    }
}

pub struct Region {
    pub(crate) owner: String,
    unavailable: String,
    view: ArcSwapOption<View>,
    latest: ArcSwapOption<Frame>,
    events: mpsc::Sender<Input>,
}

impl Region {
    pub(crate) fn new(owner: &str) -> (Arc<Self>, mpsc::Receiver<Input>) {
        let (events, rx) = mpsc::channel(32);
        (
            Arc::new(Self {
                owner: owner.into(),
                unavailable: format!("{owner} not responding"),
                view: ArcSwapOption::empty(),
                latest: ArcSwapOption::empty(),
                events,
            }),
            rx,
        )
    }

    pub(crate) fn width(&self) -> Option<u16> {
        self.view.load().as_ref().map(|v| v.width)
    }

    pub(crate) fn key(&self, key: &str) -> bool {
        self.width().is_some()
            && self.events.capacity() > 1
            && self.events.try_send(Input::Key(key.into())).is_ok()
    }

    pub fn publish(&self, frame: Frame) {
        #[cfg(feature = "shared-host")]
        if crate::runtime::push_row(&self.owner, &frame) {
            return;
        }
        let view = self.view.load();
        if let Some(v) = view.as_ref()
            && frame.cells.len() == usize::from(v.width)
            && frame.published >= v.changed
        {
            self.latest.store(Some(Arc::new(frame)));
            (v.wake)(Duration::ZERO);
        }
    }

    pub fn render<F: Fn(Duration) + Send + Sync + 'static>(
        &self,
        area: Rect,
        buf: &mut Buffer,
        make_wake: impl FnOnce() -> F,
    ) {
        self.draw(area, buf, make_wake, Instant::now());
    }

    fn draw<F: Fn(Duration) + Send + Sync + 'static>(
        &self,
        area: Rect,
        buf: &mut Buffer,
        make_wake: impl FnOnce() -> F,
        now: Instant,
    ) {
        let area = area.intersection(buf.area);
        if area.is_empty() {
            return;
        }
        let width = area.width.min(MAX_COLUMNS);
        let mut view = self.view.load();
        if view.as_ref().is_none_or(|v| v.width != width) {
            let v = Arc::new(View {
                width,
                changed: now,
                wake: Box::new(make_wake()),
            });
            self.view.store(Some(v.clone()));
            let _ = self.events.try_send(Input::Resize);
            view = self.view.load();
        }
        let Some(v) = view.as_ref() else { return };
        let frame = self.latest.load();
        let current = frame
            .as_ref()
            .is_some_and(|f| f.published >= v.changed && f.cells.len() == width as usize);
        let mut count = 0;
        if !current {
            let elapsed = now.saturating_duration_since(v.changed);
            if elapsed >= TIMEOUT {
                let start = buf.index_of(area.x, area.y);
                for cell in &mut buf.content[start..start + width as usize] {
                    cell.reset();
                }
                buf.set_stringn(
                    area.x,
                    area.y,
                    &self.unavailable,
                    width as usize,
                    Style::default(),
                );
                return;
            }
            let deadline = if elapsed < GRACE { GRACE } else { TIMEOUT };
            (v.wake)(deadline - elapsed);
            if elapsed < GRACE {
                return;
            }
        }
        let start = buf.index_of(area.x, area.y);
        let dest = &mut buf.content[start..start + width as usize];
        if let Some(f) = frame.as_ref() {
            count = dest.len().min(f.cells.len());
            if count != 0 && f.wide[count - 1] {
                count -= 1;
            }
            dest[..count].clone_from_slice(&f.cells[..count]);
        }
        for cell in &mut dest[count..] {
            cell.reset();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn latest_frame_resize_grace_timeout_and_recovery() {
        let (region, mut events) = Region::new("meter");
        let t = Instant::now();
        let draw = |width, ms| {
            let area = Rect::new(0, 0, width, 1);
            let mut buf = Buffer::empty(area);
            region.draw(area, &mut buf, || |_| {}, t + Duration::from_millis(ms));
            buf.content.iter().map(|c| c.symbol()).collect::<String>()
        };
        let publish = |s: &str, ms| {
            let mut cells = vec![Cell::default(); s.len()];
            for (c, ch) in cells.iter_mut().zip(s.chars()) {
                c.set_char(ch);
            }
            region.publish(Frame {
                cells,
                wide: vec![false; s.len()],
                published: t + Duration::from_millis(ms),
            });
        };
        draw(6, 0);
        assert!(matches!(events.try_recv(), Ok(Input::Resize)));
        publish("first!", 1);
        publish("second", 2);
        assert_eq!(draw(6, 600), "second");
        assert!(events.try_recv().is_err());
        draw(3, 601);
        assert_eq!(draw(3, 650), "   ");
        assert_eq!(draw(3, 651), "sec");
        draw(24, 700);
        publish("old", 702);
        assert_eq!(draw(24, 750).trim_end(), "second");
        assert_eq!(draw(24, 1199).trim_end(), "second");
        assert_eq!(draw(24, 1200).trim_end(), "meter not responding");
        publish("restored                ", 1201);
        assert_eq!(draw(24, 1202).trim_end(), "restored");
    }
}
