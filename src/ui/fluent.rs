//! The material that looks like Windows itself, with the controls of WinUI 3.
//!
//! Its colors are the brushes in `Common_themeresources_any.xaml` of WinUI. They are mostly black or
//! white with some opacity, so that they fit on acrylic. The blue is the accent color that the user
//! has chosen in the settings of Windows. Edges of controls have a stronger line at one end, as if
//! light fell on them from above.

use super::app::{Action, App, Drag, Focus};
use super::canvas::{Canvas, Color, Rect, Style, rect};
use super::icons::Icon;
use super::motion::{FAST, SMOOTH};
use super::theme::Theme;
use super::widgets::{Button, Tab, draw_button_label, draw_tab_label};
use crate::win::read_registry_bytes;

const ACCENT: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\Accent";
/// How round controls are, and larger surfaces such as dialogs.
const CONTROL: f32 = 4.0;
const SURFACE: f32 = 8.0;
/// The mark beside what is chosen: its width, and its length beside a single line.
const PILL: (f32, f32) = (3.0, 16.0);

const WHITE: Color = Color::hex(0xffffff);
const BLACK: Color = Color::hex(0);

/// The accent color of Windows in the shades that it has made of it.
pub struct Accent {
    /// From the lightest to the darkest, with the color itself in the middle.
    shades: [Color; 7],
}

impl Accent {
    /// The one that the user has chosen, or the blue that Windows comes with.
    pub fn of_windows() -> Self {
        let palette = read_registry_bytes(ACCENT, "AccentPalette");
        let shades = palette.and_then(|palette| shades(&palette));
        Self {
            shades: shades.unwrap_or_else(|| {
                [
                    0x99ebff, 0x4cc2ff, 0x0091f8, 0x0078d4, 0x0067c0, 0x003e92, 0x001a68,
                ]
                .map(Color::hex)
            }),
        }
    }

    /// Behind something, and what is written on it.
    fn fill(&self, dark: bool) -> (Color, Color) {
        if dark {
            (self.shades[1], BLACK)
        } else {
            (self.shades[4], WHITE)
        }
    }

    fn text(&self, dark: bool) -> Color {
        self.shades[if dark { 0 } else { 5 }]
    }
}

/// Reads the palette, which has red, green, blue and an unused byte for each shade.
fn shades(palette: &[u8]) -> Option<[Color; 7]> {
    let mut shades = [WHITE; 7];
    for (index, shade) in shades.iter_mut().enumerate() {
        let part = palette.get(4 * index..4 * index + 3)?;
        let channel = |index: usize| u32::from(part[index]);
        *shade = Color::hex(channel(0) << 16 | channel(1) << 8 | channel(2));
    }
    Some(shades)
}

/// The line around a control.
struct Edge {
    side: Color,
    /// At the end that is stronger.
    end: Color,
    is_end_above: bool,
}

