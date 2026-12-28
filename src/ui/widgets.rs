//! Controls shared by the pages of the panel.

use std::borrow::Cow;
use std::hash::Hash;

use super::app::{Action, App, Drag, Focus, View};
use super::canvas::{Align, Canvas, Color, Rect, Style, rect};
use super::fluent;
use super::frame::BORDER;
use super::icons::Icon;
use super::liquid::{Glass, Rest, TabRow, smooth};
use super::motion::{FAST, SMOOTH};

/// Distance of everything from the left and right edge of the panel.
pub const MARGIN: f32 = 12.0;
/// Half the size of the knob of a slider. Its middle never gets closer to the ends.
pub const KNOB: f32 = 8.0;
/// Space for the arrow of a tab that opens a menu.
pub const OPENS: f32 = 17.0;
/// How far the groove of glass tabs reaches around them.
pub const GROOVE: f32 = 3.0;
/// Width of the line where text is typed.
pub const CARET: f32 = 1.0;
/// Height of the buttons at the bottom of pages and dialogs.
pub const BUTTON: f32 = 36.0;

#[derive(Clone, Copy, PartialEq)]
pub enum Button {
    Primary,
    Danger,
    Plain,
    /// Lies on the background itself, where an edge has to be stronger to be seen.
    Loose,
    /// There is nothing to do for it now.
    Off,
}

pub struct Tab {
    pub label: String,
    pub area: Rect,
    pub action: Action,
    /// Space to the left and right of the label.
    pub padding: f32,
    /// Opens a menu.
    pub opens: bool,
}

