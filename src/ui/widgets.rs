//! Controls shared by the pages of the panel.

use std::hash::Hash;

use super::app::{Action, App, Drag, Focus};
use super::canvas::{Align, Canvas, Color, Rect, Style, rect};
use super::icons::Icon;
use super::motion::{FAST, SMOOTH};
use super::{HEIGHT, WIDTH};

/// Distance of everything from the left and right edge of the panel.
pub const MARGIN: f32 = 14.0;
/// The row at the top of every page.
pub const HEADER: Rect = rect(MARGIN, 14.0, WIDTH - 2.0 * MARGIN, 40.0);
/// The row of tabs below it.
pub const TABS: Rect = rect(12.0, 62.0, WIDTH - 24.0, 29.0);
/// Space to the left and right of the text of a tab.
pub const TAB_PADDING: f32 = 10.0;
/// How round fields and buttons are.
const ROUND: f32 = 9.0;

#[derive(Clone, Copy, PartialEq)]
pub enum Button {
    Primary,
    Danger,
    Plain,
}

pub struct Tab {
    pub label: String,
    pub area: Rect,
    pub action: Action,
    /// Opens a menu.
    pub opens: bool,
}

/// Explains a button after the mouse rested on it for a moment.
#[derive(Clone, PartialEq)]
pub struct Tip {
    pub area: Rect,
    pub text: &'static str,
}

impl App {
    /// A text field. `left` and `right` leave room for icons inside of it.
    pub fn draw_field(
        &mut self,
        canvas: &mut Canvas,
        focus: Focus,
        area: Rect,
        placeholder: &str,
        (left, right): (f32, f32),
    ) {
        let theme = self.theme;
        let focused = self.focus == Some(focus) && self.menu.is_none();
        let hover = self.hover(canvas, focus, area);
        let fill = theme.control.mix(theme.control_hover, hover * 0.4);
        canvas.fill(area, ROUND, fill);
        // The search always has the focus, so showing that would only be noise.
        if focus != Focus::Search {
            let glow = self.motion.toggle(("focus", focus), focused, FAST);
            canvas.stroke(area, ROUND, theme.icon.fade(glow), 1.5);
        }
        self.on_click(canvas, area, Action::Edit(focus));

        let caret_visible = self.caret_visible;
        let Some(field) = self.field(focus) else {
            return;
        };
        let field = field.clone();
        let inner = rect(
            area.x + left,
            area.y,
            area.width - left - right,
            area.height,
        );
        let text = field.display();
        if text.is_empty() {
            canvas.text(
                placeholder,
                Style::Body,
                inner.offset(3.0, 0.0),
                Align::Start,
                theme.tertiary,
            );
        }
        let layout = canvas.layout(&text, Style::Body, 100_000.0, 1);
        let caret = layout.position(field.caret_unit()).0;
        // Long text scrolls so that the caret stays visible.
        let start = inner.x - (caret - inner.width + 2.0).max(0.0);
        let (x, y) = canvas.offset();
        self.text_layouts.push((focus, layout.clone(), start + x));
        let height = Style::Body.line_height();
        let line = rect(start, inner.y + (inner.height - height) / 2.0, 0.0, height);
        canvas.clip(
            rect(inner.x - 1.0, inner.y, inner.width + 3.0, inner.height),
            |canvas| {
                if let Some((from, to)) = field.selection_units().filter(|_| focused) {
                    let (from, to) = (layout.position(from).0, layout.position(to).0);
                    let selection = rect(start + from, line.y, to - from, line.height);
                    canvas.fill(selection, 3.0, theme.icon.alpha(0.3));
                }
                canvas.draw_layout(&layout, start, line.y, theme.text);
                if !field.composition.is_empty() {
                    let (from, to) = field.composition_units();
                    let (from, to) = (layout.position(from).0, layout.position(to).0);
                    canvas.fill(
                        rect(start + from, line.bottom() - 1.5, to - from, 1.5),
                        0.75,
                        theme.accent,
                    );
                }
                if focused && caret_visible {
                    let caret = rect(start + caret - 0.5, line.y + 1.5, 2.0, 18.0);
                    canvas.fill(caret, 1.0, theme.accent);
                }
            },
        );
        if focused {
            self.caret = Some(rect(start + caret + x, line.y + y, 1.0, line.height));
        }
    }

