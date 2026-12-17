// SPDX-License-Identifier: Apache-2.0

use crate::{Context, Result, Status, abi, host::view};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

/// 状态栏的重新布局和按键事件。
#[derive(serde::Deserialize, Debug)]
#[serde(tag = "event", rename_all = "lowercase")]
pub enum CanvasEvent {
    Resize {
        columns: u16,
        rows: u16,
    },
    Key {
        columns: u16,
        rows: u16,
        key: String,
    },
}

impl CanvasEvent {
    pub fn columns(&self) -> u16 {
        match self {
            Self::Resize { columns, .. } | Self::Key { columns, .. } => *columns,
        }
    }
}

impl Context {
    /// 按终端列数截取整字形并补空白。宿主在调用返回前复制所有格子。
    pub fn push_status(&self, columns: u16, text: &str) -> Result<()> {
        self.push_styled_status(
            columns,
            text,
            abi::CellStyle {
                foreground: abi::COLOR_DEFAULT,
                background: abi::COLOR_DEFAULT,
                attributes: 0,
            },
        )
    }
    pub fn push_styled_status(
        &self,
        columns: u16,
        text: &str,
        style: abi::CellStyle,
    ) -> Result<()> {
        if !(1..=4096).contains(&columns) {
            return Err(Status::InvalidArgument);
        }
        let width = usize::from(columns);
        let cell = |s: &str, flags| abi::Cell {
            glyph: view(s.as_bytes()),
            style,
            flags,
            hyperlink_id: 0,
        };
        let mut cells = Vec::with_capacity(width);
        for s in text.graphemes(true) {
            let n = s.width();
            if cells.len() + n > width {
                break;
            }
            if !(1..=2).contains(&n) || s.len() > 64 || s.chars().any(char::is_control) {
                return Err(Status::InvalidArgument);
            }
            if n == 2 {
                cells.push(cell(s, abi::CELL_WIDE));
                cells.push(cell("", abi::CELL_CONTINUATION));
            } else {
                cells.push(cell(s, 0));
            }
        }
        cells.resize(width, cell(" ", 0));
        self.frame(&abi::CanvasFrame {
            columns: columns.into(),
            first_row: 0,
            row_count: 1,
            cells: cells.as_ptr(),
            cell_count: cells.len(),
            cursor: abi::Cursor {
                column: 0,
                row: 0,
                shape: abi::CURSOR_BLOCK,
                visible: 0,
            },
            hyperlinks: std::ptr::null(),
            hyperlink_count: 0,
        })
    }
}
