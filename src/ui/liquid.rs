//! Controls made of glass: how they look, and how they swell, shine and follow the mouse.
//!
//! The numbers come from Liquid Glass UI like those in `glass.rs`. They belong together, so they
//! are not for tuning one by one.

use std::hash::{DefaultHasher, Hash, Hasher};

use super::app::{Action, App};
use super::canvas::{Canvas, Color, Rect, rect};
use super::glass::{DESIGN_HEIGHT, Droplet, Lens, Light, Line};
use super::motion::{Spring, Swing};
use super::theme::Theme;

const PRESS: Spring = Spring::new(16.0, 0.6);
/// Width and height swell at their own pace, which makes glass wobble like a drop.
const SWELL: (Spring, Spring) = (Spring::new(17.0, 0.42), Spring::new(12.0, 0.34));
/// Glass that slides from one choice to another, and glass that is dragged.
pub const SLIDE: Spring = Spring::new(14.0, 0.75);
const DRAG: Spring = Spring::new(40.0, 0.999);
/// A droplet that leaves the body, and one that comes back.
const DROPLET: (Spring, Spring) = (Spring::new(5.0, 0.72), Spring::new(13.0, 0.7));

/// How much larger glass is while it is pressed and below the mouse, and how much wider at most.
const PRESSED: f32 = 1.08;
const HOVERED: f32 = 1.04;
const MOST_GROWTH: f32 = 12.0;
/// How far its edge swells below the mouse, as a share of its height.
const HOVER_GROWTH: f32 = 0.08;

/// The flash of a press: small glass is lit less widely than wide glass.
struct Flash {
    amount: f32,
    reach: f32,
    spread: f32,
    hold: f32,
    rise: Spring,
    fade: Spring,
    spreading: Spring,
}

const WIDE: Flash = Flash {
    amount: 3.55,
    reach: 1.65,
    spread: 3.0,
    hold: 0.2,
    rise: Spring::new(60.0, 1.0),
    fade: Spring::new(5.5, 1.0),
    spreading: Spring::new(5.0, 1.0),
};
const SMALL: Flash = Flash {
    reach: 0.7,
    spread: 0.7,
    rise: Spring::new(24.0, 1.0),
    ..WIDE
};
/// When something lands instead of being pressed.
const BRIEF: Flash = Flash {
    hold: 0.05,
    rise: Spring::new(90.0, 1.0),
    fade: Spring::new(11.0, 1.0),
    spreading: Spring::new(10.0, 1.0),
    ..WIDE
};
/// How much of it there is where glass lands on a text, which has to stay readable.
const LANDED: f32 = 0.08;
/// Several presses add up to this many.
const MOST_FLASHES: f32 = 3.0;

/// The light as long as something is held.
const HELD: (Spring, Spring) = (Spring::lasting(0.24, 0.2), Spring::lasting(0.42, 0.0));

/// Up to this size, glass follows the mouse everywhere, and larger glass only beyond its edges.
const SMALL_GLASS: f32 = 72.0;
const RELEASED: Spring = Spring::lasting(0.5, 0.42);

/// What a piece of glass is doing.
#[derive(Default)]
pub struct Touch {
    press: Swing,
    grow: (Swing, Swing),
    glow: Swing,
    spread: Swing,
    shine: Swing,
    pull: (Swing, Swing),
    /// How long the flash still lasts, and how many presses it is for.
    hold: f32,
    level: f32,
    /// Where it was pressed, from its middle, and the mouse at that time while it is held.
    at: (f32, f32),
    held: Option<(f32, f32)>,
    is_brief: bool,
    travels: bool,
    /// Another frame has been drawn since it was used.
    pub is_old: bool,
}

/// What a piece of glass looks like at the moment.
#[derive(Clone, Copy)]
pub struct Pose {
    /// Where it is drawn.
    pub area: Rect,
    /// Where it would be at rest, and how what is on it moves along.
    rest: Rect,
    factor: (f32, f32),
    shift: (f32, f32),
    /// 0 at rest to 1 while it is held.
    press: f32,
    glow: Light,
    light: Light,
    aim: (f32, f32),
}

fn key(name: impl Hash) -> u64 {
    let mut hasher = DefaultHasher::new();
    name.hash(&mut hasher);
    hasher.finish()
}

pub fn mix(from: f32, to: f32, amount: f32) -> f32 {
    from + (to - from) * amount
}

pub fn smooth(from: f32, to: f32, value: f32) -> f32 {
    let part = ((value - from) / (to - from)).clamp(0.0, 1.0);
    part * part * (3.0 - 2.0 * part)
}

/// Follows less and less the farther something is dragged.
fn rubber_band(distance: f32, limit: f32) -> f32 {
    distance.signum() * limit * (1.0 - 1.0 / (distance.abs() * 0.55 / limit + 1.0))
}

impl Pose {
    fn resting(area: Rect, aim: (f32, f32)) -> Self {
        Self {
            area,
            rest: area,
            factor: (1.0, 1.0),
            shift: (0.0, 0.0),
            press: 0.0,
            glow: Light::default(),
            light: Light::default(),
            aim,
        }
    }