    pub fn draw_button(
        &mut self,
        canvas: &mut Canvas,
        area: Rect,
        label: &str,
        kind: Button,
        action: Action,
    ) {
        let theme = self.theme;
        let hover = self.hover(canvas, ("button", label), area);
        let pressed = self.pressed.as_ref() == Some(&action);
        let press = self.motion.toggle(("press", label), pressed, FAST);
        let (fill, color) = match kind {
            Button::Primary => (theme.primary, theme.on_primary),
            Button::Danger => (theme.danger_fill, Color::hex(0xffffff)),
            Button::Plain => (theme.control, theme.text),
        };
        let fill = if kind == Button::Plain {
            fill.mix(theme.control_hover, hover)
        } else {
            let white = Color::hex(0xffffff);
            fill.mix(white, 0.1 * hover * (1.0 - press))
        };
        canvas.fill(area, ROUND, fill.mix(theme.text, 0.1 * press));
        canvas.text(label, Style::LabelMedium, area, Align::Center, color);
        self.on_click(canvas, area, action);
    }

    /// A button that is only an icon until the mouse is over it.
    pub fn draw_icon_button(
        &mut self,
        canvas: &mut Canvas,
        name: impl Hash,
        area: Rect,
        icon: Icon,
        tip: &'static str,
        action: Action,
    ) {
        let theme = self.theme;
        let hover = self.hover(canvas, ("icon", icon, name), area);
        self.explain(canvas, area, tip);
        canvas.fill(area, 7.0, theme.control_hover.fade(hover));
        canvas.icon(icon, 16.0, area, theme.icon.mix(theme.accent, hover));
        self.on_click(canvas, area, action);
    }

    /// A button in the header of a page.
    pub fn draw_header_button(
        &mut self,
        canvas: &mut Canvas,
        area: Rect,
        icon: Icon,
        tip: &'static str,
        action: Action,
    ) {
        let theme = self.theme;
        let hover = self.hover(canvas, ("header", icon), area);
        self.explain(canvas, area, tip);
        canvas.fill(area, ROUND, theme.control_hover.fade(hover));
        canvas.icon(icon, 20.0, area, theme.icon.mix(theme.accent, hover));
        self.on_click(canvas, area, action);
    }

    /// The star of an entry, filled for favorites.
    pub fn draw_star(&mut self, canvas: &mut Canvas, area: Rect, id: i64, favorite: bool) {
        let theme = self.theme;
        let hover = self.hover(canvas, ("star", id), area);
        let filled = self
            .motion
            .toggle(("filled", id, area.y < HEADER.bottom()), favorite, SMOOTH);
        self.explain(canvas, area, if favorite { "取消收藏" } else { "收藏" });
        canvas.fill(area, 7.0, theme.control_hover.fade(hover));
        let line = theme.icon.mix(theme.accent, hover).mix(theme.star, filled);
        canvas.icon(Icon::Star, 16.0, area, line);
        if filled > 0.0 {
            canvas.filled_icon(Icon::Star, 16.0, area, theme.star.fade(filled));
        }
        self.on_click(canvas, area, Action::ToggleFavorite(id));
    }

