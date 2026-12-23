//! Changes to a picture as steps that can be undone.

use super::canvas::Color;
use crate::image::Pixels;

pub type Point = (f32, f32);

/// Part of a picture in its own pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Area {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Step {
    /// Keeps only this part.
    Crop(Area),
    /// A quarter turn clockwise.
    Turn,
    Lines {
        lines: Vec<Vec<Point>>,
        width: f32,
        color: Color,
    },
    /// Hides what is there behind blocks of this size.
    Mosaic(Area, u32),
}

pub struct Sketch {
    original: Pixels,
    pixels: Pixels,
    steps: Vec<Step>,
    undone: Vec<Step>,
}

impl Sketch {
    pub fn new(pixels: Pixels) -> Self {
        Self {
            original: pixels.clone(),
            pixels,
            steps: Vec::new(),
            undone: Vec::new(),
        }
    }

    pub fn pixels(&self) -> &Pixels {
        &self.pixels
    }

    pub fn size(&self) -> (u32, u32) {
        (self.pixels.width, self.pixels.height)
    }

    pub fn can_undo(&self) -> bool {
        !self.steps.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.undone.is_empty()
    }

    pub fn add(&mut self, step: Step) {
        apply(&mut self.pixels, &step);
        self.steps.push(step);
        self.undone.clear();
    }

    pub fn undo(&mut self) {
        let Some(step) = self.steps.pop() else { return };
        self.undone.push(step);
        self.pixels = self.original.clone();
        for step in &self.steps {
            apply(&mut self.pixels, step);
        }
    }

    pub fn redo(&mut self) {
        let Some(step) = self.undone.pop() else {
            return;
        };
        apply(&mut self.pixels, &step);
        self.steps.push(step);
    }
}

/// An arrow as lines: the shaft and its head.
pub fn arrow(from: Point, to: Point, width: f32) -> Vec<Vec<Point>> {
    let (dx, dy) = (to.0 - from.0, to.1 - from.1);
    let length = dx.hypot(dy);
    if length < 0.5 {
        return vec![vec![from, to]];
    }
    // Long arrows have larger heads.
    let size = (length * 0.05).clamp(width * 5.5, width * 10.0);
    let size = size.min(length * 0.6);
    let side = |angle: f32| {
        let (sin, cos) = angle.sin_cos();
        let (x, y) = (-dx / length * size, -dy / length * size);
        (to.0 + x * cos - y * sin, to.1 + x * sin + y * cos)
    };
    vec![vec![from, to], vec![side(0.55), to, side(-0.55)]]
}

/// The outline of a rectangle between two corners.
pub fn frame(from: Point, to: Point) -> Vec<Vec<Point>> {
    vec![vec![from, (to.0, from.1), to, (from.0, to.1), from]]
}

fn apply(pixels: &mut Pixels, step: &Step) {
    match step {
        Step::Crop(area) => crop(pixels, *area),
        Step::Turn => turn(pixels),
        Step::Lines {
            lines,
            width,
            color,
        } => draw_lines(pixels, lines, *width, *color),
        Step::Mosaic(area, block) => mosaic(pixels, *area, *block),
    }
}

/// The part of `area` that lies within the picture.
fn within(pixels: &Pixels, area: Area) -> Area {
    let (x, y) = (area.x.min(pixels.width), area.y.min(pixels.height));
    Area {
        x,
        y,
        width: area.width.min(pixels.width - x),
        height: area.height.min(pixels.height - y),
    }
}

fn crop(pixels: &mut Pixels, area: Area) {
    let area = within(pixels, area);
    if area.width == 0 || area.height == 0 {
        return;
    }
    let (row, length) = (pixels.width as usize * 4, area.width as usize * 4);
    let mut data = Vec::with_capacity(length * area.height as usize);
    for y in area.y..area.y + area.height {
        let start = y as usize * row + area.x as usize * 4;
        data.extend_from_slice(&pixels.data[start..start + length]);
    }
    *pixels = Pixels {
        width: area.width,
        height: area.height,
        data,
    };
}

fn turn(pixels: &mut Pixels) {
    let (width, height) = (pixels.width as usize, pixels.height as usize);
    let mut data = Vec::with_capacity(pixels.data.len());
    for x in 0..width {
        for y in (0..height).rev() {
            let at = (y * width + x) * 4;
            data.extend_from_slice(&pixels.data[at..at + 4]);
        }
    }
    *pixels = Pixels {
        width: pixels.height,
        height: pixels.width,
        data,
    };
}