    /// Moves what is written on the glass along with it.
    pub fn draw(&self, canvas: &mut Canvas, draw: impl FnOnce(&mut Canvas)) {
        let Rect {
            x,
            y,
            width,
            height,
        } = self.rest;
        let middle = (x + width / 2.0, y + height / 2.0);
        canvas.deform(self.factor, middle, self.shift, draw);
    }
}

impl Theme {
    /// Clear glass on this panel, with nothing said about its shape.
    fn clear(&self) -> Lens {
        Lens {
            color: self.pane,
            color_edge: self.pane,
            surface: self.pane,
            ..Lens::CLEAR
        }
    }

    /// A button or something similar, `height` pixels high at rest.
    fn body(&self, pose: &Pose, height: f32, radius: f32) -> Lens {
        let press = pose.press;
        let unit = height / DESIGN_HEIGHT;
        let area = pose.area;
        let bevel = mix(50.4, 62.0, press);
        let half = area.width.min(area.height) / 2.0;
        let lens = Lens {
            area,
            radius: radius.min(half),
            unit,
            bevel,
            refraction: mix(44.0, 37.0, press),
            shadow: 0.12 * mix(0.55, 1.0, press),
            shadow_softness: 34.0 * mix(0.6, 1.0, press),
            shadow_offset: 22.0 * mix(0.5, 1.0, press),
            glow: pose.glow,
            light: pose.light,
            aim: pose.aim,
            ..self.clear()
        };
        if radius >= half - 0.5 {
            return lens;
        }
        // In rather square corners, a wide bevel would meet itself in diagonal lines.
        Lens {
            bevel: bevel.min(radius / unit * 1.2),
            band: bevel * 0.35,
            ..lens
        }
    }

    /// A thin sheet of frosted glass that lies above everything else.
    pub fn floating(&self, area: Rect, radius: f32, page: Rect) -> Lens {
        let hairline = if self.dark {
            Color::hex(0xffffff).alpha(0.6)
        } else {
            Color::hex(0).alpha(0.1)
        };
        Lens {
            area,
            radius,
            unit: 1.0,
            radial: (0.065 * page.width, 0.065 * page.height),
            frost_blur: 10.25,
            frost_mix: 0.94,
            saturation: 1.5,
            bend_curve: 12.0,
            bend_depth: 0.7,
            tint: if self.dark { 0.7 } else { 0.66 },
            color: if self.dark { self.surface } else { self.pane },
            color_edge: if self.dark { self.surface } else { self.pane },
            strength: 0.0,
            rim: 0.0,
            mirror: 0.0,
            shadow: 0.0,
            border: Some(Line {
                color: Color::hex(0xffffff).alpha(if self.dark { 0.12 } else { 0.7 }),
                width: 1.0,
            }),
            outline: Some(Line {
                color: hairline,
                width: 0.4,
            }),
            ..self.clear()
        }
    }

    /// The slip below the chosen tab, and the name on it. Blue could hardly be read on gray.
    pub fn chosen_tab(&self) -> (Color, Color) {
        if self.dark {
            (Color::hex(0x555963), self.text)
        } else {
            (Color::hex(0xffffff), self.accent)
        }
    }

    /// How strongly the panel is tinted if the settings say `tint`. Some of it always stays, because
    /// titles and tabs lie on the panel itself and vanish on a desktop as dark or bright as they are.
    pub fn tint_of_panel(&self, tint: f32) -> f32 {
        const LEAST: f32 = 0.45;
        // In the light it rises late, so that little changes from the usual tint on.
        let part = if self.dark { tint } else { tint * tint };
        LEAST + (1.0 - LEAST) * part
    }

    /// The panel itself, which lies on the desktop.
    pub fn panel(&self, area: Rect, tint: f32) -> Lens {
        Lens {
            // As much as on a page of the usual size of a browser.
            radial: (94.0, 58.0),
            // Writing on the desktop would compete with that on the panel.
            frost_mix: 1.0,
            tint: self.tint_of_panel(tint),
            color: self.pane,
            color_edge: self.pane,
            ..self.floating(area, self.corner, area)
        }
    }

    /// The shadows below sheets of glass.
    pub fn float_shadow(&self, canvas: &mut Canvas, area: Rect, radius: f32, strength: f32) {
        if self.dark {
            canvas.moving_shadow(area.offset(0.0, 16.0), radius, 44.0, 0.34 * strength);
        } else {
            canvas.moving_shadow(area.offset(0.0, 14.0), radius, 40.0, 0.16 * strength);
            canvas.moving_shadow(area.offset(0.0, 3.0), radius, 10.0, 0.07 * strength);
        }
    }
}

/// What a button of glass is made of.
#[derive(Clone, Copy, PartialEq)]
pub enum Glass {
    /// Lets this much of what is below through.
    Clear(f32),
    Colored(Color),
}

impl TabRow {
    /// The one at `x`, or the next one if that is beside them.
    fn nearest(&self, x: f32) -> Option<usize> {
        let away = |index: &usize| {
            let area = self.tabs[*index].0;
            (area.x - x).max(x - area.right()).max(0.0)
        };
        (0..self.tabs.len()).min_by(|a, b| away(a).total_cmp(&away(b)))
    }
}