impl Theme {
    pub fn into_fluent(self, tint: f32, accent: &Accent) -> Self {
        let (primary, on_primary) = accent.fill(self.dark);
        let accent = accent.text(self.dark);
        let shape = Self {
            fluent: true,
            slip: CONTROL,
            inner: 3.0,
            tile: CONTROL,
            emblem: SURFACE,
            card: CONTROL,
            round: CONTROL,
            accent,
            primary,
            on_primary,
            ink_accent: accent,
            ring: primary,
            ..self
        };
        let mut theme = if self.dark {
            let surface = Color::hex(0x2c2c2c);
            Self {
                text: WHITE,
                secondary: WHITE.alpha(0.773),
                tertiary: WHITE.alpha(0.6),
                icon: WHITE.alpha(0.773),
                tinted: primary.alpha(0.17),
                found: primary.alpha(0.36),
                chosen: WHITE.alpha(0.07),
                ink: surface,
                on_ink: WHITE,
                tip: surface,
                ink_rim: Color::hex(0x757575).alpha(0.4),
                hover: WHITE.alpha(0.059),
                subtle: WHITE.alpha(0.059),
                lit: WHITE,
                control: WHITE.alpha(0.059),
                control_hover: WHITE.alpha(0.082),
                sheet: WHITE.alpha(0.051),
                sheet_hover: WHITE.alpha(0.082),
                edge: BLACK.alpha(0.1),
                well: WHITE.alpha(0.043),
                raised: WHITE.alpha(0.082),
                field: WHITE.alpha(0.059),
                divider: WHITE.alpha(0.082),
                outline: WHITE.alpha(0.07),
                surface,
                rim: Color::hex(0x757575).alpha(0.4),
                veil: BLACK.alpha(0.3),
                shade: 0.4,
                danger: Color::hex(0xff99a4),
                danger_fill: Color::hex(0xc42b1c),
                backdrop: surface.alpha(tint),
                pane: surface,
                ..shape
            }
        } else {
            let surface = Color::hex(0xf9f9f9);
            let text = Color::hex(0x1b1b1b);
            Self {
                text,
                secondary: BLACK.alpha(0.62),
                tertiary: BLACK.alpha(0.56),
                icon: BLACK.alpha(0.62),
                tinted: primary.alpha(0.12),
                found: primary.alpha(0.26),
                chosen: WHITE.alpha(0.8),
                ink: surface,
                on_ink: text,
                tip: surface,
                ink_rim: BLACK.alpha(0.09),
                hover: BLACK.alpha(0.035),
                subtle: BLACK.alpha(0.035),
                lit: text,
                control: WHITE.alpha(0.7),
                control_hover: Color::hex(0xf9f9f9).alpha(0.5),
                sheet: WHITE.alpha(0.7),
                sheet_hover: Color::hex(0xf9f9f9).alpha(0.5),
                edge: BLACK.alpha(0.059),
                well: BLACK.alpha(0.035),
                raised: WHITE,
                field: WHITE.alpha(0.7),
                divider: BLACK.alpha(0.059),
                outline: BLACK.alpha(0.059),
                surface,
                rim: BLACK.alpha(0.09),
                veil: BLACK.alpha(0.3),
                shade: 0.15,
                danger: Color::hex(0xc42b1c),
                danger_fill: Color::hex(0xc42b1c),
                backdrop: surface.alpha(tint),
                pane: surface,
                ..shape
            }
        };
        theme.color_words();
        theme
    }

    fn edge_of_control(&self) -> Edge {
        if self.dark {
            Edge {
                side: WHITE.alpha(0.07),
                end: WHITE.alpha(0.094),
                is_end_above: true,
            }
        } else {
            Edge {
                side: BLACK.alpha(0.059),
                end: BLACK.alpha(0.161),
                is_end_above: false,
            }
        }
    }

    /// Around a control that is filled with a color.
    fn edge_on_color(&self) -> Edge {
        Edge {
            side: WHITE.alpha(0.078),
            end: BLACK.alpha(if self.dark { 0.137 } else { 0.4 }),
            is_end_above: false,
        }
    }

    /// Lines and fills that have to be seen, like those of a switch that is off.
    fn strong(&self) -> Color {
        if self.dark {
            WHITE.alpha(0.545)
        } else {
            BLACK.alpha(0.447)
        }
    }

    /// Something that cannot be used now.
    fn disabled(&self) -> Color {
        if self.dark {
            WHITE.alpha(0.365)
        } else {
            BLACK.alpha(0.361)
        }
    }

    /// Within a switch or a box that is off, at rest and below the mouse.
    fn hollow(&self, hover: f32) -> Color {
        let (rest, lit) = if self.dark {
            (BLACK.alpha(0.1), WHITE.alpha(0.043))
        } else {
            (BLACK.alpha(0.024), BLACK.alpha(0.059))
        };
        rest.mix(lit, hover)
    }
}

/// The line gets stronger within its last three pixels, in steps because all brushes are flat.
fn draw_edge(canvas: &mut Canvas, area: Rect, round: f32, edge: &Edge) {
    let steps = [(1.0, edge.end), (2.0, edge.side.mix(edge.end, 0.4))];
    let mut rest = area;
    for (height, color) in steps {
        let height = canvas.crisp(height).min(rest.height);
        let y = if edge.is_end_above {
            rest.y
        } else {
            rest.bottom() - height
        };
        let part = rect(area.x, y, area.width, height);
        rest.height -= height;
        if edge.is_end_above {
            rest.y += height;
        }
        canvas.clip(part, |canvas| canvas.stroke(area, round, color, 1.0));
    }
    canvas.clip(rest, |canvas| canvas.stroke(area, round, edge.side, 1.0));
}

