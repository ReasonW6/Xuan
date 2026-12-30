//! Small pictures that show what each material does with the desktop behind the panel.

use super::canvas::{Bitmap, Canvas, Color, Rect, rect};
use super::fluent;
use super::theme::Theme;
use crate::image::Pixels;
use crate::settings::{Material, Settings};

/// Size of a sample, and where the panel and another window are on it.
const WIDTH: f32 = 100.0;
pub const HEIGHT: f32 = 64.0;
const PANEL: Rect = rect(8.0, 6.0, 68.0, 52.0);
const WINDOW: Rect = rect(44.0, 18.0, 48.0, 34.0);

/// A desktop and what can be seen of it through each material.
pub struct Samples {
    dark: bool,
    scale: f32,
    desktop: Bitmap,
    materials: [Bitmap; 5],
}

impl Samples {
    fn new(canvas: &Canvas, dark: bool) -> Option<Self> {
        let scale = canvas.scale;
        let bitmap = |pixels: &Pixels| canvas.create_bitmap(pixels).ok();
        let material = |material| bitmap(&paint_material(material, dark, scale));
        Some(Self {
            dark,
            scale,
            desktop: bitmap(&Picture::desktop(scale, true).pixels(rect(0.0, 0.0, WIDTH, HEIGHT)))?,
            materials: [
                material(Material::Mica)?,
                material(Material::MicaAlt)?,
                material(Material::Acrylic)?,
                material(Material::Glass)?,
                material(Material::Fluent)?,
            ],
        })
    }
}

/// Draws the sample of a material into `area`, with the tint that it would have.
pub fn draw(
    canvas: &mut Canvas,
    samples: &mut Option<Samples>,
    area: Rect,
    material: Material,
    settings: &Settings,
    theme: &Theme,
) {
    let fits = |samples: &Samples| samples.dark == theme.dark && samples.scale == canvas.scale;
    if !samples.as_ref().is_some_and(fits) {
        *samples = Samples::new(canvas, theme.dark);
    }
    let Some(samples) = samples else { return };
    canvas.cover(&samples.desktop, area, theme.card);
    // The panel on it has the colors of its own material, whichever one is chosen.
    let theme = Theme::of(settings, material, theme.dark);
    // Wider cards show more of the desktop around the same panel, and narrow ones cut it off at the
    // right.
    let factor = area.height / HEIGHT;
    let around = (area.width - WIDTH * factor) / 2.0;
    let panel = rect(
        area.x + (around + PANEL.x * factor).max(PANEL.x * factor),
        area.y + PANEL.y * factor,
        (PANEL.width * factor).min(area.width - 2.0 * PANEL.x * factor),
        PANEL.height * factor,
    );
    let is_glass = material == Material::Glass;
    let round = if is_glass { 11.0 } else { 5.0 };
    canvas.shadow(
        panel.offset(0.0, 1.5),
        round,
        5.0,
        theme.shade.max(0.18) * 1.2,
    );
    canvas.cover(&samples.materials[material as usize], panel, round);
    let tint = tint_of(material, settings, &theme);
    canvas.fill(panel, round, theme.pane.alpha(tint));
    if is_glass {
        let line = Color::hex(0xffffff).alpha(if theme.dark { 0.4 } else { 0.9 });
        canvas.stroke(panel, round, line, 1.0);
    } else {
        canvas.stroke(panel, round, theme.outline.fade(1.4), 1.0);
    }

    if material == Material::Fluent {
        return fluent::draw_sample(canvas, panel, theme.dark);
    }
    let (x, width) = (panel.x + 5.0, panel.width - 10.0);
    let slip = theme.sheet;
    canvas.fill(rect(x, panel.y + 5.0, width, 7.0), 2.0, slip);
    canvas.fill(
        rect(x, panel.y + 15.0, width, 13.0),
        2.5,
        theme.tinted.fade(1.8),
    );
    canvas.fill(rect(x, panel.y + 31.0, width, 13.0), 2.5, slip);
    for (y, part) in [(18.5, 0.7), (23.0, 0.4), (34.5, 0.8), (39.0, 0.5)] {
        let bar = rect(x + 4.0, panel.y + y, (width - 8.0) * part, 2.0);
        canvas.fill(bar, 1.0, theme.text.alpha(0.36));
    }
}