impl App {
    /// From the middle of an area to the mouse, as long as the light follows it.
    fn aim(&mut self, canvas: &Canvas, area: Rect) -> (f32, f32) {
        let follows = self.motion.toggle("mouse light", self.mouse.is_some(), 6.0);
        let Some((x, y)) = self.mouse.or(self.last_mouse) else {
            return (0.0, 0.0);
        };
        self.last_mouse = Some((x, y));
        let (left, top) = canvas.offset();
        let x = x - left - area.x - area.width / 2.0;
        let y = y - top - area.y - area.height / 2.0;
        // In steps that nobody sees, so that glass far away from the mouse does not change with
        // every movement.
        const STEP: f32 = std::f32::consts::PI / 60.0;
        let angle = (y.atan2(x) / STEP).round() * STEP;
        let follows = (follows * 12.0).round() / 12.0;
        (angle.cos() * follows, angle.sin() * follows)
    }

    /// Lets a piece of glass react to the mouse. `swells` is off for glass that keeps its size.
    pub fn touch(
        &mut self,
        canvas: &Canvas,
        name: impl Hash,
        area: Rect,
        is_pressed: bool,
        swells: bool,
    ) -> Pose {
        let aim = self.aim(canvas, area);
        let is_over = swells && self.is_over(canvas, area);
        let (left, top) = canvas.offset();
        let mouse = self.mouse.map(|(x, y)| (x - left, y - top));
        let time = self.motion.time();
        let touch = self.touches.entry(key(name)).or_default();
        touch.is_old = false;

        let Rect { width, height, .. } = area;
        let middle = (area.x + width / 2.0, area.y + height / 2.0);
        let smallness = 1.0 - smooth(2.0, 2.4, width / height.max(1.0));
        if let (true, None, Some((x, y))) = (is_pressed, touch.held, mouse) {
            touch.held = Some((x, y));
            touch.at = (
                (x - middle.0).clamp(-width / 2.0, width / 2.0),
                (y - middle.1).clamp(-height / 2.0, height / 2.0),
            );
            // Glass that slides is only lit as long as it is held.
            if swells {
                touch.flash(false);
            }
        }
        if !is_pressed {
            touch.held = None;
        }
        let goal = |on: bool| f32::from(u8::from(on));
        let mut moves = touch.press.step(goal(is_pressed), PRESS, time);
        moves |= touch.grow.0.step(goal(is_over), SWELL.0, time);
        moves |= touch.grow.1.step(goal(is_over), SWELL.1, time);

        // It is dragged along a little, as if it stuck to the panel.
        let size = width.max(height);
        let is_small = size <= SMALL_GLASS;
        let (mut target, mut spring) = ((0.0, 0.0), RELEASED);
        if let (Some(from), Some(to), true) = (touch.held, mouse, swells) {
            let beyond = |at: f32, middle: f32, length: f32| {
                at - at.clamp(middle - length / 2.0, middle + length / 2.0)
            };
            let (x, y, limit) = if is_small {
                (to.0 - from.0, to.1 - from.1, 4.0 + 0.15 * size)
            } else {
                let x = beyond(to.0, middle.0, width);
                let y = beyond(to.1, middle.1, height);
                (x, y, (3.0 + 0.04 * size).min(10.0))
            };
            target = (rubber_band(x, limit), rubber_band(y, limit));
            spring = Spring::lasting(0.18 + 5e-4 * size, 0.0);
        }
        moves |= touch.pull.0.step(target.0, spring, time);
        moves |= touch.pull.1.step(target.1, spring, time);
        let most = if is_small { 0.2 } else { 0.12 };
        let stretch = |pull: Swing, length: f32| {
            (0.5 * pull.value.abs() / length + 7e-5 * pull.speed.abs()).min(most)
        };
        let across = stretch(touch.pull.0, width.max(1.0));
        let down = stretch(touch.pull.1, height.max(1.0));
        let stretch = (
            (1.0 + across) / (1.0 + down).sqrt(),
            (1.0 + down) / (1.0 + across).sqrt(),
        );

        moves |= touch.step_light(smallness, is_pressed, time);
        let press = touch.press.value.clamp(-0.12, 1.15);
        let largest = 1.0 + MOST_GROWTH / width.max(1.0);
        let growth = if swells { height * HOVER_GROWTH } else { 0.0 };
        let factor = mix(1.0, if swells { PRESSED.min(largest) } else { 1.0 }, press);
        let half = (
            (width / 2.0 * factor + growth * touch.grow.0.value) * stretch.0,
            (height / 2.0 * factor + growth * touch.grow.1.value) * stretch.1,
        );
        let shift = (touch.pull.0.value, touch.pull.1.value);
        let hovered = HOVERED.min(largest) - 1.0;
        let content = if swells {
            factor.max(1.0 + hovered * touch.grow.0.value.clamp(0.0, 1.2))
        } else {
            1.0
        };
        let pose = Pose {
            area: rect(
                middle.0 + shift.0 - half.0,
                middle.1 + shift.1 - half.1,
                2.0 * half.0,
                2.0 * half.1,
            ),
            rest: area,
            factor: (content * stretch.0, content * stretch.1),
            shift,
            press: press.clamp(0.0, 1.0),
            glow: touch.glow(height, smallness),
            light: touch.light(half, self.theme.dark),
            aim,
        };
        self.motion.go_on(moves);
        pose
    }