fn circle((x, y): (f32, f32), radius: f32) -> Rect {
    rect(x - radius, y - radius, 2.0 * radius, 2.0 * radius)
}

/// The mark at the left end of what is chosen in a list.
pub fn draw_pill(canvas: &Canvas, area: Rect, color: Color) {
    // It gets longer beside high entries, and always ends well before their corners.
    let length = (area.height - 40.0).max(PILL.1).min(area.height);
    let y = area.y + (area.height - length) / 2.0;
    let pill = canvas.snap(rect(area.x, y, PILL.0, length));
    canvas.fill(pill, PILL.0 / 2.0, color);
}

/// A key, which looks like a button that nobody can press.
pub fn draw_key(canvas: &mut Canvas, theme: &Theme, area: Rect) {
    let round = CONTROL.min(area.height * 0.22);
    canvas.fill(area, round, theme.control);
    draw_edge(canvas, area, round, &theme.edge_of_control());
}

/// A dialog, whose buttons lie on a part of their own that begins at `buttons`.
pub fn draw_dialog_surface(canvas: &mut Canvas, theme: &Theme, area: Rect, buttons: f32) {
    let (page, bar) = if theme.dark {
        (Color::hex(0x2b2b2b), Color::hex(0x202020))
    } else {
        (WHITE, Color::hex(0xf3f3f3))
    };
    canvas.shadow(area.offset(0.0, 16.0), SURFACE, 36.0, theme.shade * 1.5);
    let above = rect(area.x, area.y, area.width, buttons - area.y);
    let below = rect(area.x, buttons, area.width, area.bottom() - buttons);
    for (part, color) in [(above, page), (below, bar)] {
        canvas.clip(part, |canvas| canvas.fill(area, SURFACE, color));
    }
    let line = rect(area.x, buttons, area.width, canvas.crisp(1.0));
    canvas.fill(canvas.snap(line), 0.0, theme.divider);
    canvas.stroke(area, SURFACE, theme.rim, 1.0);
}

impl App {
    pub fn draw_fluent_field(
        &mut self,
        canvas: &mut Canvas,
        focus: Focus,
        area: Rect,
        (hover, is_focused): (f32, bool),
    ) {
        let theme = self.theme;
        let area = canvas.snap(area);
        let focused = self.motion.toggle(("focus", focus), is_focused, FAST);
        let typed = if theme.dark {
            Color::hex(0x1e1e1e).alpha(0.7)
        } else {
            WHITE
        };
        let fill = theme.control.mix(theme.control_hover, hover);
        canvas.fill(area, CONTROL, fill.mix(typed, focused));
        // The line below it tells that something can be typed, and in color, that it goes there.
        let line = canvas.crisp(1.0);
        let side = theme.edge_of_control().side;
        let parts = |height: f32| {
            let end = area.bottom() - height;
            let above = rect(area.x, area.y, area.width, area.height - height);
            (above, rect(area.x, end, area.width, height))
        };
        let (above, below) = parts(line);
        canvas.clip(above, |canvas| canvas.stroke(area, CONTROL, side, 1.0));
        canvas.clip(below, |canvas| {
            let color = theme.strong().fade(1.0 - focused);
            canvas.stroke(area, CONTROL, color, 1.0);
        });
        let (_, below) = parts(canvas.crisp(2.0));
        canvas.clip(below, |canvas| {
            let color = theme.primary.fade(focused);
            canvas.stroke(area, CONTROL, color, 2.0);
        });
    }

