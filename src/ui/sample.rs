//! Small pictures that show what each material does with the desktop behind the panel.

use super::canvas::{Bitmap, Canvas, Color, Rect, rect};
use super::theme::Theme;
use crate::image::Pixels;
use crate::settings::{Material, Settings};

/// Size of a sample, and where the panel and another window are on it.
const WIDTH: f32 = 100.0;
const HEIGHT: f32 = 78.0;
const PANEL: Rect = rect(10.0, 9.0, 58.0, 60.0);
const WINDOW: Rect = rect(38.0, 26.0, 53.0, 43.0);

/// A desktop and what can be seen of it through each material.
pub struct Samples {
    dark: bool,
    scale: f32,
    desktop: Bitmap,
    materials: [Bitmap; 3],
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
    canvas.cover(&samples.desktop, area, 7.0);
    // Wider cards show more of the desktop around the same panel.
    let factor = area.height / HEIGHT;
    let panel = rect(
        area.x + (area.width - WIDTH * factor) / 2.0 + PANEL.x * factor,
        area.y + PANEL.y * factor,
        PANEL.width * factor,
        PANEL.height * factor,
    );
    let tint = if material == Material::Acrylic {
        settings.acrylic_tint
    } else {
        settings.mica_tint
    };
    canvas.shadow(panel.offset(0.0, 1.5), 5.0, 5.0, theme.shade * 1.2);
    canvas.bitmap(&samples.materials[material as usize], panel, 5.0);
    canvas.fill(panel, 5.0, theme.backdrop.alpha(tint));
    canvas.stroke(panel, 5.0, theme.outline.fade(1.4), 1.0);

    let (x, width) = (panel.x + 6.0, panel.width - 12.0);
    canvas.fill(
        rect(x, panel.y + 6.0, width, 7.0),
        2.5,
        theme.text.alpha(0.1),
    );
    canvas.fill(rect(x, panel.y + 18.0, width, 15.0), 3.0, theme.tinted);
    for (y, part) in [(22.0, 0.7), (27.0, 0.4), (40.0, 0.8), (45.0, 0.5)] {
        let bar = rect(x + 4.0, panel.y + y, (width - 8.0) * part, 2.0);
        canvas.fill(bar, 1.0, theme.text.alpha(0.32));
    }
}

/// What Windows does, in short: mica is the blurred wallpaper below a strong tint, its variant
/// has a weaker one, and acrylic shows whatever is behind the window.
fn paint_material(material: Material, dark: bool, scale: f32) -> Pixels {
    let (blur, tint, strength) = match (material, dark) {
        (Material::Mica, false) => (14.0, 0xf3f3f3, 0.72),
        (Material::Mica, true) => (14.0, 0x202020, 0.76),
        (Material::MicaAlt, false) => (14.0, 0xdfe3ea, 0.4),
        (Material::MicaAlt, true) => (14.0, 0x15171b, 0.54),
        (Material::Acrylic, false) => (3.2, 0xfcfcfc, 0.3),
        (Material::Acrylic, true) => (3.2, 0x242424, 0.42),
    };
    let mut picture = Picture::desktop(scale, material == Material::Acrylic);
    picture.blur(blur * scale);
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
    /// Hills below an evening sky, on request with a window in front of them.
    fn desktop(scale: f32, with_window: bool) -> Self {
        let (width, height) = ((WIDTH * scale) as usize, (HEIGHT * scale) as usize);
        let sky = [Color::hex(0x5f9be8), Color::hex(0xf6b7a8)];
        let sun = Color::hex(0xffe2a0);
        let hills = [Color::hex(0x7a78c8), Color::hex(0x3f5fae)];
        let (page, bar) = (Color::hex(0xfffaf3), Color::hex(0xf08a4b));
        let mut colors = Vec::with_capacity(width * height);
        for row in 0..height {
            for column in 0..width {
                let (x, y) = ((column as f32 + 0.5) / scale, (row as f32 + 0.5) / scale);
                // How much of the pixel is inside, given the distance to the edge.
                let inside = |distance: f32| (distance * scale + 0.5).clamp(0.0, 1.0);
                let mut color = sky[0].mix(sky[1], (y / HEIGHT * 1.3).min(1.0));
                color = color.mix(sun, inside(9.0 - (x - 82.0).hypot(y - 15.0)));
                let far = 50.0 + 7.0 * (x / 13.0 + 0.6).sin();
                color = color.mix(hills[0], inside(y - far));
                let near = 63.0 + 6.0 * (x / 19.0 + 3.4).sin();
                color = color.mix(hills[1], inside(y - near));
                if with_window {
                    let edge = |area: Rect| rounded_distance(area, 4.0, (x, y));
                    color = color.mix(page, inside(edge(WINDOW)));
                    let top = inside(edge(WINDOW).min(WINDOW.y + 9.0 - y));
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
    fn samples_differ_as_the_materials_do() {
        for dark in [false, true] {
            for scale in [1.0, 1.25, 1.5, 2.0] {
                let [mica, alt, acrylic] = [Material::Mica, Material::MicaAlt, Material::Acrylic]
                    .map(|material| contrast(&paint_material(material, dark, scale)));
                assert!(mica < alt && alt < acrylic, "{mica} {alt} {acrylic}");
            }
        }
    }
}