/// Explains a button after the mouse rested on it for a moment.
#[derive(Clone, PartialEq)]
pub struct Tip {
    pub area: Rect,
    pub text: Cow<'static, str>,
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
        let resting = theme.outline.fade(1.5 + 0.7 * hover);
        let round = theme.round;
        // The search always has the focus, so showing that would only be noise.
        if focus == Focus::Search && theme.glass {
            let has_text = !self.search.display().is_empty();
            self.glass_field(canvas, "search", area, has_text);
        } else if theme.fluent {
            // In a pinned panel beside the window that is used, nothing can be typed.
            let is_typing = focused && self.blinks;
            self.draw_fluent_field(canvas, focus, area, (hover, is_typing));
        } else if focus == Focus::Search {
            canvas.fill(area, round, theme.sheet.mix(theme.sheet_hover, hover * 0.5));
            canvas.stroke(area, round, resting, 1.0);
        } else {
            canvas.fill(area, round, theme.field);
            canvas.stroke(area, round, resting, 1.0);
            let line = self.motion.toggle(("focus", focus), focused, FAST);
            canvas.stroke(area, round, theme.primary.fade(line), 1.5);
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
                inner,
                Align::Start,
                theme.tertiary,
            );
        }
        let layout = canvas.layout(&text, Style::Body, 100_000.0, 1);
        let caret = layout.position(field.caret_unit()).0;
        // Long text scrolls so that the caret stays visible.
        let start = inner.x - (caret - inner.width + CARET).max(0.0);
        let (x, y) = canvas.offset();
        let height = Style::Body.line_height();
        let line = rect(start, inner.y + (inner.height - height) / 2.0, 0.0, height);
        self.text_layouts
            .push((focus, layout.clone(), (start + x, line.y + y)));
        canvas.clip(
            rect(inner.x - 4.0, inner.y, inner.width + 6.0, inner.height),
            |canvas| {
                if let Some((from, to)) = field.selection_units().filter(|_| focused) {
                    let (from, to) = (layout.position(from).0, layout.position(to).0);
                    let selection = rect(start + from, line.y, to - from, line.height);
                    canvas.fill(selection, 3.0, theme.primary.alpha(0.3));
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
                    // Before the first character there is room for some distance.
                    let shift = if caret == 0.0 { 3.0 } else { -0.5 };
                    let caret = rect(start + caret - shift, line.y + 2.0, CARET, 17.0);
                    canvas.fill(canvas.snap(caret), 0.5, theme.accent);
                }
            },
        );
        if focused {
            self.caret = Some(rect(start + caret + x, line.y + y, 1.0, line.height));
        }
    }

    /// The key that does the same can follow the label after a tab.
    pub fn draw_button(
        &mut self,
        canvas: &mut Canvas,
        area: Rect,
        label: &str,
        kind: Button,
        action: Action,
    ) {
        let theme = self.theme;
        if theme.glass {
            return self.draw_glass_button(canvas, area, label, kind, action);
        }
        if theme.fluent {
            return self.draw_fluent_button(canvas, area, label, kind, action);
        }
        let hover = self.hover(canvas, ("button", label), area);
        let pressed = self.pressed.as_ref() == Some(&action);
        let press = self.motion.toggle(("press", label), pressed, FAST);
        let (fill, color) = match kind {
            Button::Primary => (theme.primary, theme.on_primary),
            Button::Danger => (theme.danger_fill, Color::hex(0xffffff)),
            // White lies on everything, but only a hint of it in the dark.
            Button::Plain | Button::Loose if theme.dark => (theme.sheet, theme.text),
            Button::Plain | Button::Loose => (theme.raised, theme.text),
            Button::Off => (
                theme.sheet,
                theme.text.alpha(if theme.dark { 0.36 } else { 0.46 }),
            ),
        };
        let round = theme.round;
        if kind == Button::Off {
            canvas.stroke(area, round, theme.outline.fade(1.5), 1.0);
            draw_button_label(canvas, label, Style::LabelMedium, area, color);
            return;
        }
        let lighter = Color::hex(0xffffff).alpha(0.1 * hover * (1.0 - press));
        canvas.fill(area, round, fill.mix(theme.text, 0.1 * press));
        let is_quiet = matches!(kind, Button::Plain | Button::Loose);
        if is_quiet {
            canvas.fill(area, round, theme.hover.fade(hover * (1.0 - press)));
            let strength = if kind == Button::Loose && !theme.dark {
                2.3
            } else {
                1.5
            };
            let line = theme.outline.fade(strength + 0.7 * hover);
            canvas.stroke(area, round, line, 1.0);
        } else {
            canvas.fill(area, round, lighter);
        }
        let style = if is_quiet {
            Style::Label
        } else {
            Style::LabelMedium
        };
        draw_button_label(canvas, label, style, area, color);
        self.on_click(canvas, area, action);
    }

    fn draw_glass_button(
        &mut self,
        canvas: &mut Canvas,
        area: Rect,
        label: &str,
        kind: Button,
        action: Action,
    ) {
        let theme = self.theme;
        let white = Color::hex(0xffffff);
        let (glass, style, color) = match kind {
            Button::Off => {
                canvas.fill(area, theme.round, theme.control);
                let color = theme.text.alpha(0.4);
                draw_button_label(canvas, label, Style::LabelMedium, area, color);
                return;
            }
            Button::Primary => (Glass::Colored(theme.primary), Style::LabelMedium, white),
            Button::Danger => (Glass::Colored(theme.danger_fill), Style::LabelMedium, white),
            Button::Plain | Button::Loose => (Glass::Clear(0.6), Style::Label, theme.text),
        };
        let place = (area, kind == Button::Loose);
        let pose = self.glass_button(canvas, ("button", label), place, glass, &action);
        pose.draw(canvas, |canvas| {
            draw_button_label(canvas, label, style, area, color);
        });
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
        // A button stays lit as long as its menu is open.
        let owner = self.menu.as_ref().and_then(|menu| menu.owner);
        let is_open = owner.is_some_and(|id| action == Action::EntryMenu(id));
        let hover = if is_open { 1.0 } else { hover };
        self.explain(canvas, area, tip);
        let (fill, color) = if icon == Icon::Delete && !theme.fluent {
            (theme.danger.alpha(0.12), theme.danger)
        } else {
            (theme.subtle, theme.lit)
        };
        // Small ones are close together and to the text above them.
        let is_small = area.width < 30.0;
        let lit = area.inset(if is_small { 1.5 } else { 0.0 });
        canvas.fill(lit, theme.round_icon(is_small), fill.fade(hover));
        canvas.icon(icon, 16.0, area, theme.icon.mix(color, hover));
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
        self.draw_header_switch(canvas, area, (icon, 20.0), tip, false, action);
    }

    /// Keeps the panel open next to other windows.
    pub fn draw_panel_pin(&mut self, canvas: &mut Canvas, area: Rect) {
        let on = self.is_pinned;
        let tip = if on { "取消固定" } else { "固定面板" };
        let icon = (Icon::Pin, 18.0);
        self.draw_header_switch(canvas, area, icon, tip, on, Action::PinPanel);
    }

    /// A button in the header that stays lit while it is `on`.
    fn draw_header_switch(
        &mut self,
        canvas: &mut Canvas,
        area: Rect,
        (icon, size): (Icon, f32),
        tip: &'static str,
        on: bool,
        action: Action,
    ) {
        let theme = self.theme;
        let hover = self.hover(canvas, ("header", icon), area);
        let filled = self.motion.toggle(("header on", icon), on, SMOOTH);
        self.explain(canvas, area, tip);
        let lit = hover.max(filled);
        let color = theme.icon.mix(theme.lit, lit);
        let draw = |canvas: &mut Canvas| {
            canvas.switch_icon(icon, size, area, [color, theme.accent], filled);
        };
        if theme.glass {
            let glass = Glass::Clear(0.6);
            let place = (area, true);
            let pose = self.glass_button(canvas, ("header", icon), place, glass, &action);
            pose.draw(canvas, draw);
        } else {
            canvas.fill(area, theme.round, theme.subtle.fade(lit));
            draw(canvas);
        }
        self.on_click(canvas, area, action);
    }

    /// The star of an entry, filled for favorites.
    pub fn draw_star(&mut self, canvas: &mut Canvas, area: Rect, id: i64, favorite: bool) {
        let tip = if favorite {
            "取消收藏\tCtrl+D"
        } else {
            "收藏\tCtrl+D"
        };
        let action = Action::ToggleFavorite(id);
        let look = (Icon::Star, self.theme.star);
        self.draw_entry_switch(canvas, area, id, look, (favorite, tip), action);
    }

    /// The pin of an entry, filled for those that stay on top.
    pub fn draw_pin(&mut self, canvas: &mut Canvas, area: Rect, id: i64, pinned: bool) {
        let tip = if pinned {
            "取消置顶\tCtrl+P"
        } else {
            "置顶\tCtrl+P"
        };
        let look = (Icon::Pin, self.theme.accent);
        self.draw_entry_switch(canvas, area, id, look, (pinned, tip), Action::TogglePin(id));
    }

    /// Something about an entry that is on or off, and the tip for that case.
    fn draw_entry_switch(
        &mut self,
        canvas: &mut Canvas,
        area: Rect,
        id: i64,
        (icon, color): (Icon, Color),
        (on, tip): (bool, &'static str),
        action: Action,
    ) {
        let theme = self.theme;
        let hover = self.hover(canvas, ("switch", icon, id), area);
        let is_in_header = area.y < self.frame.header().bottom();
        let filled = self
            .motion
            .toggle(("filled", icon, id, is_in_header), on, SMOOTH);
        // The key only works in the list, for the entry that is chosen.
        let has_key =
            self.view == View::List && self.selected_entry().is_some_and(|entry| entry.id == id);
        let (name, _) = tip.split_once('\t').unwrap_or((tip, ""));
        self.explain(canvas, area, if has_key { tip } else { name });
        let is_small = area.width < 30.0;
        let lit = area.inset(if is_small { 1.5 } else { 0.0 });
        canvas.fill(lit, theme.round_icon(is_small), theme.subtle.fade(hover));
        let line = theme.icon.mix(theme.lit, hover).mix(color, filled);
        canvas.switch_icon(icon, 16.0, area, [line, color], filled);
        self.on_click(canvas, area, action);
    }

    /// Tabs with a pale blue slip behind the chosen one that glides along.
    pub fn draw_tabs(
        &mut self,
        canvas: &mut Canvas,
        name: &'static str,
        tabs: Vec<Tab>,
        chosen: usize,
    ) {
        if self.theme.glass {
            return self.draw_glass_tabs(canvas, name, tabs, chosen);
        }
        if self.theme.fluent {
            return self.draw_fluent_tabs(canvas, name, tabs, chosen);
        }
        let theme = self.theme;
        let target = tabs[chosen].area;
        let x = self.motion.follow((name, "x"), target.x, SMOOTH);
        let width = self.motion.follow((name, "width"), target.width, SMOOTH);
        let slip = rect(x, target.y, width, target.height);
        canvas.fill(slip, target.height / 2.0, theme.tinted);
        for (index, tab) in tabs.into_iter().enumerate() {
            let area = tab.area;
            let chosen = self
                .motion
                .toggle((name, "chosen", index), index == chosen, FAST);
            let hover = self.hover(canvas, (name, index), area);
            // It stays lit while its menu is open.
            let is_open = tab.opens && self.shows_groups();
            let open = self.motion.toggle((name, "open", index), is_open, FAST);
            canvas.fill(
                area,
                area.height / 2.0,
                theme.control.fade(open * (1.0 - chosen)),
            );
            let hover = hover.max(open);
            let color = theme
                .secondary
                .mix(theme.text, hover)
                .mix(theme.accent, chosen);
            let resting = theme.hover.fade(hover * (1.0 - chosen) * (1.0 - open));
            canvas.fill(area, area.height / 2.0, resting);
            let style = if chosen > 0.5 {
                Style::LabelMedium
            } else {
                Style::Label
            };
            draw_tab_label(canvas, &tab, style, is_open, color);
            // A little above and below as well, because tabs are small.
            let target = rect(area.x, area.y - 4.0, area.width, area.height + 8.0);
            self.on_click(canvas, target, tab.action);
        }
    }

    /// Tabs in a groove, apart from those that open a menu, which have their own, with a slip that becomes clear glass while it slides or is dragged.
    fn draw_glass_tabs(
        &mut self,
        canvas: &mut Canvas,
        name: &'static str,
        tabs: Vec<Tab>,
        chosen: usize,
    ) {
        let theme = self.theme;
        for part in tabs.chunk_by(|tab, next| tab.opens == next.opens) {
            let (first, last) = (part[0].area, part[part.len() - 1].area);
            let groove = rect(first.x, first.y, last.right() - first.x, first.height);
            canvas.fill(groove.inset(-GROOVE), theme.round, theme.control);
        }

        let is_held = |tab: &Tab| self.pressed.as_ref() == Some(&tab.action);
        let held = tabs.iter().position(is_held).filter(|_| self.interactive);
        if self.interactive {
            let (x, y) = canvas.offset();
            let place = |tab: &Tab| (tab.area.offset(x, y), tab.action.clone());
            self.tab_row = TabRow {
                tabs: tabs.iter().map(place).collect(),
                chosen,
            };
        }
        let dragged = held.and_then(|_| self.dragged_tab(canvas));
        let target = dragged.unwrap_or(tabs[chosen].area);
        let is_dragged = dragged.is_some();
        let is_held = is_dragged || held == Some(chosen);
        let slip = self.slide(canvas, name, (target, 0.0), is_held, is_dragged);

        let rest = 1.0 - slip.press;
        for (index, tab) in tabs.iter().enumerate() {
            let hover = self.hover(canvas, (name, index), tab.area);
            // It stays lit while its menu is open.
            let is_open = tab.opens && self.shows_groups();
            let open = self.motion.toggle((name, "open", index), is_open, FAST);
            let color = theme.secondary.mix(theme.text, hover.max(open));
            draw_tab_label(canvas, tab, Style::Label, is_open, color);
        }
        let (slip_color, name_color) = theme.chosen_tab();
        let rest_look = Rest {
            color: slip_color,
            strength: 0.0,
        };
        self.draw_slide(canvas, &slip, rest_look);
        // The name of the chosen one lies on the slip, and below the glass while it moves.
        if rest > 0.0 {
            let opacity = canvas.opacity;
            canvas.opacity *= smooth(0.0, 1.0, rest);
            let is_open = tabs[chosen].opens && self.shows_groups();
            canvas.clip(slip.area.inset(1.0), |canvas| {
                draw_tab_label(
                    canvas,
                    &tabs[chosen],
                    Style::LabelMedium,
                    is_open,
                    name_color,
                );
            });
            canvas.opacity = opacity;
        }
        for tab in tabs {
            let Rect {
                x,
                y,
                width,
                height,
            } = tab.area;
            self.on_click(canvas, rect(x, y - 4.0, width, height + 8.0), tab.action);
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
        if self.theme.glass {
            self.draw_glass_switch(canvas, name, row, on, &action);
            return self.on_click(canvas, row, action);
        }
        if self.theme.fluent {
            self.draw_fluent_switch(canvas, name, row, on, &action);
            return self.on_click(canvas, row, action);
        }
        let theme = self.theme;
        let area = rect(
            row.right() - 14.0 - 36.0,
            row.y + (row.height - 20.0) / 2.0,
            36.0,
            20.0,
        );
        let hover = self.hover(canvas, ("switch", name), row);
        let slide = self.motion.toggle(("slide", name), on, SMOOTH);
        let track = theme.track.fade(1.0 + 0.3 * hover);
        canvas.fill(area, 10.0, track.mix(theme.primary, slide));
        let knob = rect(area.x + 3.0 + 16.0 * slide, area.y + 3.0, 14.0, 14.0);
        let color = Color::hex(0xffffff).mix(theme.on_primary, slide);
        canvas.fill(knob, 7.0, color);
        self.on_click(canvas, row, action);
    }

    pub fn draw_slider(&mut self, canvas: &mut Canvas, area: Rect, value: f32, action: Action) {
        let theme = self.theme;
        let track = rect(area.x, area.y + area.height / 2.0 - 2.0, area.width, 4.0);
        // The knob stays within the track.
        let at = track.x + KNOB + (track.width - 2.0 * KNOB) * value;
        let around = area
            .inset(-8.0)
            .intersect(&rect(0.0, area.y, self.frame.width, area.height));
        if theme.glass {
            self.draw_glass_slider(canvas, area, at, value);
            return self.on_click(canvas, around, action);
        }
        let hover = self.hover(canvas, "slider", around);
        if theme.fluent {
            self.draw_fluent_slider(canvas, track, hover, at);
            return self.on_click(canvas, around, action);
        }
        canvas.fill(track, 2.0, theme.text.alpha(0.14));
        let filled = rect(track.x, track.y, at - track.x, track.height);
        canvas.fill(filled, 2.0, theme.primary);
        let radius = KNOB + hover;
        let (x, y) = (at - radius, track.y + 2.0 - radius);
        let knob = rect(x, y, 2.0 * radius, 2.0 * radius);
        canvas.fill(knob, radius, theme.primary);
        self.on_click(canvas, around, action);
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
        let style = key_style(height);
        let mut x = right;
        for key in keys.iter().rev() {
            let width = key_width(canvas, key, height);
            x -= width;
            let area = rect(x, middle - height / 2.0, width, height);
            let radius = height * 0.22;
            if theme.fluent {
                // The letter is in the middle of what is seen.
                let area = canvas.snap(area);
                fluent::draw_key(canvas, &theme, area);
                canvas.text(key, style, area, Align::Center, theme.text);
                x -= height * KEY_GAP;
                continue;
            }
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
            if theme.dark {
                canvas.stroke(area, radius, theme.rim, 1.0);
            }
            canvas.text(key, style, area, Align::Center, theme.secondary);
            x -= height * KEY_GAP;
        }
        x + height * KEY_GAP
    }

    /// Thin scrollbar at the right edge that grows when the mouse comes close.
    pub fn draw_scrollbar(&mut self, canvas: &mut Canvas, area: Rect, scroll: f32, height: f32) {
        if height <= area.height + 1.0 {
            return;
        }
        // The edge of the panel itself is for changing its size.
        let top = area.y + 6.0;
        // A round corner is as well.
        let bottom = (area.bottom() - 8.0).min(self.frame.height - self.theme.corner);
        let track = rect(area.right() - BORDER - 10.0, top, 10.0, bottom - top);
        let length = (track.height * area.height / height).max(32.0);
        let (hidden, room) = (height - area.height, (track.height - length).max(1.0));
        if self.interactive {
            self.scroll_ratio = hidden / room;
        }
        let y = track.y + room * (scroll / hidden).clamp(0.0, 1.0);
        let dragging = matches!(self.drag, Some(Drag::Scrollbar(..)));
        let near = self.is_over(canvas, track) || dragging;
        let grow = self
            .motion
            .toggle(("scrollbar", self.view as u8), near, FAST);
        let width = 2.5 + 1.5 * grow;
        let thumb = rect(track.right() - width, y, width, length);
        canvas.fill(thumb, width / 2.0, self.theme.text.alpha(0.24 + 0.2 * grow));
        self.on_click(canvas, track, Action::Nothing);
        self.on_click(
            canvas,
            rect(track.x, y, track.width, length),
            Action::Scrollbar,
        );
    }

    /// Shows `text` as a tip once the mouse has rested on `area`.
    pub fn explain(&mut self, canvas: &Canvas, area: Rect, text: impl Into<Cow<'static, str>>) {
        let text = text.into();
        if text.is_empty() {
            return;
        }
        let (x, y) = canvas.offset();
        let place = area.offset(x, y);
        self.explained.push(place.intersect(&self.clip));
        if self.is_over(canvas, area) {
            self.tip = Some(Tip { area: place, text });
        }
    }

    pub fn draw_tip(&mut self, canvas: &mut Canvas) {
        let theme = self.theme;
        let Some(tip) = self.tip.clone().filter(|_| self.tip_visible) else {
            return;
        };
        let appear = self.motion.approach("tip", 0.0, 1.0, FAST);
        // The key that does the same follows behind a tab.
        let (text, key) = tip.text.split_once('\t').unwrap_or((&tip.text, ""));
        let mut length = |text| canvas.layout(text, Style::Caption, 200.0, 1).width;
        let (before, behind) = (length(text), length(key));
        let width = before + behind + if key.is_empty() { 18.0 } else { 27.0 };
        let x = (tip.area.x + (tip.area.width - width) / 2.0)
            .clamp(8.0, self.frame.width - width - 8.0);
        let below = tip.area.bottom() + 6.0;
        let y = if below + 34.0 > self.frame.height {
            tip.area.y - 32.0
        } else {
            below
        };
        let area = rect(x, y, width, 26.0);
        let opacity = canvas.opacity;
        canvas.opacity *= appear;
        let (ink, faint) = if theme.glass {
            theme.float_shadow(canvas, area, theme.round, 0.7);
            canvas.glass(&theme.floating(area, theme.round, self.frame.full()));
            (theme.text, theme.secondary)
        } else {
            let round = theme.round.min(6.0);
            canvas.shadow(area.offset(0.0, 2.0), round, 8.0, theme.shade * 0.6);
            canvas.fill(area, round, theme.tip);
            canvas.stroke(area, round, theme.ink_rim, 1.0);
            (theme.on_ink, theme.on_ink.alpha(0.78))
        };
        let line = rect(area.x + 9.0, area.y, area.width - 18.0, area.height);
        canvas.text(text, Style::Caption, line, Align::Start, ink);
        canvas.text(key, Style::Caption, line, Align::End, faint);
        canvas.opacity = opacity;
    }
}

/// The text of a tab and the arrow of one that opens a menu.
pub fn draw_tab_label(canvas: &mut Canvas, tab: &Tab, style: Style, is_open: bool, color: Color) {
    let area = tab.area;
    let mut text = area;
    if tab.opens {
        // A long name ends before the arrow.
        text.x += tab.padding;
        text.width -= OPENS + 2.0 * tab.padding;
        // It keeps its distance to the text, however wide the tab is.
        let x = area.right() - tab.padding - OPENS + 3.5;
        let arrow = rect(x, area.y + 0.5, 13.0, area.height);
        let icon = if is_open { Icon::Up } else { Icon::Down };
        canvas.icon(icon, 13.0, arrow, color);
    }
    canvas.text(&tab.label, style, text, Align::Center, color);
}

/// Space between keys compared to their height.
const KEY_GAP: f32 = 0.24;

fn key_style(height: f32) -> Style {
    match height {
        ..24.0 => Style::Caption,
        _ => Style::Label,
    }
}

fn key_width(canvas: &mut Canvas, key: &str, height: f32) -> f32 {
    let text = canvas.layout(key, key_style(height), 100.0, 1);
    // Single letters and arrows are equally wide.
    let least = if height < 24.0 { height * 1.2 } else { height };
    (text.width + height * 0.5).max(least)
}

/// A small dot between two facts in a line, with its left side at `x`.
pub fn draw_dot(canvas: &Canvas, x: f32, middle: f32, color: Color) {
    canvas.fill(rect(x, middle - 1.0, 2.0, 2.0), 1.0, color);
}

/// The text of a button and, less strong, the key that does the same.
pub fn draw_button_label(canvas: &mut Canvas, label: &str, style: Style, area: Rect, color: Color) {
    if let Some((label, key)) = label.split_once('\t') {
        const SPACE: f32 = 7.0;
        let width = canvas.layout(label, style, area.width, 1).width;
        let whole = width + SPACE + canvas.layout(key, Style::Caption, area.width, 1).width;
        let line = area.offset((area.width - whole) / 2.0, 0.0);
        let line = rect(canvas.snap(line).x, line.y, line.width, line.height);
        canvas.text(label, style, line, Align::Start, color);
        let line = line.offset(width + SPACE, 0.0);
        canvas.text(key, Style::Caption, line, Align::Start, color.fade(0.9));
    } else {
        canvas.text(label, style, area, Align::Center, color);
    }
}

/// Width of keys that [`App::draw_keys`] draws side by side.
pub fn keys_width(canvas: &mut Canvas, keys: &[&str], height: f32) -> f32 {
    let keys = keys
        .iter()
        .map(|key| key_width(canvas, key, height) + height * KEY_GAP);
    keys.sum::<f32>() - height * KEY_GAP
}