    /// Forgets glass that is not there any more.
    pub fn retain_touches(&mut self) {
        self.touches
            .retain(|_, touch| !std::mem::replace(&mut touch.is_old, true));
    }

    /// A button of glass. Returns how it stands, for what is on it. `is_loose` is whether it lies
    /// on the panel itself.
    pub fn glass_button(
        &mut self,
        canvas: &mut Canvas,
        name: impl Hash,
        (area, is_loose): (Rect, bool),
        glass: Glass,
        action: &Action,
    ) -> Pose {
        let is_pressed = self.interactive && self.pressed.as_ref() == Some(action);
        let name = key(name);
        let pose = self.touch(canvas, name, area, is_pressed, true);
        let lens = self.theme.body(&pose, area.height, self.theme.round);
        let lens = match glass {
            Glass::Clear(tint) => Lens { tint, ..lens },
            Glass::Colored(color) => Lens {
                is_clear: false,
                color,
                ..lens
            },
        };
        if is_loose {
            canvas.still_glass(name, &lens);
        } else {
            canvas.glass(&lens);
        }
        pose
    }

    /// A field for text. `open` is whether something at its right end has come off it.
    pub fn glass_field(
        &mut self,
        canvas: &mut Canvas,
        name: impl Hash + Copy,
        area: Rect,
        open: bool,
    ) {
        let theme = self.theme;
        let aim = self.aim(canvas, area);
        let goal = f32::from(u8::from(open));
        let spring = if open { DROPLET.0 } else { DROPLET.1 };
        let apart = self.motion.swing((name, "droplet"), goal, goal, spring);
        let apart = apart.clamp(0.0, 1.06);
        let height = area.height;
        let pull = 1.25 * height * apart;
        let body = rect(area.x, area.y, area.width - pull, height);
        let bridge = height * 0.34 * smooth(0.0, 0.15, apart) * (1.0 - smooth(0.8, 1.0, apart));
        let dip = (height / 2.0).hypot(pull / 2.0) - height / 2.0;
        let droplet = Droplet {
            x: (area.width - height + pull) / 2.0,
            radius: height / 2.0,
            // On its way back it would bulge out where the two meet.
            bridge: if open { bridge } else { bridge.min(4.0 * dip) },
        };
        let lens = theme.body(&Pose::resting(body, aim), height, theme.round);
        let lens = Lens {
            droplet: (apart > 0.001).then_some(droplet),
            tint: if theme.dark { 0.6 } else { 0.74 },
            frost_blur: 3.5,
            saturation: 2.0,
            inner: 0.25,
            reflection: 0.25,
            caustic: 0.25,
            rim: 0.75,
            mirror: 0.25,
            is_flush: true,
            shadow: lens.shadow * 1.74,
            shadow_softness: lens.shadow_softness * 2.6,
            shadow_offset: lens.shadow_offset * 1.82,
            outline: Some(Line {
                color: if theme.dark {
                    Color::hex(0xffffff).alpha(0.14)
                } else {
                    Color::hex(0).alpha(0.13)
                },
                width: 0.85,
            }),
            ..lens
        };
        canvas.still_glass(key(name), &lens);
    }
}

/// Glass that slides from one choice to the next: flat at rest, and clear on its way.
#[derive(Clone, Copy)]
pub struct Slide {
    name: u64,
    pub area: Rect,
    radius: f32,
    /// 0 at rest to 1 on its way.
    pub press: f32,
    pose: Pose,
}

/// How such glass looks at rest.
#[derive(Clone, Copy)]
pub struct Rest {
    pub color: Color,
    /// How much of the light on its rim stays.
    pub strength: f32,
}

/// The tabs between which the slip can be dragged, as they were drawn last.
#[derive(Default)]
pub struct TabRow {
    pub tabs: Vec<(Rect, Action)>,
    pub chosen: usize,
}

/// Units in the height of a tab, and in that of a slip on its way compared to a button.
const TAB_HEIGHT: f32 = 80.0;
const TAB_OPTICS: f32 = 0.9;