    pub fn draw_fluent_button(
        &mut self,
        canvas: &mut Canvas,
        area: Rect,
        label: &str,
        kind: Button,
        action: Action,
    ) {
        let theme = self.theme;
        let area = canvas.snap(area);
        if kind == Button::Off {
            let fill = if theme.dark {
                WHITE.alpha(0.043)
            } else {
                Color::hex(0xf9f9f9).alpha(0.3)
            };
            canvas.fill(area, CONTROL, fill);
            let line = theme.edge_of_control().side;
            canvas.stroke(area, CONTROL, line, 1.0);
            draw_button_label(canvas, label, Style::Label, area, theme.disabled());
            return;
        }
        let hover = self.hover(canvas, ("button", label), area);
        let is_pressed = self.pressed.as_ref() == Some(&action);
        let press = self.motion.toggle(("press", label), is_pressed, FAST);
        let colored = |fill: Color, text: Color| {
            let fill = fill.fade(1.0 - 0.1 * hover.max(press) - 0.1 * press);
            // Black on a bright color can be fainter than white on a dark one.
            let pressed = if text == BLACK { 0.5 } else { 0.7 };
            let text = text.fade(1.0 - (1.0 - pressed) * press);
            (fill, text, theme.edge_on_color())
        };
        let (fill, color, edge) = match kind {
            Button::Primary => colored(theme.primary, theme.on_primary),
            Button::Danger => colored(theme.danger_fill, WHITE),
            _ => {
                let pressed = if theme.dark {
                    WHITE.alpha(0.031)
                } else {
                    Color::hex(0xf9f9f9).alpha(0.3)
                };
                let fill = theme.control.mix(theme.control_hover, hover);
                (
                    fill.mix(pressed, press),
                    theme.text.mix(theme.secondary, press),
                    theme.edge_of_control(),
                )
            }
        };
        canvas.fill(area, CONTROL, fill);
        draw_edge(canvas, area, CONTROL, &edge);
        draw_button_label(canvas, label, Style::Label, area, color);
        self.on_click(canvas, area, action);
    }

    /// Names in a row with a short line below the chosen one.
    pub fn draw_fluent_tabs(
        &mut self,
        canvas: &mut Canvas,
        name: &'static str,
        tabs: Vec<Tab>,
        chosen: usize,
    ) {
        let theme = self.theme;
        let target = tabs[chosen].area;
        let middle = target.x + target.width / 2.0;
        // One of its ends runs ahead, so it is stretched on its way.
        let ahead = self.motion.follow((name, "ahead"), middle, FAST);
        let behind = self.motion.follow((name, "behind"), middle, SMOOTH);
        for (index, tab) in tabs.into_iter().enumerate() {
            let area = tab.area;
            let is_chosen = index == chosen;
            let chosen = self.motion.toggle((name, "chosen", index), is_chosen, FAST);
            let hover = self.hover(canvas, (name, index), area);
            // It stays lit while its menu is open.
            let is_open = tab.opens && self.shows_groups();
            let open = self.motion.toggle((name, "open", index), is_open, FAST);
            let lit = hover.max(open);
            canvas.fill(area, CONTROL, theme.subtle.fade(lit));
            let color = theme.secondary.mix(theme.text, lit.max(chosen));
            draw_tab_label(canvas, &tab, Style::Label, is_open, color);
            // A little above and below as well, because tabs are small.
            let target = rect(area.x, area.y - 4.0, area.width, area.height + 8.0);
            self.on_click(canvas, target, tab.action);
        }
        let start = ahead.min(behind) - PILL.1 / 2.0;
        let width = (ahead - behind).abs() + PILL.1;
        let line = rect(start, target.bottom() - PILL.0, width, PILL.0);
        canvas.fill(line, PILL.0 / 2.0, theme.primary);
    }