/// Lines with round ends and smooth edges.
fn draw_lines(pixels: &mut Pixels, lines: &[Vec<Point>], width: f32, color: Color) {
    let reach = width / 2.0 + 1.0;
    // Whole pixels around some points, as far as they are in the picture.
    let around = |points: &[Point]| {
        let limit = |value: f32, length: u32| value.clamp(0.0, length as f32) as usize;
        let (mut left, mut top) = (f32::MAX, f32::MAX);
        let (mut right, mut bottom) = (f32::MIN, f32::MIN);
        for (x, y) in points {
            (left, right) = (left.min(*x), right.max(*x));
            (top, bottom) = (top.min(*y), bottom.max(*y));
        }
        (
            limit((left - reach).floor(), pixels.width),
            limit((top - reach).floor(), pixels.height),
            limit((right + reach).ceil(), pixels.width),
            limit((bottom + reach).ceil(), pixels.height),
        )
    };
    let all: Vec<Point> = lines.iter().flatten().copied().collect();
    let (left, top, right, bottom) = around(&all);
    if left >= right || top >= bottom {
        return;
    }
    // Where lines meet, they must not cover the picture twice.
    let row = right - left;
    let mut mask = vec![0.0f32; row * (bottom - top)];
    for line in lines {
        for index in 0..line.len().max(2) - 1 {
            let (Some(&from), Some(&to)) = (line.get(index), line.get(index + 1).or(line.last()))
            else {
                continue;
            };
            let (x0, y0, x1, y1) = around(&[from, to]);
            for y in y0..y1 {
                for x in x0..x1 {
                    let distance = distance((x as f32 + 0.5, y as f32 + 0.5), from, to);
                    let covered = (width / 2.0 + 0.5 - distance).clamp(0.0, 1.0);
                    let cell = &mut mask[(y - top) * row + x - left];
                    *cell = cell.max(covered);
                }
            }
        }
    }
    let ink = [color.b, color.g, color.r].map(|channel| channel * 255.0);
    for (index, covered) in mask.into_iter().enumerate() {
        if covered == 0.0 {
            continue;
        }
        let (x, y) = (left + index % row, top + index / row);
        let at = (y * pixels.width as usize + x) * 4;
        let pixel = &mut pixels.data[at..at + 4];
        let below = pixel[3] as f32 / 255.0 * (1.0 - covered);
        let alpha = covered + below;
        for (channel, ink) in pixel.iter_mut().zip(ink) {
            *channel = ((ink * covered + *channel as f32 * below) / alpha).round() as u8;
        }
        pixel[3] = (alpha * 255.0).round() as u8;
    }
}

fn distance((x, y): Point, from: Point, to: Point) -> f32 {
    let (dx, dy) = (to.0 - from.0, to.1 - from.1);
    let length = dx * dx + dy * dy;
    let along = if length > 0.0 {
        (((x - from.0) * dx + (y - from.1) * dy) / length).clamp(0.0, 1.0)
    } else {
        0.0
    };
    (x - from.0 - along * dx).hypot(y - from.1 - along * dy)
}