impl App {
    /// Glass on its way to `target`, which is on something that begins at `top`. It does not move
    /// if only that does.
    pub fn slide(
        &mut self,
        canvas: &Canvas,
        name: impl Hash + Copy,
        (target, top): (Rect, f32),
        is_held: bool,
        is_dragged: bool,
    ) -> Slide {
        let spring = if is_dragged { DRAG } else { SLIDE };
        let motion = &mut self.motion;
        // Tabs of another material have an "x" and a "width", which are not the same.
        let mut swing = |part: &str, goal| motion.swing((name, "slip", part), goal, goal, spring);
        let (width, height) = (swing("width", target.width), swing("height", target.height));
        let goal = (
            target.x + target.width / 2.0,
            target.y + target.height / 2.0,
        );
        let (x, y) = (swing("x", goal.0), swing("y", goal.1));
        let length = if (x - goal.0).abs() > (y - goal.1).abs() {
            target.width
        } else {
            target.height
        };
        let travels = !is_dragged && (x - goal.0).hypot(y - goal.1) > 0.06 * length;
        let open = f32::from(u8::from(is_held || travels));
        let press = self.motion.swing((name, "open"), 0.0, open, PRESS);
        let slip = (name, "slip");
        let touch = self.touches.entry(key(slip)).or_default();
        // It lights up briefly where it lands.
        if touch.travels && !travels && !is_held {
            touch.at = (0.0, 0.0);
            touch.flash(true);
        }
        touch.travels = travels;
        let rest = rect(x - width / 2.0, top + y - height / 2.0, width, height);
        let mut pose = self.touch(canvas, slip, rest, is_held, false);
        pose.glow.amount *= LANDED;
        let press = press.clamp(-0.12, 1.15);
        // Large glass only swells as far as there is room around it.
        let wider = (0.12 * width).min(8.0) * press;
        let higher = (0.35 * height).min(12.0) * press;
        let radius = self.theme.slip * (height + higher) / height.max(1.0);
        Slide {
            name: key((name, "slide")),
            area: rect(
                rest.x - wider / 2.0,
                rest.y - higher / 2.0,
                width + wider,
                height + higher,
            ),
            radius: if height < 2.5 * self.theme.slip {
                height
            } else {
                radius
            },
            press: press.clamp(0.0, 1.0),
            pose,
        }
    }

    /// The same without anything of what lies below it, however far it is on its way.
    pub fn draw_resting(&mut self, canvas: &mut Canvas, slide: &Slide, rest: Rest) {
        let slide = Slide {
            press: 0.0,
            ..*slide
        };
        self.draw_slide(canvas, &slide, rest);
    }

    pub fn draw_slide(&mut self, canvas: &mut Canvas, slide: &Slide, rest: Rest) {
        let theme = self.theme;
        let Slide { area, press, .. } = *slide;
        let unit = area.height.min(38.0) / (TAB_HEIGHT * mix(1.0, 1.35, press));
        let radius = slide.radius.min(area.height / 2.0);
        let is_pill = radius > area.height / 2.0 - 0.5;
        let bevel = mix(0.42 * TAB_HEIGHT, 62.0 * TAB_OPTICS, press);
        let strength = mix(rest.strength, 1.0, press);
        let frost = 1.0 - press;
        let lens = Lens {
            area,
            radius,
            unit,
            bevel: if is_pill {
                bevel
            } else {
                bevel.min(radius / unit * 1.2)
            },
            band: if is_pill { 0.0 } else { bevel * 0.35 },
            refraction: mix(6.0, 37.0, press) * TAB_OPTICS * mix(0.06, 1.0, press),
            magnify: if is_pill { 0.12 * press } else { 0.0 },
            dispersion: 0.12 * press,
            blur: (mix(0.35, 4.0, frost), mix(2.2, 4.0, frost)),
            tint: frost,
            color: rest.color,
            color_edge: rest.color,
            strength,
            mirror: strength,
            shadow: 0.12 * mix(0.55, 1.0, press) * strength,
            shadow_softness: 34.0 * TAB_OPTICS * mix(0.6, 1.0, press),
            shadow_offset: 22.0 * TAB_OPTICS * mix(0.5, 1.0, press),
            glow: slide.pose.glow,
            light: slide.pose.light,
            aim: slide.pose.aim,
            ..theme.clear()
        };
        if press <= 0.0 {
            // Its color hides what is below.
            canvas.still_glass(slide.name, &lens);
        } else {
            canvas.glass(&lens);
        }
    }

    /// Whether the slip of the tabs is dragged while the mouse is at `x`, `pressed` being what was
    /// pressed. A click with a shaky hand is not a drag.
    fn drags_tab(&self, pressed: Option<&Action>, x: f32) -> bool {
        let is_tab = |pressed| {
            self.tab_row
                .tabs
                .iter()
                .any(|(_, action)| action == pressed)
        };
        pressed.is_some_and(is_tab) && (self.tab_drag || (x - self.pressed_at.0).abs() >= 4.0)
    }

    /// What to do when the mouse lets go of the slip at `x`. It may have moved since the last frame.
    /// Nothing if the slip is back where it was, which was only a click.
    pub fn dropped_tab(&self, pressed: Option<&Action>, x: f32) -> Option<Action> {
        let TabRow { tabs, chosen } = &self.tab_row;
        let tab = self
            .drags_tab(pressed, x)
            .then(|| self.tab_row.nearest(x))??;
        (tab != *chosen).then(|| tabs[tab].1.clone())
    }

    /// Where the slip of the tabs is while the mouse drags it.
    pub fn dragged_tab(&mut self, canvas: &Canvas) -> Option<Rect> {
        let (x, _) = self.mouse?;
        if !self.drags_tab(self.pressed.as_ref(), x) {
            return None;
        }
        self.tab_drag = true;
        let tabs = &self.tab_row.tabs;
        let (area, _) = tabs[self.tab_row.nearest(x)?];
        let middle = |area: &Rect| area.x + area.width / 2.0;
        let (first, last) = (tabs.first()?, tabs.last()?);
        let x = x.clamp(middle(&first.0), middle(&last.0));
        let (left, top) = canvas.offset();
        let place = rect(x - area.width / 2.0, area.y, area.width, area.height);
        Some(place.offset(-left, -top))
    }

