// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! 将 Codex 算出的缺省样式与当前主题合并，不改动界面文字。
use crate::commands::hub;
use cm_cli::runtime::ui::{Buffer, Rect, Span, Style};
use std::time::Duration;

pub fn show_hints(area: Rect) -> bool {
    !area.is_empty()
}

pub fn key(event: crossterm::event::KeyEvent, focused: bool) -> bool {
    if !focused {
        return false;
    }
    let Some(key) = crate::model_io::key_name(event) else {
        return false;
    };
    hub().is_some_and(|h| h.ui().route(&key, focused))
}

pub fn footer_height(hint_rows: u16, inactive: bool) -> u16 {
    if inactive || hint_rows > 0 {
        return hint_rows;
    }
    u16::from(hub().is_some_and(|h| h.ui().needs_footer_row()))
}

pub fn footer<F: Fn(Duration) + Send + Sync + 'static>(
    area: Rect,
    buf: &mut Buffer,
    unfocused: bool,
    wake: impl Fn() -> F,
) -> Rect {
    if unfocused {
        return area;
    }
    hub().map_or(area, |h| h.ui().footer(area, buf, wake))
}

pub fn style(name: &str, base: Style) -> Style {
    hub().map_or(base, |h| h.ui().style(name, base))
}

pub fn diff(
    sign: char,
    mark: Style,
    line: Style,
    mut spans: Vec<Span<'static>>,
) -> (Style, Style, Vec<Span<'static>>) {
    let key = match sign {
        '+' => "diff.added",
        '-' => "diff.removed",
        _ => return (mark, line, spans),
    };
    let Some(h) = hub() else {
        return (mark, line, spans);
    };
    let ui = h.ui();
    for span in &mut spans {
        span.style = ui.style(key, span.style)
    }
    (ui.style(key, mark), ui.style(key, line), spans)
}
