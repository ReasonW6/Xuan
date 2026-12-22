//! Controls shared by the pages of the panel.

use super::app::{Action, App, Focus};
use super::canvas::{Align, Canvas, Rect, Style, rect};
use super::motion::{FAST, SMOOTH};

impl App {
    /// A text field. `inset` leaves room for an icon on the left.
    pub fn draw_field(
        &mut self,
        canvas: &mut Canvas,
        focus: Focus,
        area: Rect,
        placeholder: &str,
        inset: f32,
    ) {
        let theme = self.theme;
        let focused = self.focus == Some(focus) && self.menu.is_none();
        let hover = self.hover(canvas, focus, area);
        let glow = self.motion.toggle(("focus", focus), focused, FAST);
        canvas.fill(area, 6.0, theme.control.mix(theme.card_hover, hover * 0.6));
        canvas.stroke(
            area,
            6.0,
            theme.control_edge.mix(theme.accent.alpha(0.75), glow),
            1.0,
        );
        self.on_click(canvas, area, Action::Edit(focus));

        let caret_visible = self.caret_visible;
        let Some(field) = self.field(focus) else {
            return;
        };
        let field = field.clone();
        let inner = rect(
            area.x + inset,
            area.y,
            area.width - inset - 10.0,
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
        let left = inner.x - (caret - inner.width + 2.0).max(0.0);
        let (x, y) = canvas.offset();
        self.text_layouts.push((focus, layout.clone(), left + x));
        let line = rect(left, inner.y + (inner.height - 20.0) / 2.0, 0.0, 20.0);
        canvas.clip(
            rect(inner.x - 1.0, inner.y, inner.width + 3.0, inner.height),
            |canvas| {
                if let Some((start, end)) = field.selection_units().filter(|_| focused) {
                    let (start, end) = (layout.position(start).0, layout.position(end).0);
                    let selection = rect(left + start, line.y, end - start, line.height);
                    canvas.fill(selection, 2.0, theme.accent.alpha(0.35));
                }
                canvas.draw_layout(&layout, left, line.y, theme.text);
                if !field.composition.is_empty() {
                    let (start, end) = field.composition_units();
                    let (start, end) = (layout.position(start).0, layout.position(end).0);
                    canvas.fill(
                        rect(left + start, line.bottom() - 1.0, end - start, 1.0),
                        0.0,
                        theme.text,
                    );
                }
                if focused && caret_visible {
                    canvas.fill(rect(left + caret, line.y + 1.0, 1.4, 18.0), 0.7, theme.text);
                }
            },
        );
        if focused {
            self.caret = Some(rect(left + caret + x, line.y + y, 1.0, line.height));
        }
    }

    pub fn draw_button(
        &mut self,
        canvas: &mut Canvas,
        area: Rect,
        label: &str,
        primary: bool,
        action: Action,
    ) {
        let theme = self.theme;
        let hover = self.hover(canvas, ("button", label), area);
        let pressed = self.pressed.as_ref() == Some(&action);
        let press = self.motion.toggle(("press", label), pressed, FAST);
        if primary {
            canvas.fill(
                area,
                6.0,
                theme.accent.alpha(1.0 - 0.1 * hover - 0.12 * press),
            );
            canvas.text(label, Style::Body, area, Align::Center, theme.on_accent);
        } else {
            canvas.fill(
                area,
                6.0,
                theme.control.mix(theme.card_hover, hover * (1.0 - press)),
            );
            canvas.stroke(area, 6.0, theme.control_edge, 1.0);
            canvas.text(
                label,
                Style::Body,
                area,
                Align::Center,
                theme.text.fade(1.0 - 0.3 * press),
            );
        }
        self.on_click(canvas, area, action);
    }

    pub fn draw_icon_button(
        &mut self,
        canvas: &mut Canvas,
        area: Rect,
        icon: char,
        style: Style,
        action: Action,
    ) {
        let theme = self.theme;
        let hover = self.hover(canvas, (icon, area.y.to_bits()), area);
        canvas.fill(area, 6.0, theme.hover.fade(hover * 1.4));
        canvas.icon(icon, style, area, theme.secondary.mix(theme.text, hover));
        self.on_click(canvas, area, action);
    }

    /// An on/off switch at the right end of `row`.
    pub fn draw_switch(&mut self, canvas: &mut Canvas, row: Rect, on: bool, action: Action) {
        let theme = self.theme;
        let area = rect(
            row.right() - 54.0,
            row.y + (row.height - 20.0) / 2.0,
            40.0,
            20.0,
        );
        let hover = self.hover(canvas, ("switch", row.y.to_bits()), row);
        let slide = self.motion.toggle(("slide", row.y.to_bits()), on, SMOOTH);
        canvas.fill(area, 10.0, theme.control.fade(1.0 - slide));
        canvas.stroke(area, 10.0, theme.tertiary.fade(1.0 - slide), 1.0);
        canvas.fill(area, 10.0, theme.accent.fade(slide));
        let size = 12.0 + 2.0 * hover;
        let center = area.x + 10.0 + 20.0 * slide;
        let knob = rect(
            center - size / 2.0,
            area.y + (20.0 - size) / 2.0,
            size,
            size,
        );
        canvas.fill(
            knob,
            size / 2.0,
            theme.secondary.mix(theme.on_accent, slide),
        );
        self.on_click(canvas, row, action);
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
        canvas.fill(area, 6.0, theme.control.fade(0.7));
        canvas.stroke(area, 6.0, theme.control_edge, 1.0);
        let x = self.motion.follow(
            ("segment", labels[0].0),
            area.x + width * chosen as f32,
            SMOOTH,
        );
        let highlight = rect(x, area.y, width, area.height).inset(3.0);
        canvas.fill(highlight, 4.0, theme.accent);
        for (index, (label, action)) in labels.iter().enumerate() {
            let cell = rect(area.x + width * index as f32, area.y, width, area.height);
            let hover = self.hover(canvas, ("cell", *label), cell);
            let covered = 1.0 - ((cell.x - x).abs() / width).min(1.0);
            let color = theme
                .secondary
                .mix(theme.text, hover)
                .mix(theme.on_accent, covered);
            canvas.text(label, Style::Body, cell, Align::Center, color);
            self.on_click(canvas, cell, action.clone());
        }
    }

    /// Thin scrollbar at the right edge that grows when the mouse comes close.
    pub fn draw_scrollbar(&mut self, canvas: &mut Canvas, area: Rect, scroll: f32, height: f32) {
        if height <= area.height + 1.0 {
            return;
        }
        let track = rect(area.right() - 12.0, area.y + 2.0, 12.0, area.height - 8.0);
        let length = (track.height * area.height / height).max(28.0);
        let progress = (scroll / (height - area.height)).clamp(0.0, 1.0);
        let y = track.y + (track.height - length) * progress;
        let dragging = matches!(self.drag, Some(super::app::Drag::Scrollbar(..)));
        let near = self.is_over(canvas, track) || dragging;
        let grow = self
            .motion
            .toggle(("scrollbar", self.view as u8), near, FAST);
        let width = 2.5 + 3.5 * grow;
        let thumb = rect(track.right() - 3.0 - width, y, width, length);
        canvas.fill(
            thumb,
            width / 2.0,
            self.theme.tertiary.fade(0.55 + 0.35 * grow),
        );
        self.on_click(canvas, track, Action::Nothing);
        self.on_click(
            canvas,
            rect(track.x, y, track.width, length),
            Action::Scrollbar,
        );
    }
}