    pub fn draw_glass_switch(
        &mut self,
        canvas: &mut Canvas,
        name: &'static str,
        row: Rect,
        on: bool,
        action: &Action,
    ) {
        const UNIT: f32 = 22.0 / 60.0;
        const TRACK: (f32, f32) = (137.0 * UNIT, 60.0 * UNIT);
        const KNOB: (f32, f32) = (81.0 * UNIT, 51.0 * UNIT);
        const AROUND: f32 = 4.5 * UNIT;
        let theme = self.theme;
        let track = rect(
            row.right() - 14.0 - TRACK.0,
            row.y + (row.height - TRACK.1) / 2.0,
            TRACK.0,
            TRACK.1,
        );
        let goal = f32::from(u8::from(on));
        let spring = Spring::new(15.0, 0.7);
        let place = self.motion.swing(("switch", name), goal, goal, spring);
        let is_held = self.interactive && self.pressed.as_ref() == Some(action);
        // The knob swells into clear glass while it crosses the track.
        let open = f32::from(u8::from(is_held || (place - goal).abs() > 0.08));
        let press = self.motion.swing(("knob", name), 0.0, open, PRESS);
        canvas.fill(track, theme.round, theme.track);
        let shown = place.clamp(0.0, 1.0);
        canvas.fill(track, theme.round, theme.primary.fade(shown));
        let travel = TRACK.0 - KNOB.0 - 2.0 * AROUND;
        let middle = (
            track.x + AROUND + KNOB.0 / 2.0 + travel * place,
            track.y + TRACK.1 / 2.0,
        );
        let aim = self.aim(canvas, track);
        canvas.glass(&Lens {
            aim,
            ..theme.thumb(
                press,
                UNIT,
                middle,
                KNOB,
                (KNOB.0 * 1.55, KNOB.1 * 1.55),
                26.0,
            )
        });
    }

    /// `at` is where the thumb belongs.
    pub fn draw_glass_slider(&mut self, canvas: &mut Canvas, area: Rect, at: f32, value: f32) {
        const UNIT: f32 = 8.0 / 32.0;
        const REST: (f32, f32) = (132.0 * UNIT, 68.0 * UNIT);
        const LENS: (f32, f32) = (245.0 * UNIT, 120.0 * UNIT);
        let theme = self.theme;
        let track = rect(area.x, area.y + area.height / 2.0 - 4.0, area.width, 8.0);
        let is_held = matches!(self.drag, Some(super::app::Drag::Tint));
        let open = f32::from(u8::from(is_held));
        let press = self.motion.swing("thumb", 0.0, open, PRESS);
        // The thumb is drawn out a little by its speed.
        let thumb = self
            .motion
            .swing_with_speed("tint", at, at, Spring::new(30.0, 1.0));
        let speed = thumb.speed / UNIT;
        let stretch = (speed * 9e-5).clamp(-0.04, 0.04);
        let stretch = self.motion.follow("stretch", stretch, 18.0);
        canvas.fill(track, theme.round, theme.track);
        let filled = (thumb.value - track.x).max(track.height);
        // An end that cannot be reached would look like a mistake.
        let filled = if value >= 1.0 { track.width } else { filled };
        let filled = rect(track.x, track.y, filled, track.height);
        canvas.fill(filled, theme.round, theme.primary);
        let middle = (thumb.value - stretch * 60.0 * UNIT, track.y + 4.0);
        let aim = self.aim(canvas, area);
        let mut lens = theme.thumb(press, UNIT, middle, REST, LENS, 37.0);
        let wide = lens.area.width * (1.0 + stretch.abs());
        let high = lens.area.height * (1.0 - 0.45 * stretch.abs());
        let x = within_track(middle.0, &track, wide, press);
        lens.area = rect(x - wide / 2.0, middle.1 - high / 2.0, wide, high);
        canvas.glass(&Lens { aim, ..lens });
    }

    /// `on` is 0 to 1. The mark is below a cap of glass, which is there as far as `cap` says.
    pub fn draw_glass_checkbox(&mut self, canvas: &mut Canvas, area: Rect, on: f32, cap: f32) {
        let theme = self.theme;
        let radius = 0.3 * area.width;
        canvas.fill(area, radius, theme.text.alpha(0.1));
        canvas.fill(area, radius, theme.primary.fade(on));
        let point = |x: f32, y: f32| {
            (
                area.x + area.width * (0.5 + x),
                area.y + area.height * (0.5 + y),
            )
        };
        // The stroke draws itself.
        let points = [point(-0.27, 0.02), point(-0.08, 0.2), point(0.29, -0.2)];
        let length = |from: (f32, f32), to: (f32, f32)| (to.0 - from.0).hypot(to.1 - from.1);
        let parts = [length(points[0], points[1]), length(points[1], points[2])];
        let mut left = (parts[0] + parts[1]) * on;
        let mut drawn = vec![points[0]];
        for (index, part) in parts.into_iter().enumerate() {
            let share = (left / part).clamp(0.0, 1.0);
            let (from, to) = (points[index], points[index + 1]);
            drawn.push((mix(from.0, to.0, share), mix(from.1, to.1, share)));
            left -= part;
            if left <= 0.0 {
                break;
            }
        }
        if on > 0.02 {
            canvas.line(&drawn, area.width * 0.13, theme.on_primary);
        }
        let unit = area.width / 100.0;
        let aim = self.aim(canvas, area);
        let opacity = canvas.opacity;
        canvas.opacity *= cap;
        canvas.glass(&Lens {
            area: area.inset(-0.1 * area.width),
            radius: 1.2 * radius,
            unit,
            refraction: 37.0 * 1.4 * 0.55,
            tint: 0.0,
            shadow: 0.12 * 0.55,
            aim,
            ..theme.clear()
        });
        canvas.opacity = opacity;
    }
}