/// How much of the color of a panel lies on its material. Glass never goes without.
fn tint_of(material: Material, settings: &Settings, theme: &Theme) -> f32 {
    let tint = settings.tint_of(material);
    match material {
        Material::Glass => theme.tint_of_panel(tint),
        _ => tint,
    }
}

/// What Windows does, in short: mica is the blurred wallpaper below a strong tint, its variant
/// has a weaker one, and acrylic shows whatever is behind the window. Glass does that as well and
/// bends it at its edge.
fn paint_material(material: Material, dark: bool, scale: f32) -> Pixels {
    let (blur, tint, strength) = match (material, dark) {
        (Material::Mica, false) => (14.0, 0xf3f3f3, 0.78),
        (Material::Mica, true) => (14.0, 0x202020, 0.8),
        (Material::MicaAlt, false) => (14.0, 0xcfd6e2, 0.36),
        (Material::MicaAlt, true) => (14.0, 0x121418, 0.5),
        (Material::Acrylic, false) => (2.4, 0xfcfcfc, 0.2),
        (Material::Acrylic, true) => (2.4, 0x242424, 0.32),
        (Material::Fluent, false) => (5.0, 0xf6f6f6, 0.62),
        (Material::Fluent, true) => (5.0, 0x2c2c2c, 0.68),
        (Material::Glass, false) => (1.3, 0xffffff, 0.0),
        (Material::Glass, true) => (1.3, 0x141519, 0.0),
    };
    let shows_window = matches!(
        material,
        Material::Acrylic | Material::Glass | Material::Fluent
    );
    let mut picture = Picture::desktop(scale, shows_window);
    picture.blur(blur * scale);
    if material == Material::Glass {
        picture.bend(PANEL);
    }
    let tint = Color::hex(tint);
    for color in &mut picture.colors {
        *color = color.mix(tint, strength);
    }
    picture.pixels(PANEL)
}

struct Picture {
    width: usize,
    height: usize,
    scale: f32,
    colors: Vec<Color>,
}

impl Picture {
    /// A hill below a pale sky, on request with a window in front of it.
    fn desktop(scale: f32, with_window: bool) -> Self {
        let (width, height) = ((WIDTH * scale) as usize, (HEIGHT * scale) as usize);
        let sky = [Color::hex(0x8fb0d6), Color::hex(0xd3dbe6)];
        let hill = Color::hex(0x6785ae);
        let (page, bar) = (Color::hex(0xfcfbf9), Color::hex(0xd6a48c));
        let mut colors = Vec::with_capacity(width * height);
        for row in 0..height {
            for column in 0..width {
                let (x, y) = ((column as f32 + 0.5) / scale, (row as f32 + 0.5) / scale);
                // How much of the pixel is inside, given the distance to the edge.
                let inside = |distance: f32| (distance * scale + 0.5).clamp(0.0, 1.0);
                let mut color = sky[0].mix(sky[1], (y / HEIGHT * 1.3).min(1.0));
                let top = 46.0 + 7.0 * (x / 19.0 + 3.4).sin();
                color = color.mix(hill, inside(y - top));
                if with_window {
                    let edge = |area: Rect| rounded_distance(area, 4.0, (x, y));
                    color = color.mix(page, inside(edge(WINDOW)));
                    let top = inside(edge(WINDOW).min(WINDOW.y + 8.0 - y));
                    color = color.mix(bar, top);
                }
                colors.push(color);
            }
        }
        Self {
            width,
            height,
            scale,
            colors,
        }
    }

    /// Three passes of averages come close to the usual soft blur.
    fn blur(&mut self, radius: f32) {
        let reach = (radius * 0.9).round().max(1.0) as isize;
        for _ in 0..3 {
            self.smooth(reach, self.width, self.height, 1, self.width);
            self.smooth(reach, self.height, self.width, self.width, 1);
        }
    }