    /// Tabs with a line below the chosen one that glides along.
    pub fn draw_tabs(
        &mut self,
        canvas: &mut Canvas,
        name: &'static str,
        tabs: Vec<Tab>,
        chosen: usize,
    ) {
        let theme = self.theme;
        let target = tabs[chosen].area;
        let x = self.motion.follow((name, "x"), target.x, SMOOTH);
        let width = self.motion.follow((name, "width"), target.width, SMOOTH);
        let line = rect(
            x + TAB_PADDING,
            target.bottom() - 2.5,
            width - 2.0 * TAB_PADDING,
            2.5,
        );
        canvas.fill(line, 1.25, theme.icon);
        for (index, tab) in tabs.into_iter().enumerate() {
            let area = tab.area;
            let chosen = self
                .motion
                .toggle((name, "chosen", index), index == chosen, FAST);
            let hover = self.hover(canvas, (name, index), area);
            let color = theme
                .tertiary
                .mix(theme.text, 0.7 * hover)
                .mix(theme.accent, chosen);
            let mut text = area;
            if tab.opens {
                text.width -= 15.0;
                let arrow = rect(area.right() - 22.0, area.y, 12.0, area.height);
                canvas.icon(Icon::Down, 12.0, arrow, color);
            }
            text.height -= 2.0;
            let style = if chosen > 0.5 {
                Style::LabelMedium
            } else {
                Style::Label
            };
            canvas.text(&tab.label, style, text, Align::Center, color);
            // A little above and below as well, because tabs are small.
            let target = rect(area.x, area.y - 4.0, area.width, area.height + 8.0);
            self.on_click(canvas, target, tab.action);
        }
    }

    /// An on/off switch at the right end of `row`; the whole row switches it.
    pub fn draw_switch(
        &mut self,
        canvas: &mut Canvas,
        name: &'static str,
        row: Rect,
        on: bool,
        action: Action,
    ) {
        let theme = self.theme;
        let area = rect(
            row.right() - 16.0 - 38.0,
            row.y + (row.height - 22.0) / 2.0,
            38.0,
            22.0,
        );
        let hover = self.hover(canvas, ("switch", name), row);
        let slide = self.motion.toggle(("slide", name), on, SMOOTH);
        let off = theme.text.alpha(0.16 + 0.06 * hover);
        canvas.fill(area, 11.0, off.mix(theme.primary, slide));
        let knob = rect(area.x + 3.0 + 16.0 * slide, area.y + 3.0, 16.0, 16.0);
        canvas.fill(knob, 8.0, Color::hex(0xffffff).mix(theme.on_primary, slide));
        self.on_click(canvas, row, action);
    }

    pub fn draw_slider(&mut self, canvas: &mut Canvas, area: Rect, value: f32, action: Action) {
        let theme = self.theme;
        let track = rect(area.x, area.y + area.height / 2.0 - 2.0, area.width, 4.0);
        let around = area
            .inset(-8.0)
            .intersect(&rect(0.0, area.y, WIDTH, area.height));
        let hover = self.hover(canvas, "slider", around);
        canvas.fill(track, 2.0, theme.text.alpha(0.14));
        let filled = rect(track.x, track.y, track.width * value, track.height);
        canvas.fill(filled, 2.0, theme.primary);
        let radius = 8.0 + hover;
        let (x, y) = (filled.right() - radius, track.y + 2.0 - radius);
        let knob = rect(x, y, 2.0 * radius, 2.0 * radius);
        canvas.fill(knob, radius, theme.primary);
        self.on_click(canvas, around, action);
    }

    /// Choices next to each other, with a highlight that glides to the chosen one.
    pub fn draw_segments(
        &mut self,
        canvas: &mut Canvas,
        area: Rect,
        labels: &[(&str, Action)],
        chosen: usize,
    ) {
        let theme = self.theme;
        let width = area.width / labels.len() as f32;
        canvas.fill(area, ROUND, theme.control);
        let x = self.motion.follow(
            ("segment", labels[0].0),
            area.x + width * chosen as f32,
            SMOOTH,
        );
        let highlight = rect(x, area.y, width, area.height).inset(3.0);
        canvas.fill(highlight, 6.5, theme.raised);
        if !theme.dark {
            canvas.stroke(highlight, 6.5, theme.outline.fade(0.8), 1.0);
        }
        for (index, (label, action)) in labels.iter().enumerate() {
            let cell = rect(area.x + width * index as f32, area.y, width, area.height);
            let hover = self.hover(canvas, ("cell", *label), cell);
            let covered = 1.0 - ((cell.x - x).abs() / width).min(1.0);
            let color = theme
                .secondary
                .mix(theme.text, hover)
                .mix(theme.accent, covered);
            let style = if index == chosen {
                Style::LabelMedium
            } else {
                Style::Label
            };
            canvas.text(label, style, cell, Align::Center, color);
            self.on_click(canvas, cell, action.clone());
        }
    }