/// Where the middle of a thumb is that belongs at `x`. At rest all of it is on the track, and while
/// it is large it goes as far beyond the ends as it can without leaving the sheet. In between it
/// changes from one to the other, because `press` swings around 0 before it comes to rest.
fn within_track(x: f32, track: &Rect, width: f32, press: f32) -> f32 {
    let inside = width * mix(0.5, 0.28, press.clamp(0.0, 1.0));
    let first = track.x + inside;
    x.clamp(first, (track.right() - inside).max(first))
}

impl Theme {
    /// The thumb of a slider or a switch: a white pill that becomes a large lens while it moves.
    fn thumb(
        &self,
        press: f32,
        unit: f32,
        middle: (f32, f32),
        rest: (f32, f32),
        held: (f32, f32),
        refraction: f32,
    ) -> Lens {
        let open = press.clamp(-0.12, 1.15);
        let press = press.clamp(0.0, 1.0);
        let width = mix(rest.0, held.0, open);
        let height = mix(rest.1, held.1, open);
        // These are for a lens of the full height.
        let size = held.1 / unit / DESIGN_HEIGHT;
        let frost = 1.0 - press;
        Lens {
            area: rect(
                middle.0 - width / 2.0,
                middle.1 - height / 2.0,
                width,
                height,
            ),
            radius: height / 2.0,
            unit,
            bevel: mix(rest.1 / unit * 0.42, 62.0 * size, press),
            refraction: mix(6.0 * size, refraction, press) * mix(0.06, 1.0, press),
            dispersion: 0.12 * press,
            blur: (mix(0.35, 4.0, frost), mix(2.2, 4.0, frost)),
            tint: frost,
            color: Color::hex(0xffffff),
            color_edge: Color::hex(0xe9ebef),
            rim: mix(0.04, 1.0, press),
            inner: press,
            reflection: press,
            caustic: press,
            mirror: press,
            // At rest it would be lost on a white sheet without any.
            shadow: 0.12 * mix(0.55, 1.0, press) * mix(0.7, 1.0, press),
            shadow_softness: 34.0 * size * mix(0.6, 1.0, press),
            shadow_offset: 22.0 * size * mix(0.5, 1.0, press),
            ..self.clear()
        }
    }
}

impl Touch {
    fn flash(&mut self, is_brief: bool) {
        // One that is still bright goes on from where it is.
        if self.glow.value < 0.08 {
            self.spread = Swing::default();
        }
        self.is_brief = is_brief;
        self.level = (self.glow.value.max(0.0) + 1.0).min(MOST_FLASHES);
        self.hold = if is_brief { BRIEF.hold } else { WIDE.hold };
    }

    fn step_light(&mut self, smallness: f32, is_pressed: bool, time: f32) -> bool {
        let is_lit = is_pressed || self.hold > 0.0;
        self.hold = (self.hold - time).max(0.0);
        let flash = match (self.is_brief, smallness > 0.5) {
            (true, _) => &BRIEF,
            (_, true) => &SMALL,
            _ => &WIDE,
        };
        let (level, spring) = if is_lit {
            (self.level, flash.rise)
        } else {
            (0.0, flash.fade)
        };
        let mut moves = self.glow.step(level, spring, time);
        let spreads = is_lit || self.glow.value > 0.004;
        moves |= self
            .spread
            .step(f32::from(u8::from(spreads)), flash.spreading, time)
            && spreads;
        let (goal, spring) = if is_pressed {
            (1.0, HELD.0)
        } else {
            (0.0, HELD.1)
        };
        moves | self.shine.step(goal, spring, time) | (self.hold > 0.0)
    }

    fn glow(&self, height: f32, smallness: f32) -> Light {
        let value = |wide: f32, small: f32| mix(wide, small, smallness);
        let reach = value(WIDE.reach, SMALL.reach);
        let spread = value(WIDE.spread, SMALL.spread) * self.spread.value.clamp(0.0, 1.0);
        let is_on = self.glow.value > 0.004;
        Light {
            x: self.at.0,
            y: self.at.1,
            radius: height * (reach + spread),
            amount: if is_on {
                self.glow.value * WIDE.amount
            } else {
                0.0
            },
        }
    }