fn mosaic(pixels: &mut Pixels, area: Area, block: u32) {
    let area = within(pixels, area);
    let block = block.max(1);
    let row = pixels.width as usize;
    for top in (area.y..area.y + area.height).step_by(block as usize) {
        for left in (area.x..area.x + area.width).step_by(block as usize) {
            let bottom = (top + block).min(area.y + area.height);
            let right = (left + block).min(area.x + area.width);
            let cells = || {
                (top..bottom).flat_map(move |y| {
                    (left..right).map(move |x| (y as usize * row + x as usize) * 4)
                })
            };
            let (mut sum, mut alpha, mut count) = ([0u64; 3], 0u64, 0u64);
            for at in cells() {
                let weight = pixels.data[at + 3] as u64;
                for (sum, channel) in sum.iter_mut().zip(&pixels.data[at..at + 3]) {
                    *sum += *channel as u64 * weight;
                }
                alpha += weight;
                count += 1;
            }
            let [blue, green, red] = sum.map(|sum| (sum / alpha.max(1)) as u8);
            let average = [blue, green, red, (alpha / count.max(1)) as u8];
            for at in cells() {
                pixels.data[at..at + 4].copy_from_slice(&average);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each pixel is its own number, from the top left.
    fn sample(width: u32, height: u32) -> Pixels {
        Pixels {
            width,
            height,
            data: (0..width * height)
                .flat_map(|index| [index as u8, 0, 0, 255])
                .collect(),
        }
    }

    fn numbers(sketch: &Sketch) -> Vec<u8> {
        sketch.pixels.data.chunks(4).map(|pixel| pixel[0]).collect()
    }

    fn area(x: u32, y: u32, width: u32, height: u32) -> Area {
        Area {
            x,
            y,
            width,
            height,
        }
    }

    #[test]
    fn steps_can_be_undone_and_repeated() {
        let mut sketch = Sketch::new(sample(3, 2));
        sketch.add(Step::Turn);
        assert_eq!(sketch.size(), (2, 3));
        assert_eq!(numbers(&sketch), [3, 0, 4, 1, 5, 2]);
        sketch.add(Step::Crop(area(1, 1, 9, 2)));
        assert_eq!((sketch.size(), numbers(&sketch)), ((1, 2), vec![1, 2]));
        sketch.undo();
        assert_eq!(numbers(&sketch), [3, 0, 4, 1, 5, 2]);
        sketch.undo();
        assert_eq!(numbers(&sketch), [0, 1, 2, 3, 4, 5]);
        assert!(!sketch.can_undo() && sketch.can_redo());
        sketch.redo();
        assert_eq!(sketch.size(), (2, 3));
        sketch.add(Step::Turn);
        assert!(!sketch.can_redo());
    }

    #[test]
    fn lines_cover_what_is_below_them_and_nothing_else() {
        let mut sketch = Sketch::new(sample(9, 9));
        let red = Color::hex(0xff0000);
        sketch.add(Step::Lines {
            lines: vec![vec![(-5.0, 4.5), (20.0, 4.5)]],
            width: 1.0,
            color: red,
        });
        let pixel = |x: usize, y: usize| {
            let at = (y * 9 + x) * 4;
            sketch.pixels.data[at..at + 4].to_vec()
        };
        assert_eq!(pixel(0, 4), [0, 0, 255, 255]);
        assert_eq!(pixel(8, 4), [0, 0, 255, 255]);
        assert_eq!(pixel(3, 2), [21, 0, 0, 255]);
        // Completely outside, and a single point: neither may fail.
        for point in [(-50.0, -50.0), (4.0, 4.0), (900.0, 3.0)] {
            sketch.add(Step::Lines {
                lines: vec![vec![point]],
                width: 3.0,
                color: red,
            });
        }
        assert_eq!(sketch.pixels.data[(4 * 9 + 4) * 4 + 2], 255);
    }

    #[test]
    fn transparent_pixels_take_the_color_of_the_line() {
        let mut sketch = Sketch::new(Pixels {
            width: 1,
            height: 1,
            data: vec![0, 0, 0, 0],
        });
        sketch.add(Step::Lines {
            lines: vec![vec![(0.5, 0.5)]],
            width: 0.5,
            color: Color::hex(0x00ff00),
        });
        assert_eq!(sketch.pixels.data, [0, 255, 0, 191]);
    }

    #[test]
    fn mosaics_hide_differences() {
        let mut sketch = Sketch::new(sample(4, 2));
        sketch.add(Step::Mosaic(area(1, 0, 20, 20), 2));
        assert_eq!(numbers(&sketch), [0, 3, 3, 5, 4, 3, 3, 5]);
    }

    #[test]
    fn arrows_point_at_their_end() {
        let lines = arrow((0.0, 0.0), (100.0, 0.0), 4.0);
        assert_eq!(lines[1][1], (100.0, 0.0));
        let (one, other) = (lines[1][0], lines[1][2]);
        assert!(one.0 < 100.0 && (one.0 - other.0).abs() < 0.01);
        assert!((one.1 + other.1).abs() < 0.01 && one.1 != other.1);
        assert_eq!(arrow((1.0, 1.0), (1.0, 1.0), 4.0).len(), 1);
    }
}