    pub fn draw_fluent_switch(
        &mut self,
        canvas: &mut Canvas,
        name: &'static str,
        row: Rect,
        on: bool,
        action: &Action,
    ) {
        let theme = self.theme;
        let area = rect(
            row.right() - 14.0 - 40.0,
            row.y + (row.height - 20.0) / 2.0,
            40.0,
            20.0,
        );
        let area = canvas.snap(area);
        let hover = self.hover(canvas, ("switch", name), row);
        let is_pressed = self.pressed.as_ref() == Some(action);
        let press = self.motion.toggle(("press", name), is_pressed, FAST);
        let on = self.motion.toggle(("slide", name), on, SMOOTH);
        let off = 1.0 - on;
        canvas.fill(area, 10.0, theme.hollow(hover).fade(off));
        canvas.stroke(area, 10.0, theme.strong().fade(off), 1.0);
        canvas.fill(area, 10.0, theme.primary.fade(on * (1.0 - 0.1 * hover)));
        // The knob gets larger below the mouse, and longer towards the middle while it is pressed.
        let height = 12.0 + 2.0 * hover.max(press);
        let width = height + 3.0 * press;
        let start = 10.0 - height / 2.0;
        let x = area.x + start + (area.width - 2.0 * start - width) * on;
        let knob = rect(x, area.y + start, width, height);
        let color = theme.secondary.mix(theme.on_primary, on);
        canvas.fill(knob, height / 2.0, color);
    }

    /// `at` is where the middle of the knob is.
    pub fn draw_fluent_slider(&mut self, canvas: &mut Canvas, track: Rect, hover: f32, at: f32) {
        let theme = self.theme;
        let is_held = matches!(self.drag, Some(Drag::Tint));
        let press = self.motion.toggle("press slider", is_held, FAST);
        canvas.fill(track, 2.0, theme.strong());
        let filled = rect(track.x, track.y, at - track.x, track.height);
        canvas.fill(filled, 2.0, theme.primary);
        let middle = (at, track.y + track.height / 2.0);
        let knob = circle(middle, 9.0);
        let solid = if theme.dark {
            Color::hex(0x454545)
        } else {
            WHITE
        };
        canvas.fill(knob, 9.0, solid);
        draw_edge(canvas, knob, 9.0, &theme.edge_of_control());
        let radius = 5.2 + 1.0 * hover * (1.0 - press) - 0.9 * press;
        canvas.fill(circle(middle, radius), radius, theme.primary);
    }

    pub fn draw_fluent_checkbox(&mut self, canvas: &mut Canvas, area: Rect, on: f32) {
        let theme = self.theme;
        let area = canvas.snap(area);
        canvas.fill(area, CONTROL, theme.hollow(0.0).fade(1.0 - on));
        canvas.stroke(area, CONTROL, theme.strong().fade(1.0 - on), 1.0);
        canvas.fill(area, CONTROL, theme.primary.fade(on));
        if on > 0.0 {
            canvas.icon(Icon::Check, 13.0, area, theme.on_primary.fade(on));
        }
    }

    /// The place where a new shortcut can be pressed, or the shortcut that is there.
    pub fn draw_fluent_place(&mut self, canvas: &mut Canvas, area: Rect, hover: f32) {
        let theme = self.theme;
        let area = canvas.snap(area);
        canvas.fill(area, CONTROL, theme.control.mix(theme.control_hover, hover));
        draw_edge(canvas, area, CONTROL, &theme.edge_of_control());
    }
}

/// The menu comes out of the side on which its button is.
pub fn slide_in(area: Rect, button: Rect, shown: f32) -> f32 {
    let is_below = area.y + area.height / 2.0 >= button.y + button.height / 2.0;
    let way = 20.0 * (1.0 - shown);
    if is_below { -way } else { way }
}

