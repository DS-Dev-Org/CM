// SPDX-License-Identifier: Apache-2.0

use super::Bytes;

pub const COLOR_DEFAULT: u32 = u32::MAX;
pub const STYLE_BOLD: u32 = 1;
pub const STYLE_ITALIC: u32 = 2;
pub const STYLE_UNDERLINE: u32 = 4;
pub const STYLE_REVERSE: u32 = 8;
pub const CELL_WIDE: u32 = 1;
pub const CELL_CONTINUATION: u32 = 2;
pub const CURSOR_BLOCK: u32 = 0;
pub const CURSOR_BAR: u32 = 1;
pub const CURSOR_UNDERLINE: u32 = 2;
pub const MOUSE_MOVE: u32 = 0;
pub const MOUSE_PRESS: u32 = 1;
pub const MOUSE_RELEASE: u32 = 2;
pub const MOUSE_SCROLL: u32 = 3;
pub const MOUSE_PRIMARY: u32 = 1;
pub const MOUSE_MIDDLE: u32 = 2;
pub const MOUSE_SECONDARY: u32 = 3;
pub const MODIFIER_SHIFT: u32 = 1;
pub const MODIFIER_CONTROL: u32 = 2;
pub const MODIFIER_ALT: u32 = 4;
pub const CLIPBOARD_GET: u32 = 0;
pub const CLIPBOARD_SET: u32 = 1;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct CanvasSize {
    pub columns: u32,
    pub rows: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct CellStyle {
    /// RGB 格式为 `0x00RRGGBB`。`COLOR_DEFAULT` 选择终端默认色。
    pub foreground: u32,
    pub background: u32,
    pub attributes: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Cell {
    /// 一个 UTF-8 字形。续格的字节区间为空。
    pub glyph: Bytes,
    pub style: CellStyle,
    pub flags: u32,
    /// 零表示没有超链接。
    pub hyperlink_id: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Hyperlink {
    pub id: u32,
    pub url: Bytes,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Cursor {
    pub column: u32,
    pub row: u32,
    pub shape: u32,
    /// 取值为 0 或 1。
    pub visible: u32,
}

/// 从 `first_row` 开始按行提交字符格。光标坐标相对于整个区域。
#[repr(C)]
#[derive(Clone, Copy)]
pub struct CanvasFrame {
    pub columns: u32,
    pub first_row: u32,
    pub row_count: u32,
    pub cells: *const Cell,
    pub cell_count: usize,
    pub cursor: Cursor,
    pub hyperlinks: *const Hyperlink,
    pub hyperlink_count: usize,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct MouseEvent {
    pub column: u32,
    pub row: u32,
    pub kind: u32,
    pub button: u32,
    pub modifiers: u32,
    pub scroll_x: i32,
    pub scroll_y: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct PasteEvent {
    pub text: Bytes,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct ClipboardEvent {
    pub operation: u32,
    pub data: Bytes,
}

/// 检查各行的宽格与续格配对，不读取字形数据。
pub fn valid_continuations(cells: &[Cell], columns: usize) -> bool {
    if columns == 0 {
        return cells.is_empty();
    }
    let mut rows = cells.chunks_exact(columns);
    let valid = rows.by_ref().all(|row| {
        let mut needs_continuation = false;
        for cell in row {
            let wide = cell.flags & CELL_WIDE != 0;
            let continuation = cell.flags & CELL_CONTINUATION != 0;
            if continuation != needs_continuation || (continuation && (wide || cell.glyph.len != 0))
            {
                return false;
            }
            needs_continuation = wide;
        }
        !needs_continuation
    });
    valid && rows.remainder().is_empty()
}
