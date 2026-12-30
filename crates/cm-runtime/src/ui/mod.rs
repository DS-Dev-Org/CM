// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! 在装载和选择变化时准备界面数据。绘制只读当前快照。
mod canvas;
use crate::ext::{Contribution, Kind};
use crate::plan::Extensions;
pub(crate) use canvas::Input;
pub use canvas::{Frame, Region, decode};
use ratatui_core::style::{Color, Modifier};
pub use ratatui_core::{buffer::Buffer, layout::Rect, style::Style, text::Span};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(default, deny_unknown_fields)]
pub struct Paint {
    pub fg: Option<String>,
    pub bg: Option<String>,
    pub bold: Option<bool>,
    pub italic: Option<bool>,
    pub underline: Option<bool>,
}

fn color(value: &str) -> Result<Color, String> {
    let hex = value
        .strip_prefix('#')
        .filter(|v| v.len() == 6 && v.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or("theme colors must be #RRGGBB")?;
    let [_, r, g, b] = u32::from_str_radix(hex, 16).unwrap().to_be_bytes();
    Ok(Color::Rgb(r, g, b))
}

impl Paint {
    fn style(&self) -> Result<Style, String> {
        let mut style = Style::default();
        if let Some(c) = &self.fg {
            style = style.fg(color(c)?);
        }
        if let Some(c) = &self.bg {
            style = style.bg(color(c)?);
        }
        for (flag, modifier) in [
            (self.bold, Modifier::BOLD),
            (self.italic, Modifier::ITALIC),
            (self.underline, Modifier::UNDERLINED),
        ] {
            style = match flag {
                Some(true) => style.add_modifier(modifier),
                Some(false) => style.remove_modifier(modifier),
                None => style,
            }
        }
        Ok(style)
    }
}

pub(crate) fn validate(c: &Contribution) -> Result<(), String> {
    if c.kind == Kind::Theme {
        if c.styles.is_empty() {
            return Err("ui.theme requires at least one style".into());
        }
        for (key, p) in &c.styles {
            if !matches!(
                key.as_str(),
                "diff.added" | "diff.removed" | "composer.border" | "composer.background"
            ) {
                return Err(format!("unknown style {key}"));
            }
            p.style()?;
        }
    } else if !c.styles.is_empty() {
        return Err("styles require a theme".into());
    }
    Ok(())
}

#[derive(Default)]
pub struct Surface {
    styles: BTreeMap<String, Style>,
    keys: BTreeMap<String, String>,
    pub(crate) right: Option<Arc<Region>>,
    pub(crate) replacement: Option<Arc<Region>>,
    hidden: bool,
    hide_hints: bool,
}

impl Surface {
    /// 为离线预览或基准复用实际的状态栏布局和复制路径。
    pub fn preview(owner: &str) -> (Self, Arc<Region>) {
        let (region, _) = Region::new(owner);
        (
            Self {
                right: Some(region.clone()),
                ..Self::default()
            },
            region,
        )
    }
    pub(crate) fn from_extensions(ext: &Extensions) -> Self {
        let mut out = Self {
            hidden: ext.disabled.contains_key("statusbar"),
            hide_hints: ext.disabled.contains_key("footer.hints"),
            ..Self::default()
        };
        for b in ext
            .bindings
            .iter()
            .filter(|b| b.active && b.point == "ui.key")
        {
            if let Some(target) = &b.contribution.name {
                out.keys.insert(b.resource().to_owned(), target.clone());
            }
        }
        if let Some(b) = ext.at("ui.theme", "ui.theme").next() {
            for (name, p) in &b.contribution.styles {
                out.styles
                    .insert(name.clone(), p.style().expect("validated theme"));
            }
        }
        out
    }
    pub fn style(&self, key: &str, base: Style) -> Style {
        self.styles.get(key).map_or(base, |s| base.patch(*s))
    }

    pub fn key_target(&self, key: &str) -> Option<&str> {
        self.keys.get(key).map(String::as_str)
    }

    pub fn route(&self, key: &str, focused: bool) -> bool {
        if self.hidden || !focused {
            return false;
        }
        let Some(owner) = self.key_target(key) else {
            return false;
        };
        [&self.right, &self.replacement]
            .into_iter()
            .flatten()
            .any(|r| r.owner == owner && r.key(key))
    }

    /// 输入后快捷键提示可能消失，可见的槽位仍需要一行绘制空间。
    pub fn needs_footer_row(&self) -> bool {
        !self.hidden && (self.right.is_some() || self.replacement.is_some())
    }

    /// 返回留给原有提示的可用区域，安全模式提示由外层独立绘制。
    pub fn footer<F: Fn(Duration) + Send + Sync + 'static>(
        &self,
        mut area: Rect,
        buf: &mut Buffer,
        wake: impl Fn() -> F,
    ) -> Rect {
        if self.hidden {
            return Rect::default();
        }
        if let Some(region) = &self.right {
            let width = (area.width / 2).min(32);
            area.width -= width;
            region.render(
                Rect::new(area.right(), area.y, width, area.height.min(1)),
                buf,
                &wake,
            );
        }
        if let Some(region) = &self.replacement {
            region.render(area, buf, wake);
            return Rect::default();
        }
        if self.hide_hints {
            Rect::default()
        } else {
            area
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Surface;

    #[test]
    fn only_visible_slots_request_a_footer_row() {
        assert!(!Surface::default().needs_footer_row());
        let (mut ui, _) = Surface::preview("meter");
        assert!(ui.needs_footer_row());
        ui.hide_hints = true;
        assert!(ui.needs_footer_row());
        ui.replacement = ui.right.take();
        assert!(ui.needs_footer_row());
        ui.hidden = true;
        assert!(!ui.needs_footer_row());
    }
}