/// A sample of the controls for the picture of the material in the settings.
pub fn draw_sample(canvas: &mut Canvas, panel: Rect, dark: bool) {
    let (accent, _) = Accent::of_windows().fill(dark);
    let (card, line, text) = if dark {
        (WHITE.alpha(0.07), BLACK.alpha(0.12), WHITE.alpha(0.5))
    } else {
        (WHITE.alpha(0.75), BLACK.alpha(0.08), BLACK.alpha(0.4))
    };
    let (x, width) = (panel.x + 5.0, panel.width - 10.0);
    let field = rect(x, panel.y + 5.0, width, 7.0);
    canvas.fill(field, 1.5, card);
    canvas.fill(rect(x, field.bottom() - 1.0, width, 1.0), 0.5, accent);
    for (y, is_chosen) in [(15.0, true), (31.0, false)] {
        let area = rect(x, panel.y + y, width, 13.0);
        canvas.fill(area, 1.5, card);
        canvas.stroke(area, 1.5, line, 0.75);
        if is_chosen {
            canvas.fill(rect(x, area.y + 3.5, 1.5, 6.0), 0.75, accent);
        }
        for (y, part) in [(3.5, 0.75), (8.0, 0.45)] {
            let bar = rect(x + 4.0, area.y + y, (width - 8.0) * part, 2.0);
            canvas.fill(bar, 1.0, text);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::app::tests::{fluent_app, hidden_canvas};
    use super::super::app::{Action, View};
    use super::super::motion::Motion;
    use super::*;
    use crate::image::Pixels;
    use crate::settings::{Material, Settings, Theme as Choice};
    use crate::win::with_private_clipboard;

    #[test]
    fn the_palette_of_windows_goes_from_light_to_dark() {
        let palette: Vec<u8> = (0..32).collect();
        let shades = shades(&palette).unwrap();
        assert_eq!(shades[0], Color::hex(0x000102));
        assert_eq!(shades[6], Color::hex(0x18191a));
        assert!(super::shades(&palette[..20]).is_none());
    }

    #[test]
    fn texts_can_be_read_on_the_material_of_windows() {
        let linear = |value: f32| match value {
            ..=0.04045 => value / 12.92,
            _ => ((value + 0.055) / 1.055).powf(2.4),
        };
        let light = |color: Color| {
            0.2126 * linear(color.r) + 0.7152 * linear(color.g) + 0.0722 * linear(color.b)
        };
        let over = |color: Color, below: Color| below.mix(color.alpha(1.0), color.a);
        let contrast = |text: Color, below: Color| {
            let (a, b) = (light(over(text, below)) + 0.05, light(below) + 0.05);
            a.max(b) / a.min(b)
        };
        for theme in [Choice::Light, Choice::Dark] {
            let theme = Theme::new(&Settings {
                material: Material::Fluent,
                theme,
                ..Default::default()
            });
            let sheet = over(theme.sheet, theme.surface);
            let chosen = over(theme.chosen, sheet);
            for below in [theme.surface, sheet, chosen] {
                for text in [theme.text, theme.secondary, theme.tertiary, theme.danger] {
                    let contrast = contrast(text, below);
                    assert!(contrast > 4.5, "{text:?} on {below:?}: {contrast}");
                }
            }
            // Entries that are chosen together have their facts in the stronger color.
            let marked = over(theme.tinted, sheet);
            for text in [theme.text, theme.secondary] {
                assert!(contrast(text, marked) > 4.5, "{text:?} on {marked:?}");
            }
            assert!(contrast(WHITE, theme.danger_fill) > 4.5);
        }
    }

    #[test]
    fn nothing_stays_of_the_fonts_and_icons_of_another_material() {
        with_private_clipboard(|window| {
            // Pictures belong to the canvas for which they were made, so each has its own panel.
            let new = |name: &str| {
                let mut app = fluent_app(&format!("fluent-switch-{name}"), window);
                app.motion = Motion::never();
                (app, hidden_canvas())
            };
            let look = |(app, canvas): &mut (App, Canvas), material: Material, view: View| {
                app.settings.material = material;
                app.theme = Theme::new(&app.settings);
                app.view = view;
                if view == View::List {
                    app.perform(Action::GroupsMenu);
                }
                app.draw(canvas).unwrap();
                app.close_menu();
                let mut pixels = Pixels::default();
                canvas.read_page(&mut pixels).unwrap();
                pixels.data
            };
            let mut used = new("used");
            for view in [View::List, View::Settings, View::Welcome] {
                let windows = look(&mut used, Material::Fluent, view);
                let own = look(&mut used, Material::Mica, view);
                assert!(windows != own, "{view:?}");
                let again = look(&mut used, Material::Fluent, view);
                assert!(windows == again, "{view:?}");
                for (seen, material) in [(windows, Material::Fluent), (own, Material::Mica)] {
                    let fresh = look(&mut new("fresh"), material, view);
                    assert!(seen == fresh, "{view:?} {material:?}");
                }
            }
        });
    }
}