    /// Keys side by side that end at `right`. Returns where they start.
    pub fn draw_keys(
        &self,
        canvas: &mut Canvas,
        keys: &[&str],
        right: f32,
        middle: f32,
        height: f32,
    ) -> f32 {
        let theme = self.theme;
        let mut x = right;
        for key in keys.iter().rev() {
            let style = match height {
                ..24.0 => Style::Caption,
                ..34.0 => Style::Label,
                _ => Style::Heading,
            };
            let width = (canvas.layout(key, style, 100.0, 1).width + height * 0.5).max(height);
            x -= width;
            let area = rect(x, middle - height / 2.0, width, height);
            let radius = height * 0.22;
            // The edge below makes them look like keys.
            if theme.dark {
                let edge = Color::hex(0).alpha(0.35);
                canvas.fill(area.offset(0.0, 1.0), radius, edge);
            } else {
                let edge = area.inset(-0.8);
                let edge = rect(edge.x, edge.y, edge.width, edge.height + 0.8);
                canvas.fill(edge, radius + 0.8, theme.text.alpha(0.17));
            }
            canvas.fill(area, radius, theme.raised);
            canvas.text(key, style, area, Align::Center, theme.secondary);
            x -= height * 0.18;
        }
        x + height * 0.18
    }

    /// Thin scrollbar at the right edge that grows when the mouse comes close.
    pub fn draw_scrollbar(&mut self, canvas: &mut Canvas, area: Rect, scroll: f32, height: f32) {
        if height <= area.height + 1.0 {
            return;
        }
        let track = rect(area.right() - 10.0, area.y + 6.0, 10.0, area.height - 14.0);
        let length = (track.height * area.height / height).max(32.0);
        let progress = (scroll / (height - area.height)).clamp(0.0, 1.0);
        let y = track.y + (track.height - length) * progress;
        let dragging = matches!(self.drag, Some(Drag::Scrollbar(..)));
        let near = self.is_over(canvas, track) || dragging;
        let grow = self
            .motion
            .toggle(("scrollbar", self.view as u8), near, FAST);
        let width = 2.5 + 3.0 * grow;
        let thumb = rect(track.right() - 2.0 - width, y, width, length);
        canvas.fill(
            thumb,
            width / 2.0,
            self.theme.text.alpha(0.16 + 0.24 * grow),
        );
        self.on_click(canvas, track, Action::Nothing);
        self.on_click(
            canvas,
            rect(track.x, y, track.width, length),
            Action::Scrollbar,
        );
    }

    /// Shows `text` as a tip once the mouse has rested on `area`.
    pub fn explain(&mut self, canvas: &Canvas, area: Rect, text: &'static str) {
        if !text.is_empty() && self.is_over(canvas, area) {
            let (x, y) = canvas.offset();
            self.tip = Some(Tip {
                area: area.offset(x, y),
                text,
            });
        }
    }

    pub fn draw_tip(&mut self, canvas: &mut Canvas) {
        let theme = self.theme;
        let Some(tip) = self.tip.clone().filter(|_| self.tip_visible) else {
            return;
        };
        let appear = self.motion.approach("tip", 0.0, 1.0, FAST);
        let width = canvas.layout(tip.text, Style::Caption, 200.0, 1).width + 18.0;
        let x = (tip.area.x + (tip.area.width - width) / 2.0).clamp(8.0, WIDTH - width - 8.0);
        let below = tip.area.bottom() + 6.0;
        let y = if below + 34.0 > HEIGHT {
            tip.area.y - 32.0
        } else {
            below
        };
        let area = rect(x, y, width, 26.0);
        let opacity = canvas.opacity;
        canvas.opacity *= appear;
        canvas.fill(area, 7.0, theme.ink);
        canvas.text(tip.text, Style::Caption, area, Align::Center, theme.on_ink);
        canvas.opacity = opacity;
    }
}