    /// Averages along `lines` lines of `length` pixels that lie `step` apart from each other.
    fn smooth(&mut self, reach: isize, length: usize, lines: usize, step: usize, next: usize) {
        let mut line = Vec::with_capacity(length);
        for index in 0..lines {
            let start = index * next;
            line.clear();
            line.extend((0..length).map(|at| self.colors[start + at * step]));
            // The edges continue outwards.
            let at = |position: isize| line[position.clamp(0, length as isize - 1) as usize];
            let mut sum = [0.0f32; 3];
            let mut add = |color: Color, sign: f32| {
                for (sum, channel) in sum.iter_mut().zip([color.r, color.g, color.b]) {
                    *sum += channel * sign;
                }
                sum
            };
            for position in -reach..reach {
                add(at(position), 1.0);
            }
            for position in 0..length as isize {
                let [r, g, b] =
                    add(at(position + reach), 1.0).map(|sum| sum / (2 * reach + 1) as f32);
                self.colors[start + position as usize * step] = Color { r, g, b, a: 1.0 };
                add(at(position - reach), -1.0);
            }
        }
    }

    /// Draws what is at the rim of `area` in towards its middle.
    fn bend(&mut self, area: Rect) {
        const DEEP: f32 = 7.0;
        let before = self.colors.clone();
        let middle = (area.x + area.width / 2.0, area.y + area.height / 2.0);
        for row in 0..self.height {
            for column in 0..self.width {
                let place = [column, row].map(|at| (at as f32 + 0.5) / self.scale);
                let inside = rounded_distance(area, 11.0, (place[0], place[1]));
                let bend = (1.0 - inside.max(0.0) / DEEP).max(0.0).powi(2) * 0.7;
                let from = |at: f32, middle: f32, length: usize| {
                    let at = (at + (middle - at) * bend) * self.scale;
                    (at.max(0.0) as usize).min(length - 1)
                };
                let (x, y) = (
                    from(place[0], middle.0, self.width),
                    from(place[1], middle.1, self.height),
                );
                self.colors[row * self.width + column] = before[y * self.width + x];
            }
        }
    }

    fn pixels(&self, area: Rect) -> Pixels {
        let whole = |length: f32| (length * self.scale) as usize;
        let (left, top) = (whole(area.x), whole(area.y));
        let (width, height) = (whole(area.width), whole(area.height));
        let mut data = Vec::with_capacity(width * height * 4);
        for y in top..top + height {
            for color in &self.colors[y * self.width + left..][..width] {
                let channel = |value: f32| (value.clamp(0.0, 1.0) * 255.0).round() as u8;
                data.extend([channel(color.b), channel(color.g), channel(color.r), 255]);
            }
        }
        Pixels {
            width: width as u32,
            height: height as u32,
            data,
        }
    }
}

/// How far a point is inside of a rectangle with round corners; negative outside.
fn rounded_distance(area: Rect, radius: f32, (x, y): (f32, f32)) -> f32 {
    let across = (x - area.x - area.width / 2.0).abs() - area.width / 2.0 + radius;
    let down = (y - area.y - area.height / 2.0).abs() - area.height / 2.0 + radius;
    radius - across.max(0.0).hypot(down.max(0.0)) - across.max(down).min(0.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// How much the brightness varies within a picture.
    fn contrast(pixels: &Pixels) -> i32 {
        let light = pixels
            .data
            .chunks(4)
            .map(|pixel| pixel[..3].iter().map(|channel| *channel as i32).sum());
        let light: Vec<i32> = light.collect();
        light.iter().max().unwrap() - light.iter().min().unwrap()
    }

    #[test]
    fn the_sample_of_glass_is_as_clear_as_the_panel() {
        let area = rect(0.0, 0.0, 380.0, 560.0);
        for dark in [false, true] {
            for tint in [0.0, 0.3, 0.6, 1.0] {
                let settings = Settings {
                    glass_tint: tint,
                    ..Default::default()
                };
                let theme = Theme::of(&settings, Material::Glass, dark);
                let shown = tint_of(Material::Glass, &settings, &theme);
                assert_eq!(shown, theme.panel(area, tint).tint);
            }
        }
    }

    #[test]
    fn samples_differ_as_the_materials_do() {
        for dark in [false, true] {
            for scale in [1.0, 1.25, 1.5, 2.0] {
                let materials = [
                    Material::Mica,
                    Material::MicaAlt,
                    Material::Acrylic,
                    Material::Glass,
                ];
                let contrasts =
                    materials.map(|material| contrast(&paint_material(material, dark, scale)));
                assert!(contrasts.is_sorted_by(|a, b| a < b), "{contrasts:?}");
            }
        }
    }
}