    fn light(&self, half: (f32, f32), dark: bool) -> Light {
        Light {
            x: self.at.0,
            y: self.at.1,
            radius: (1.8 * half.0.max(half.1)).clamp(36.0, 180.0),
            amount: self.shine.value.clamp(0.0, 1.0) * if dark { 0.16 } else { 0.3 },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::app::tests::glass_app;
    use super::super::create_window;
    use super::super::motion::Motion;
    use super::super::widgets::Tab;
    use super::*;
    use crate::settings::{Material, Settings, Theme as Choice};
    use crate::ui::canvas::Tools;
    use crate::win::with_private_clipboard;

    #[test]
    fn a_panel_of_glass_keeps_enough_tint_to_be_read() {
        for dark in [false, true] {
            let theme = Theme::of(&Settings::default(), Material::Glass, dark);
            let tints: Vec<f32> = (0..=100)
                .map(|percent| theme.tint_of_panel(percent as f32 / 100.0))
                .collect();
            assert!(tints[0] >= 0.45 && tints[100] == 1.0, "{dark}");
            assert!(tints.is_sorted_by(|a, b| a < b), "{dark}");
        }
    }

    #[test]
    fn the_light_on_the_chosen_entry_turns_to_the_mouse_in_a_scrolled_list() {
        with_private_clipboard(|window| {
            let mut app = glass_app("liquid-aim", window);
            let hidden = create_window(Default::default()).unwrap();
            let tools = Tools::new(|| Some((380, 560))).unwrap();
            let canvas = Canvas::new(tools, hidden, 1.0).unwrap();
            // It is seen from 262 to 342.
            let place = (rect(12.0, 562.0, 356.0, 80.0), -300.0);
            for (mouse, side) in [(420.0, 1.0), (180.0, -1.0)] {
                app.mouse = Some((190.0, mouse));
                let slide = app.slide(&canvas, "entry", place, false, false);
                assert_eq!(slide.area.y, 262.0);
                assert!(slide.pose.aim.1 * side > 0.5, "{:?}", slide.pose.aim);
            }
        });
    }

    #[test]
    fn the_slip_of_tabs_stays_in_place_when_they_become_glass() {
        with_private_clipboard(|window| {
            let mut app = glass_app("liquid-tabs", window);
            app.motion = Motion::always();
            let hidden = create_window(Default::default()).unwrap();
            let tools = Tools::new(|| Some((380, 560))).unwrap();
            let mut canvas = Canvas::new(tools, hidden, 1.0).unwrap();
            let tabs = || {
                [(12.0, "外观"), (100.0, "系统")].map(|(x, label)| Tab {
                    area: rect(x, 64.0, 80.0, 28.0),
                    label: label.to_owned(),
                    action: Action::Back,
                    opens: false,
                    padding: 8.0,
                })
            };
            app.motion.begin();
            app.theme.glass = false;
            app.draw_tabs(&mut canvas, "tabs", tabs().into(), 0);
            app.motion.begin();
            let slide = app.slide(&canvas, "tabs", (tabs()[0].area, 0.0), false, false);
            assert_eq!(slide.area, tabs()[0].area);
        });
    }

    #[test]
    fn text_stays_readable_where_glass_lands() {
        let light = |color: Color| {
            let linear = |value: f32| match value {
                value if value <= 0.04045 => value / 12.92,
                value => ((value + 0.055) / 1.055).powf(2.4),
            };
            0.2126 * linear(color.r) + 0.7152 * linear(color.g) + 0.0722 * linear(color.b)
        };
        for theme in [Choice::Dark, Choice::Light] {
            let theme = Theme::new(&Settings {
                material: Material::Glass,
                theme,
                ..Default::default()
            });
            for (below, text) in [(theme.chosen, theme.text), theme.chosen_tab()] {
                // As in the shader, where the flash is at its brightest.
                let Color { r, g, b, .. } = below;
                let grey = 0.2126 * r + 0.7152 * g + 0.0722 * b;
                let more = grey.powf(1.0 / (1.0 + LANDED * BRIEF.amount)) / grey;
                let lit = Color {
                    r: r * more,
                    g: g * more,
                    b: b * more,
                    a: 1.0,
                };
                let (lit, text) = (light(lit), light(text));
                let contrast = (lit.max(text) + 0.05) / (lit.min(text) + 0.05);
                assert!(contrast > 4.4, "{below:?}: {contrast}");
            }
        }
    }

    #[test]
    fn a_thumb_at_the_end_does_not_jump_while_it_comes_to_rest() {
        let track = rect(20.0, 0.0, 300.0, 8.0);
        let width = 33.0;
        for (end, direction) in [(track.x, 1.0), (track.right(), -1.0)] {
            // The spring swings to both sides of 0 at last.
            let presses = [1.1, 1.0, 0.6, 0.2, 0.05, -0.04, 0.02, -0.01, 0.0];
            let places = presses.map(|press| within_track(end, &track, width, press));
            for pair in places.windows(2) {
                assert!((pair[1] - pair[0]).abs() < 3.0, "{places:?}");
            }
            let inside = (places[8] - end) * direction;
            assert_eq!(inside, width / 2.0);
            assert!(((places[1] - end) * direction - 0.28 * width).abs() < 0.01);
        }
        assert_eq!(within_track(100.0, &track, width, 0.0), 100.0);
    }
}
