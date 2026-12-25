//! Pieces of glass, painted by the processor.
//!
//! `lens` in `glass.hlsl` says what they look like, and this does the same. The shaders run on the
//! processor as well, but they have to work out every pixel from nothing. Here only the corners are, as
//! everything between them is the same all along the edge but for what lies below. That takes a tenth of
//! the time, and no shader has to be compiled before the panel can appear. See docs/adr/0007.

use std::arch::x86_64::*;
use std::ops::{Add, Div, Mul, Sub};
use std::sync::Mutex;

use windows::Win32::Foundation::RECT;

use super::canvas::Color;
use super::glass::{Constants, GRAY, Lean, is_empty, overlap};
use crate::image::Pixels;

/// How many times what lies below is made half as large.
const LEVELS: usize = 5;
/// Two pixels are read at once, also at the end of a picture.
const SPARE: usize = 4;
/// Places at which it is worked out what the rim mirrors, in pixels at a scale of 100 %. That is so
/// blurred that the pixels between them can be made up.
const MIRROR_STEP: f32 = 4.0;
/// More threads do not make it faster by much.
pub const THREADS: usize = 4;
/// How many lines of glass a thread paints before it looks for more.
const BAND: usize = 8;
/// The distance over which a slope is measured, in design units.
const STEP: f32 = 1.25;

// ---- four numbers at once ----

/// The same for four pixels. The program is compiled to be small, so that the compiler does not do this
/// by itself.
#[derive(Clone, Copy)]
struct Four(__m128);

macro_rules! operator {
    ($trait:ident, $name:ident, $what:ident) => {
        impl $trait for Four {
            type Output = Self;
            #[inline(always)]
            fn $name(self, other: Self) -> Self {
                Self(unsafe { $what(self.0, other.0) })
            }
        }
        impl $trait<f32> for Four {
            type Output = Self;
            #[inline(always)]
            fn $name(self, other: f32) -> Self {
                Self(unsafe { $what(self.0, _mm_set1_ps(other)) })
            }
        }
    };
}
operator!(Add, add, _mm_add_ps);
operator!(Sub, sub, _mm_sub_ps);
operator!(Mul, mul, _mm_mul_ps);
operator!(Div, div, _mm_div_ps);

#[inline(always)]
fn all(value: f32) -> Four {
    Four(unsafe { _mm_set1_ps(value) })
}

impl Four {
    #[inline(always)]
    fn max(self, other: f32) -> Self {
        self.larger(all(other))
    }

    #[inline(always)]
    fn min(self, other: f32) -> Self {
        Self(unsafe { _mm_min_ps(self.0, _mm_set1_ps(other)) })
    }

    #[inline(always)]
    fn larger(self, other: Self) -> Self {
        Self(unsafe { _mm_max_ps(self.0, other.0) })
    }

    #[inline(always)]
    fn abs(self) -> Self {
        Self(unsafe { _mm_andnot_ps(_mm_set1_ps(-0.0), self.0) })
    }

    #[inline(always)]
    fn negative(self) -> Self {
        all(0.0) - self
    }

    /// 1 without this.
    #[inline(always)]
    fn rest(self) -> Self {
        all(1.0) - self
    }

    #[inline(always)]
    fn sqrt(self) -> Self {
        Self(unsafe { _mm_sqrt_ps(self.0) })
    }

    /// From 0 to 1.
    #[inline(always)]
    fn part(self) -> Self {
        self.max(0.0).min(1.0)
    }

    #[inline(always)]
    fn smooth(self, from: f32, to: f32) -> Self {
        let t = ((self - from) * (1.0 / (to - from))).part();
        t * t * (all(3.0) - t * 2.0)
    }

    /// On the way from this to another one.
    #[inline(always)]
    fn to(self, other: Self, way: Self) -> Self {
        self + (other - self) * way
    }

    #[inline(always)]
    fn below(self, limit: f32) -> Self {
        Self(unsafe { _mm_cmplt_ps(self.0, _mm_set1_ps(limit)) })
    }

    /// One of two values, where this was the result of a comparison.
    #[inline(always)]
    fn pick(self, yes: Self, no: Self) -> Self {
        Self(unsafe { _mm_or_ps(_mm_and_ps(self.0, yes.0), _mm_andnot_ps(self.0, no.0)) })
    }

    #[inline(always)]
    fn is_all(self) -> bool {
        unsafe { _mm_movemask_ps(self.0) == 0b1111 }
    }

    /// 2 to the power of this, to about six digits.
    fn exp2(self) -> Self {
        unsafe {
            let limited = self.max(-126.0).min(126.0);
            let whole = _mm_cvtps_epi32(limited.0);
            let y = (limited - Self(_mm_cvtepi32_ps(whole))) * std::f32::consts::LN_2;
            let sum = y * (1.0 / 120.0) + 1.0 / 24.0;
            let sum = (sum * y + 1.0 / 6.0) * y + 0.5;
            let sum = (sum * y + 1.0) * y + 1.0;
            let power = _mm_slli_epi32::<23>(_mm_add_epi32(whole, _mm_set1_epi32(127)));
            sum * Self(_mm_castsi128_ps(power))
        }
    }

    fn exp(self) -> Self {
        (self * std::f32::consts::LOG2_E).exp2()
    }

    /// Of numbers above 0.
    fn log2(self) -> Self {
        unsafe {
            // The part after the point comes to be around 1.
            let bits = _mm_castps_si128(self.0);
            let shifted = _mm_sub_epi32(bits, _mm_set1_epi32(0x3f35_04f3));
            let power = _mm_srai_epi32::<23>(shifted);
            let m = Self(_mm_castsi128_ps(_mm_sub_epi32(
                bits,
                _mm_slli_epi32::<23>(power),
            )));
            let t = (m - 1.0) / (m + 1.0);
            let square = t * t;
            let sum = (square * (1.0 / 7.0) + 1.0 / 5.0) * square + 1.0 / 3.0;
            let sum = (sum * square + 1.0) * t * (2.0 * std::f32::consts::LOG2_E);
            sum + Self(_mm_cvtepi32_ps(power))
        }
    }

    /// Nothing below 0 is raised to a power here.
    fn pow(self, power: f32) -> Self {
        (self.max(1e-20).log2() * power).exp2()
    }

    /// What the original makes of darkening a linear color, for one of the screen.
    #[inline(always)]
    fn dim(self) -> Self {
        self.part().pow(1.0 / 2.2)
    }

    #[inline(always)]
    fn each(self) -> [f32; 4] {
        unsafe { std::mem::transmute(self.0) }
    }
}

// ---- colors ----

/// Blue, green, red and how much is seen of what lies below, or how opaque it is, from 0 to 1.
type Shade = Four;

#[inline(always)]
fn shade([r, g, b]: [f32; 3], last: f32) -> Shade {
    Four(unsafe { _mm_setr_ps(b, g, r, last) })
}

/// The largest of the three colors.
#[inline(always)]
fn brightest(color: Shade) -> f32 {
    unsafe {
        let green = _mm_shuffle_ps::<0b01_01_01_01>(color.0, color.0);
        let red = _mm_shuffle_ps::<0b10_10_10_10>(color.0, color.0);
        _mm_cvtss_f32(_mm_max_ss(_mm_max_ss(color.0, green), red))
    }
}

#[inline(always)]
fn last(color: Shade) -> f32 {
    unsafe { _mm_cvtss_f32(_mm_shuffle_ps::<0b11_11_11_11>(color.0, color.0)) }
}

/// The colors of one, and the last part of another.
#[inline(always)]
fn joined(color: Shade, other: Shade) -> Shade {
    unsafe {
        let high = _mm_shuffle_ps::<0b11_11_10_10>(color.0, other.0);
        Four(_mm_shuffle_ps::<0b10_00_01_00>(color.0, high))
    }
}

#[inline(always)]
unsafe fn read(from: *const u8) -> Shade {
    unsafe {
        let pixel = _mm_cvtsi32_si128(from.cast::<i32>().read_unaligned());
        let zero = _mm_setzero_si128();
        let wide = _mm_unpacklo_epi16(_mm_unpacklo_epi8(pixel, zero), zero);
        Four(_mm_cvtepi32_ps(wide)) * (1.0 / 255.0)
    }
}

#[inline(always)]
unsafe fn write(to: *mut u8, color: Shade) {
    unsafe {
        let wide = _mm_cvtps_epi32((color * 255.0).0);
        let narrow = _mm_packs_epi32(wide, wide);
        let pixel = _mm_cvtsi128_si32(_mm_packus_epi16(narrow, narrow));
        to.cast::<i32>().write_unaligned(pixel);
    }
}

fn smooth(from: f32, to: f32, at: f32) -> f32 {
    let t = ((at - from) / (to - from)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

// ---- what lies below ----

/// What was drawn so far above the color of the panel, and smaller and smaller pictures of it. The last
/// part of its pixels is how much of the panel itself can be seen.
pub struct Below {
    /// Where the pictures begin on the canvas.
    corner: (i32, i32),
    levels: Vec<Pixels>,
}

impl Below {
    /// `content` was drawn at `corner`, which has to be a whole pixel of the smallest picture.
    pub fn new(content: &Pixels, corner: (i32, i32), surface: [f32; 3]) -> Self {
        let [r, g, b] = surface.map(|part| (part * 255.0).round() as i16);
        let mut data = Vec::with_capacity(content.data.len() + SPARE);
        unsafe {
            let zero = _mm_setzero_si128();
            let color = _mm_setr_epi16(b, g, r, 255, b, g, r, 255);
            let colors = _mm_setr_epi16(-1, -1, -1, 0, -1, -1, -1, 0);
            let half = _mm_set1_epi16(128);
            let mut to: *mut u8 = data.as_mut_ptr();
            for pixels in content.data.as_chunks::<8>().0 {
                let own = _mm_loadl_epi64(pixels.as_ptr().cast());
                let own = _mm_unpacklo_epi8(own, zero);
                let opaque = _mm_shufflelo_epi16::<0b11_11_11_11>(own);
                let opaque = _mm_shufflehi_epi16::<0b11_11_11_11>(opaque);
                let left = _mm_sub_epi16(_mm_set1_epi16(255), opaque);
                // Divided by 255.
                let shown = _mm_add_epi16(_mm_mullo_epi16(left, color), half);
                let shown = _mm_add_epi16(shown, _mm_srli_epi16::<8>(shown));
                let shown = _mm_srli_epi16::<8>(shown);
                let sum = _mm_add_epi16(_mm_and_si128(own, colors), shown);
                _mm_storel_epi64(to.cast(), _mm_packus_epi16(sum, sum));
                to = to.add(8);
            }
            data.set_len(content.data.len() / 8 * 8);
        }
        if let Some(pixel) = content.data.as_chunks::<8>().1.first_chunk::<4>() {
            let left = 255 - u16::from(pixel[3]);
            let over = |own: u8, below: i16| {
                (u16::from(own) + (left * below as u16 + 127) / 255).min(255) as u8
            };
            let [blue, green, red, _] = *pixel;
            data.extend([over(blue, b), over(green, g), over(red, r), left as u8]);
        }
        data.extend([0; SPARE]);
        let mut levels = vec![Pixels {
            width: content.width,
            height: content.height,
            data,
        }];
        while levels.len() < LEVELS {
            levels.push(halved(&levels[levels.len() - 1]));
        }
        Self { corner, levels }
    }

    /// The color around a place in pixels of the canvas, from one level or between two.
    #[inline(always)]
    fn at(&self, x: f32, y: f32, level: f32) -> Shade {
        let (x, y) = (x - self.corner.0 as f32, y - self.corner.1 as f32);
        let level = level.clamp(0.0, (LEVELS - 1) as f32);
        let (first, way) = (level as usize, level.fract());
        let color = between(&self.levels[first], x, y, 1.0 / (1 << first) as f32);
        if way < 0.004 {
            return color;
        }
        let other = between(&self.levels[first + 1], x, y, 0.5 / (1 << first) as f32);
        color.to(other, all(way))
    }
}

impl Below {
    #[inline(always)]
    fn bent(&self, bit: &Bit) -> Shade {
        let [x, y] = bit.at;
        let seen = self.at(x, y, bit.level);
        self.split(seen, (x, y), bit.split, bit.level)
    }

    /// The same for so many pixels beside each other. Each shows what is `step` further to the right
    /// than the last one, and red and blue are only from above and below.
    fn line(&self, bit: &Bit, step: f32, count: usize) -> Vec<Shade> {
        let level = bit.level.clamp(0.0, (LEVELS - 1) as f32);
        let (first, way) = (level as usize, level.fract());
        let line = self.level_line(first, bit, step, count);
        if way < 0.004 {
            return line;
        }
        let other = self.level_line(first + 1, bit, step, count);
        let both = line.into_iter().zip(other);
        both.map(|(one, other)| one.to(other, all(way))).collect()
    }

    fn level_line(&self, level: usize, bit: &Bit, step: f32, count: usize) -> Vec<Shade> {
        let pixels = &self.levels[level];
        let (width, height) = (pixels.width as usize, pixels.height as usize);
        let scale = 1.0 / (1 << level) as f32;
        let start = (bit.at[0] - self.corner.0 as f32) * scale - 0.5;
        let place = |index: usize| {
            let at = (start + index as f32 * step * scale).clamp(0.0, (width - 1) as f32);
            (at as usize, at.fract())
        };
        let ends = [place(0).0, place(count - 1).0];
        let (left, right) = (ends[0].min(ends[1]), ends[0].max(ends[1]) + 1);
        // Two lines and how much there is of each, for a color that is from so far below.
        let lines = |down: f32| {
            let at = (bit.at[1] + down - self.corner.1 as f32) * scale - 0.5;
            let at = ((at * 256.0 + 0.5) as i32).clamp(0, (height as i32 - 1) * 256);
            let (row, way) = ((at >> 8) as usize, (at & 255) as i16);
            let first = &pixels.data[(row * width + left) * 4..];
            let second = &pixels.data[((row + 1).min(height - 1) * width + left) * 4..];
            (first, second, way)
        };
        let down = bit.split[1];
        // The order of the bytes is blue, green, red and how much is seen.
        let parts = if down.abs() <= 0.03 {
            vec![(lines(0.0), [-1i16; 4])]
        } else {
            vec![
                (lines(0.0), [0, -1, 0, -1]),
                (lines(down), [0, 0, -1, 0]),
                (lines(-down), [-1, 0, 0, 0]),
            ]
        };
        // 256 times as much as they are, for two pixels at once.
        let mut mixed = vec![[0u16; 8]; (right + 1 - left).div_ceil(2) + 1];
        for (index, to) in mixed.iter_mut().enumerate() {
            // The last ones are only there so that none is missing.
            let at = (8 * index).min((width - 1 - left) * 4);
            unsafe {
                let zero = _mm_setzero_si128();
                let mut sum = zero;
                for ((one, other, way), [blue, green, red, seen]) in &parts {
                    let load = |from: &[u8]| {
                        let two = _mm_loadl_epi64(from[at..at + 8].as_ptr().cast());
                        _mm_unpacklo_epi8(two, zero)
                    };
                    let one = _mm_mullo_epi16(load(one), _mm_set1_epi16(256 - way));
                    let other = _mm_mullo_epi16(load(other), _mm_set1_epi16(*way));
                    let (b, g, r, s) = (*blue, *green, *red, *seen);
                    let mask = _mm_setr_epi16(b, g, r, s, b, g, r, s);
                    sum = _mm_or_si128(sum, _mm_and_si128(_mm_add_epi16(one, other), mask));
                }
                _mm_storeu_si128(to.as_mut_ptr().cast(), sum);
            }
        }
        let mixed = mixed.as_flattened().as_chunks::<4>().0;
        let one = |index: usize| unsafe {
            let (at, way) = place(index);
            let two = _mm_loadu_si128(mixed[at - left..at - left + 2].as_ptr().cast());
            let zero = _mm_setzero_si128();
            let one = Four(_mm_cvtepi32_ps(_mm_unpacklo_epi16(two, zero)));
            let other = Four(_mm_cvtepi32_ps(_mm_unpackhi_epi16(two, zero)));
            one.to(other, all(way)) * (1.0 / (255.0 * 256.0))
        };
        (0..count).map(one).collect()
    }

    /// Takes red and blue from a little further away on each side.
    #[inline(always)]
    fn split(&self, seen: Shade, (x, y): (f32, f32), [right, down]: [f32; 2], level: f32) -> Shade {
        // Nobody can see less.
        if right.abs().max(down.abs()) <= 0.03 {
            return seen;
        }
        let red = self.at(x + right, y + down, level);
        let blue = self.at(x - right, y - down, level);
        unsafe {
            let colors = _mm_move_ss(seen.0, blue.0);
            let high = _mm_shuffle_ps::<0b11_11_10_10>(red.0, seen.0);
            Four(_mm_shuffle_ps::<0b10_00_01_00>(colors, high))
        }
    }
}

/// The color between the four pixels around a place. Behind the last pixel are `SPARE` more bytes.
#[inline(always)]
fn between(pixels: &Pixels, x: f32, y: f32, scale: f32) -> Shade {
    let (width, height) = (pixels.width as i32, pixels.height as i32);
    // In parts of a pixel that make no difference.
    let place = |at: f32, count: i32| {
        let at = ((at * scale - 0.5) * 256.0 + 0.5) as i32;
        let at = at.clamp(0, (count - 1) * 256);
        (at >> 8, at & 255)
    };
    let ((column, right), (row, below)) = (place(x, width), place(y, height));
    let under = i32::from(row + 1 < height) as usize * width as usize * 4;
    unsafe {
        let at = pixels.data.as_ptr();
        let at = at.add((row * width + column) as usize * 4);
        let zero = _mm_setzero_si128();
        // Two pixels beside each other.
        let line = |at: *const u8| _mm_unpacklo_epi8(_mm_loadl_epi64(at.cast()), zero);
        let above = _mm_mullo_epi16(line(at), _mm_set1_epi16(256 - below as i16));
        let sum = _mm_mullo_epi16(line(at.add(under)), _mm_set1_epi16(below as i16));
        let sum = _mm_add_epi16(above, sum);
        // 256 times as much as they are, so everything fits exactly.
        let (left, next) = (_mm_unpacklo_epi16(sum, zero), _mm_unpackhi_epi16(sum, zero));
        let color = Four(_mm_cvtepi32_ps(left));
        let color = if right == 0 {
            color
        } else {
            color.to(Four(_mm_cvtepi32_ps(next)), all(right as f32 / 256.0))
        };
        color * (1.0 / (255.0 * 256.0))
    }
}

/// Every pixel is the average of four.
fn halved(pixels: &Pixels) -> Pixels {
    let (width, height) = (pixels.width as usize, pixels.height as usize);
    let (across, down) = (width.div_ceil(2), height.div_ceil(2));
    let mut data = vec![0u8; across * down * 4 + SPARE];
    for (row, line) in data.chunks_exact_mut(across * 4).take(down).enumerate() {
        let start = |row: usize| row.min(height - 1) * width * 4;
        let (first, second) = (start(2 * row), start(2 * row + 1));
        for (column, pixel) in line.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let (left, right) = (8 * column, (8 * column + 4).min(width * 4 - 4));
            unsafe {
                let one = |at: usize| {
                    let from = pixels.data.as_ptr().add(at).cast::<i32>();
                    _mm_unpacklo_epi8(
                        _mm_cvtsi32_si128(from.read_unaligned()),
                        _mm_setzero_si128(),
                    )
                };
                let above = _mm_add_epi16(one(first + left), one(first + right));
                let below = _mm_add_epi16(one(second + left), one(second + right));
                let sum = _mm_add_epi16(_mm_add_epi16(above, below), _mm_set1_epi16(2));
                let average = _mm_srli_epi16::<2>(sum);
                *pixel = _mm_cvtsi128_si32(_mm_packus_epi16(average, average)).to_le_bytes();
            }
        }
    }
    Pixels {
        width: across as u32,
        height: down as u32,
        data,
    }
}

// ---- the glass ----

/// What lies below, out of focus, in large pixels.
struct Frost {
    corner: (f32, f32),
    cell: f32,
    size: (usize, usize),
    cells: Vec<Shade>,
}

impl Frost {
    /// `softness` is in pixels.
    fn new(below: &Below, softness: f32) -> Self {
        // Nothing smaller than the blur is left to see.
        let level = if softness > 6.0 { 2 } else { 1 };
        let cell = (1 << level) as f32;
        let pixels = &below.levels[level];
        let size = (pixels.width as usize, pixels.height as usize);
        let sigma = softness / cell;
        let reach = (2.5 * sigma).ceil() as usize;
        let weight = |at: usize| (-0.5 * (at as f32 / sigma).powi(2)).exp();
        let total = 1.0 + 2.0 * (1..=reach).map(weight).sum::<f32>();
        let weights: Vec<f32> = (0..=reach).map(|at| weight(at) / total).collect();
        let last = pixels.data.len() - SPARE;
        let cells = pixels.data[..last].as_chunks::<4>().0.iter();
        let cells: Vec<Shade> = cells.map(|pixel| unsafe { read(pixel.as_ptr()) }).collect();
        let blurred = |cells: &[Shade], (length, step): (usize, usize)| -> Vec<Shade> {
            let one = |index: usize| {
                let place = index / step % length;
                let start = index - place * step;
                let mut sum = cells[index] * weights[0];
                for (away, weight) in weights.iter().enumerate().skip(1) {
                    let before = cells[start + place.saturating_sub(away) * step];
                    let after = cells[start + (place + away).min(length - 1) * step];
                    sum = sum + (before + after) * *weight;
                }
                sum
            };
            (0..cells.len()).map(one).collect()
        };
        let cells = blurred(&cells, (size.0, 1));
        let cells = blurred(&cells, (size.1, size.0));
        Self {
            corner: (below.corner.0 as f32, below.corner.1 as f32),
            cell,
            size,
            cells,
        }
    }

    #[inline(always)]
    fn at(&self, x: f32, y: f32) -> Shade {
        let place = |at: f32, corner: f32, count: usize| {
            let at = ((at - corner) / self.cell - 0.5).clamp(0.0, (count - 1) as f32);
            let first = at as usize;
            (
                first,
                usize::from(first + 1 < count),
                all(at - first as f32),
            )
        };
        let (column, next, right) = place(x, self.corner.0, self.size.0);
        let (row, under, below) = place(y, self.corner.1, self.size.1);
        let at = row * self.size.0 + column;
        let line = |at: usize| self.cells[at].to(self.cells[at + next], right);
        line(at).to(line(at + under * self.size.0), below)
    }
}

/// How a pixel is put together from what lies below. All that has to do with it alone.
#[derive(Clone, Copy)]
struct Bit {
    /// How much of the glass is there, and how opaque its shadow is where it is not.
    mask: f32,
    shadow: f32,
    is_flat: bool,
    /// Where it shows what lies below, in pixels of the canvas, how far away red and blue are from
    /// that each way, and how blurred it is.
    at: [f32; 2],
    split: [f32; 2],
    level: f32,
    /// What is multiplied with that and added to it.
    much: Shade,
    more: Shade,
    /// The light on the rim, how much of it comes back from below, and from the other side.
    light: f32,
    down: f32,
    back: f32,
    /// How much it mirrors.
    mirrored: f32,
    /// How much of all that the lines on the rim leave, and what is added at last.
    open: f32,
    late: Shade,
}

/// What the rim mirrors, at places with some distance.
struct Mirror {
    corner: (f32, f32),
    step: f32,
    columns: usize,
    rows: usize,
    /// What is out there, and what lies below the glass.
    seen: Vec<(Shade, Shade)>,
}

/// A piece of glass on the canvas.
pub struct Glass<'a> {
    constants: Constants,
    below: Option<&'a Below>,
    mirror: Option<Mirror>,
    frost: Option<Frost>,
    /// Within this all pixels of a line are the same but for what lies below.
    even: RECT,
}

impl<'a> Glass<'a> {
    /// Without something below, it lies on nothing but the panel.
    pub fn new(constants: Constants, below: Option<&'a Below>) -> Self {
        let mut glass = Self {
            constants,
            below: below.filter(|_| constants.is_clear > 0.5 && constants.tint < 1.0),
            mirror: None,
            frost: None,
            even: RECT::default(),
        };
        glass.even = glass.find_even();
        if constants.frost_blur > 0.0 {
            let softness = constants.frost_blur * constants.unit;
            glass.frost = glass.below.map(|below| Frost::new(below, softness));
        }
        let mirrors = constants.mirror[0] + constants.mirror[1] > 0.0 && constants.rim > 0.0;
        glass.mirror = below
            .filter(|_| mirrors)
            .map(|below| glass.look_around(below));
        glass
    }

    fn find_even(&self) -> RECT {
        let c = &self.constants;
        if c.droplet[1] > 0.0 {
            return RECT::default();
        }
        let bends = c.radial[0].max(c.radial[1]) * c.unit;
        let (end, is_radial) = if bends > 0.0 {
            // It bends towards the middle, but only near the rim by enough to be seen.
            let least = (0.05 / bends).min(1.0).powf(1.0 / c.bend_curve);
            let lines = c.border_width.max(c.outline_width) + 2.0 * c.device_pixel;
            ((1.0 - least) * self.depth().max(lines), true)
        } else {
            // Further inside, what is nearest is the edge above or below, or it is flat.
            let deep = c.bevel.max(c.band).max(10.0).min(c.half[1]);
            (deep.max(self.roundness()), false)
        };
        let end = end.max(c.radius) + 2.0 * STEP;
        let ends = |axis: usize| {
            let length = (c.half[axis] - end) * c.unit;
            let first = (c.center[axis] - length).ceil() as i32;
            (first, (c.center[axis] + length).floor() as i32)
        };
        let ((left, right), (top, bottom)) = (ends(0), ends(1));
        let (top, bottom) = if is_radial {
            (top, bottom)
        } else {
            (i32::MIN, i32::MAX)
        };
        RECT {
            left,
            top,
            right,
            bottom,
        }
    }

    /// How deep the bend towards the middle reaches.
    fn depth(&self) -> f32 {
        let c = &self.constants;
        c.half[0].min(c.half[1]) * c.edge_band / 0.35
    }

    /// The radius of `field`.
    fn roundness(&self) -> f32 {
        let c = &self.constants;
        let most = (c.half[0].min(c.half[1]) - 0.5 * c.device_pixel).max(0.0);
        c.radius.max(c.band).min(most)
    }

    #[inline(always)]
    fn round(&self, x: Four, y: Four, radius: f32) -> Four {
        let c = &self.constants;
        let across = x.abs() - (c.half[0] - radius);
        let down = y.abs() - (c.half[1] - radius);
        let (right, below) = (across.max(0.0), down.max(0.0));
        let inside = across.larger(down).min(0.0);
        (right * right + below * below).sqrt() + inside - radius
    }

    fn shape(&self, x: Four, y: Four) -> Four {
        let c = &self.constants;
        let body = self.round(x, y, c.radius);
        let [middle, radius, bridge] = c.droplet;
        if radius <= 0.0 {
            return body;
        }
        let away = x - middle;
        let drop = (away * away + y * y).sqrt() - radius;
        let bridge = bridge.max(1e-3);
        let h = ((drop - body) * (0.5 / bridge) + 0.5).part();
        drop.to(body, h) - h * h.rest() * bridge
    }

    /// How high the glass is where it is so deep inside.
    fn height(&self, distance: Four) -> Four {
        let t = (distance * (-1.0 / self.constants.bevel)).part();
        let t = t.pow(1.0 / 1.4).rest();
        (t * t).rest().max(0.0).sqrt()
    }

    /// How far four places are from the edge, and the way to it.
    fn edge(&self, x: Four, y: Four) -> (Four, [Four; 2]) {
        let distance = self.shape(x, y);
        let across = self.shape(x + STEP, y) - distance;
        let down = self.shape(x, y + STEP) - distance;
        (distance, direction(across, down))
    }

    /// Works out what the rim mirrors.
    fn look_around(&self, below: &Below) -> Mirror {
        let c = &self.constants;
        let step = (MIRROR_STEP * c.unit * c.css_pixel).max(MIRROR_STEP);
        // The droplet can be beside the body.
        let [middle, radius, _] = c.droplet;
        let left = c.half[0].max(radius - middle);
        let right = c.half[0].max(radius + middle);
        let corner = [left, c.half[1]];
        let corner = [0, 1].map(|axis| c.center[axis] - corner[axis] * c.unit - step);
        let count = [left + right, 2.0 * c.half[1]];
        let count = count.map(|length| (length * c.unit / step).ceil() as usize + 4);
        let surface = shade(c.surface, 0.0);
        let mut seen = vec![(surface, surface); (count[0] * count[1]).next_multiple_of(4)];
        let level = (c.softness * c.unit).max(1.0).log2().min(4.0);
        let around =
            |x: f32, y: f32| below.at(c.center[0] + x * c.unit, c.center[1] + y * c.unit, level);
        let gathered = |[x, y]: [f32; 2], [right, down]: [f32; 2]| {
            around(x, y) * 0.4 + (around(x + right, y + down) + around(x - right, y - down)) * 0.3
        };
        let length = step / c.unit;
        let inside = c.half[0].min(c.half[1]);
        // Along the edges it only changes with what is there, which is much more blurred than this.
        let is_between = |column: usize| {
            let x = |column: usize| (corner[0] + column as f32 * step) as i32;
            column % 2 == 1 && x(column - 1) > self.even.left && x(column + 1) < self.even.right
        };
        for row in 0..count[1] {
            let y = (corner[1] - c.center[1]) / c.unit + row as f32 * length;
            for column in (0..count[0]).step_by(4) {
                let first = (corner[0] - c.center[0]) / c.unit + column as f32 * length;
                let x = Four(unsafe { _mm_setr_ps(0.0, 1.0, 2.0, 3.0) }) * length + first;
                let (distance, way) = self.edge(x, all(y));
                let (x, distance) = (x.each(), distance.each());
                let way = way.map(Four::each);
                for lane in 0..4.min(count[0] - column) {
                    // Its neighbors have to be there as well.
                    let distance = distance[lane];
                    if is_between(column + lane)
                        || distance < -c.mirror[2] - 1.5 * length
                        || distance > 1.5 * length
                    {
                        continue;
                    }
                    let way = [way[0][lane], way[1][lane]];
                    let into = (-distance / c.mirror[2].max(1e-3)).clamp(0.0, 1.0);
                    let look = c.reach * (1.0 - into);
                    let rim = [x[lane] - way[0] * distance, y - way[1] * distance];
                    let across = [-way[1], way[0]].map(|part| part * c.softness * 0.7);
                    let (mut out, mut under) = (all(0.0), all(0.0));
                    for (index, share) in [0.25, 0.35, 0.4].into_iter().enumerate() {
                        let ahead = look * (0.4 + 0.3 * index as f32);
                        let at = |far: f32| [rim[0] + way[0] * far, rim[1] + way[1] * far];
                        out = out + gathered(at(ahead), across) * share;
                        under = under + gathered(at(-ahead.min(inside)), across) * share;
                    }
                    let differs = brightest((under - surface).abs());
                    let under = surface.to(under, all(smooth(0.08, 0.24, differs)));
                    seen[row * count[0] + column + lane] = (out, under);
                }
            }
            let line = &mut seen[row * count[0]..][..count[0]];
            for column in (1..count[0] - 1).filter(|column| is_between(*column)) {
                let (one, other) = (line[column - 1], line[column + 1]);
                line[column] = ((one.0 + other.0) * 0.5, (one.1 + other.1) * 0.5);
            }
        }
        Mirror {
            corner: (corner[0], corner[1]),
            step,
            columns: count[0],
            rows: count[1],
            seen,
        }
    }

    /// Everything about four pixels that does not depend on what lies below them. Their places are in
    /// design units from the middle.
    fn bits(&self, x: Four, y: Four) -> [Bit; 4] {
        let c = &self.constants;
        let zero = all(0.0);
        let distance = self.shape(x, y);
        let ny = y * (1.0 / c.half[1]);
        let nx = x * (1.0 / c.half[0]);

        // The shadow is tight and ambient, and stays near the glass.
        let mut shaded = zero;
        if c.shadow > 0.0 && !distance.below(-4.0).is_all() {
            let fade = ny.smooth(-0.1, 0.9) * 0.92 + 0.08;
            let outside = distance.smooth(-4.0, 14.0);
            let outside = outside.to(all(1.0), all(c.shadow_flush));
            let near = self.shape(x, y - c.shadow_offset);
            let near = near.smooth(-6.0, c.shadow_softness).rest();
            let far = self.shape(x, y - c.shadow_offset * 1.6);
            let far = far.smooth(-10.0, c.shadow_softness * 1.5).rest();
            let strength = ((near + far) * c.shadow * fade * outside)
                .max(0.0)
                .min(0.85);
            let strength = strength.rest().dim().rest();
            shaded = distance.below(-4.0).pick(zero, strength);
        }
        let soft = (c.device_pixel * 0.75).max(1e-4);
        let mask = distance.smooth(-soft, soft).rest();
        let mut bits = [Bit {
            mask: 0.0,
            shadow: 0.0,
            is_flat: false,
            at: [0.0; 2],
            split: [0.0; 2],
            level: 0.0,
            much: zero,
            more: zero,
            light: 0.0,
            down: 0.0,
            back: 0.0,
            mirrored: 0.0,
            open: 1.0,
            late: zero,
        }; 4];
        for (bit, (mask, shadow)) in bits
            .iter_mut()
            .zip(mask.each().into_iter().zip(shaded.each()))
        {
            (bit.mask, bit.shadow) = (mask, shadow);
        }
        if mask.below(1e-6).is_all() {
            return bits;
        }

        let is_clear = c.is_clear > 0.5;
        let tint = if is_clear { c.tint } else { 0.0 };
        let top = ny.smooth(-0.05, 0.75).rest() * (nx * 0.12).rest();
        let top = top * (c.top_reflection * 0.6) + c.top_base;
        let (dimmed, dimmed_blue) = (top.rest().dim(), (top * 0.72).rest().dim());

        // Behind the bevel it is flat, and most of a large piece is.
        let is_radial = c.radial[0] > 0.0;
        let is_even = c.magnify <= 0.0 && !is_radial;
        let flat = if is_even {
            distance.below(-c.bevel)
        } else {
            zero
        };
        let middle = (c.blur[0] + c.blur_shift).max(0.0);
        if flat.is_all() {
            let places = [x, y].map(Four::each);
            let (dimmed, blue) = (dimmed.each(), dimmed_blue.each());
            for (lane, bit) in bits.iter_mut().enumerate() {
                let k = [dimmed[lane], dimmed[lane], blue[lane]];
                bit.is_flat = true;
                bit.at = [0, 1].map(|axis| c.center[axis] + places[axis][lane] * c.unit);
                bit.level = middle;
                (bit.much, bit.more) = if is_clear {
                    let much = k.map(|k| k * (1.0 - tint));
                    (
                        shade(much, much[1]),
                        shade(c.color.map(|part| part * tint), 0.0),
                    )
                } else {
                    let color = [0, 1, 2].map(|part| c.color[part] * k[part]);
                    (zero, shade(color, 0.0))
                };
            }
            return bits;
        }

        // The surface, from the height of the bevel.
        let h = self.height(distance);
        let (across, down) = (self.shape(x + STEP, y), self.shape(x, y + STEP));
        let steep = [across, down].map(|next| (self.height(next) - h) * (42.0 / STEP));
        let normal = all(1.0) / (steep[0] * steep[0] + steep[1] * steep[1] + 1.0).sqrt();
        let depth = h.rest().part();
        let edge = distance
            .negative()
            .smooth(0.0, c.bevel * c.edge_band)
            .rest();
        let way = direction(across - distance, down - distance);

        // Where it shows what lies below.
        let (mut bend, mut place, mut level) = ([zero; 2], [x, y], zero);
        if is_clear && is_radial {
            // Towards the middle, strongest at the rim.
            let ratio = (distance.abs() * (-1.0 / self.depth()) + 1.0).part();
            let ends = distance
                .smooth(-0.5 * c.css_pixel, 1.5 * c.css_pixel)
                .rest();
            let k = ratio.pow(c.bend_curve) * ends;
            let far = (x * x + y * y).sqrt().max(1e-4);
            bend = [x * k * -c.radial[0] / far, y * k * -c.radial[1] / far];
            level = all(c.blur_shift.max(0.0));
        } else if is_clear {
            let (mut along, mut strength) = (way, edge);
            if c.band > 0.0 {
                // Glass with rather square corners bends deeper than they are round.
                let radius = self.roundness();
                let inner = self.round(x, y, radius);
                along = direction(
                    self.round(x + STEP, y, radius) - inner,
                    self.round(x, y + STEP, radius) - inner,
                );
                strength = inner.negative().smooth(0.0, c.band).rest();
            }
            let much = flat.pick(zero, strength.pow(c.bend_curve) * -c.refraction);
            bend = along.map(|along| along * much);
            let smaller = all(1.0) / (h * c.magnify + 1.0);
            place = [x * smaller, y * smaller];
            let blur = all(c.blur[0]).to(all(c.blur[1]), strength.pow(1.3)) + c.blur_shift;
            level = flat.pick(all(middle), blur.max(0.0));
        }

        // Shading just inside of the rim, in a wide band on the left, and in a deep ring.
        let up = way[1].negative().part();
        let right = way[0].part();
        let left = way[0].negative().part();
        let down = way[1].part();
        let mut dark = all(1.0);
        if c.inner > 0.0 {
            let inner = distance.smooth(c.bevel * -0.19, c.bevel * -0.024);
            let sides = up + left * 0.6 + right * 0.3 + down * 0.15;
            let deep = distance.smooth(c.bevel * -0.73, c.bevel * -0.13);
            let hx = (distance + c.bevel * 0.45) * (1.0 / (c.bevel * 0.26));
            let ring = (hx * hx).negative().exp();
            let around = right * 0.9 + up * 0.5 + left * 0.4 + down * 0.3;
            // One power of all three is the same as three.
            let one = (inner * sides * (c.inner * 2.2)).rest().part();
            let two = (deep * left * (c.inner * 2.0)).rest().part();
            let three = (ring * around * (c.inner * 1.5)).rest().part();
            dark = flat.pick(dark, (one * two * three).dim());
        }

        // The light on the rim leans a little towards the mouse.
        let width = (c.device_pixel * 1.1).max(1.0) * c.rim_width;
        let (mut light, mut back, mut mirrored) = (zero, zero, zero);
        if c.rim > 0.0 {
            let fresnel = normal.rest().part();
            let fresnel = fresnel * fresnel * fresnel;
            let fresnel = fresnel * fresnel;
            let line = (distance + width * 1.8).abs();
            let line = line.smooth(0.0, width * 1.6).rest();
            let fall = y * (1.0 / 30.0);
            let fall = (fall * fall).negative().exp();
            let studio = right * right * fall * 0.9 + down * down * 0.2 + left * left * 0.55;
            let towards = way[0] * c.light_direction[0] + way[1] * c.light_direction[1];
            let (facing, away) = (towards.part(), towards.negative().part());
            let aimed = facing * facing * 0.9 + away * away * 0.55;
            let lean = all(c.light_mix * 0.4);
            let front = right.to(facing, lean);
            back = left.to(away, lean);
            light = line * studio.to(aimed, lean) * c.rim + fresnel * front * c.fresnel;
            light = flat.pick(zero, light);
            if self.mirror.is_some() {
                let into = (distance * (-1.0 / c.mirror[2].max(1e-3))).part();
                let inner = distance.negative().smooth(0.0, width * 1.8);
                let inner = into.rest() * inner * c.mirror[1];
                let much = (line * c.mirror[0]).larger(inner).min(1.0);
                mirrored = into.below(1.0).pick(flat.pick(zero, much), zero);
            }
        }

        let caustic = flat.pick(zero, depth.smooth(0.72, 0.98) * down * c.caustic);
        let line = |width: f32, color: [f32; 4]| {
            if width < 1e-4 {
                return zero;
            }
            distance.smooth(-width - soft, -width + soft) * color[3]
        };
        let bordered = line(c.border_width, c.border);
        let outlined = line(c.outline_width, c.outline);

        let own = depth.pow(1.6).each();
        let thin = (edge * c.edge_clear).rest().each();
        let split = c.dispersion * 0.35 * c.unit;
        let [across, along] = place;
        let place = [across + bend[0], along + bend[1]].map(Four::each);
        let bend = bend.map(Four::each);
        let (dimmed, dimmed_blue) = ((dimmed * dark).each(), (dimmed_blue * dark).each());
        let (level, dark, light) = (level.each(), dark.each(), light.each());
        let (down, back, mirrored) = (down.each(), back.each(), mirrored.each());
        let caustic = caustic.each();
        let (bordered, outlined) = (bordered.each(), outlined.each());
        for (lane, bit) in bits.iter_mut().enumerate() {
            let k = [dimmed[lane], dimmed[lane], dimmed_blue[lane]];
            let mix = |from: f32, to: f32, way: f32| from + (to - from) * way;
            (bit.much, bit.more) = if is_clear {
                let much = k.map(|k| k * (1.0 - tint));
                let color = |part: usize| mix(c.color[part], c.color_edge[part], own[lane]);
                let more = [0, 1, 2].map(|part| color(part) * tint * dark[lane]);
                (shade(much, much[1]), shade(more, 0.0))
            } else {
                // Tinted glass has its own color in the middle, and is thinner towards the rim.
                let color = |part: usize| mix(c.surface[part], c.color[part], thin[lane]);
                (
                    zero,
                    shade([0, 1, 2].map(|part| color(part) * k[part]), 0.0),
                )
            };
            bit.at = [0, 1].map(|axis| c.center[axis] + place[axis][lane] * c.unit);
            bit.split = [0, 1].map(|axis| bend[axis][lane] * split);
            bit.level = level[lane];
            (bit.light, bit.down, bit.back) = (light[lane], down[lane], back[lane]);
            bit.mirrored = mirrored[lane];
            let (bordered, outlined) = (bordered[lane], outlined[lane]);
            bit.open = (1.0 - bordered) * (1.0 - outlined);
            let warm = [1.0, 0.92, 0.86];
            let late = |part: usize| {
                warm[part] * caustic[lane] * bit.open
                    + c.border[part] * bordered * (1.0 - outlined)
                    + c.outline[part] * outlined
            };
            bit.late = shade([0, 1, 2].map(late), 0.0);
        }
        bits
    }

    fn is_lit(&self) -> bool {
        self.constants.glow[3] + self.constants.light[3] > 0.0
    }

    /// The light of something pressed at a place in pixels. It is worked out for each pixel, so that
    /// all else can stay the same along a line.
    #[inline]
    fn lit(&self, glass: Shade, place: (f32, f32)) -> Shade {
        let c = &self.constants;
        let away = |[x, y, radius, _]: [f32; 4]| {
            let (x, y) = (
                (place.0 - c.center[0]) / c.unit - x,
                (place.1 - c.center[1]) / c.unit - y,
            );
            (x * x + y * y) / (radius * radius)
        };
        let mut glass = glass;
        if c.glow[3] > 0.0 {
            // It brightens what is there and keeps its color.
            let [near, ..] = all(-away(c.glow)).exp().each();
            let [blue, green, red, _] = glass.each();
            let light = (red * GRAY[0] + green * GRAY[1] + blue * GRAY[2]).max(1e-4);
            let brighter = all(light).pow(1.0 / (1.0 + c.glow[3] * near) - 1.0);
            glass = joined(glass * brighter, glass);
        }
        if c.light[3] > 0.0 {
            let white = c.light[3] * (1.0 - away(c.light).sqrt()).max(0.0);
            glass = glass.to(shade([1.0; 3], 0.0), all(white.min(1.0)));
        }
        glass
    }

    /// What a pixel shows of what lies below, before the glass itself changes it.
    #[inline(always)]
    fn seen(&self, bit: &Bit) -> Shade {
        let c = &self.constants;
        match (self.below, &self.frost) {
            (_, Some(frost)) if c.frost_mix >= 1.0 => frost.at(bit.at[0], bit.at[1]),
            (Some(below), Some(frost)) => {
                let blurred = frost.at(bit.at[0], bit.at[1]);
                below.bent(bit).to(blurred, all(c.frost_mix))
            }
            (Some(below), None) => below.bent(bit),
            (None, _) => shade(c.surface, 1.0),
        }
    }

    /// The color of a pixel at this place in pixels in which this is `seen` through the glass and
    /// `mirrored`, and how much of what was there before it replaces.
    #[inline(always)]
    fn color(
        &self,
        seen: Shade,
        bit: &Bit,
        place: (f32, f32),
        mirrored: Option<(Shade, Shade)>,
    ) -> (Shade, f32) {
        let c = &self.constants;
        let surface = shade(c.surface, 1.0);
        let mut glass = seen;
        if c.saturation != 1.0 {
            let [blue, green, red, _] = glass.each();
            let gray = all(red * GRAY[0] + green * GRAY[1] + blue * GRAY[2]);
            let strong = gray.to(glass, all(c.saturation)).max(0.0);
            glass = joined(strong, glass);
        }
        glass = glass * bit.much + bit.more;
        let colors = shade([1.0; 3], 0.0);
        if bit.light > 0.0 || bit.mirrored > 0.0 {
            let (seen, under) = mirrored.unwrap_or((surface, surface));
            // The far side is lit by what bounces back from the surroundings, and takes their color.
            let bright = brightest(seen);
            let much = smooth(0.08, 0.5, bright) * c.is_clear;
            let bounce = all(1.0).to(seen * (1.0 / bright.max(1e-3)), all(much));
            let color = all(1.0).to(bounce, all(bit.down * 0.6));
            let color = color.to(bounce * 0.6, all(bit.back * 0.85));
            glass = glass + color * colors * bit.light;
            if bit.mirrored > 0.0 {
                let differs = (seen - under) * colors * 1.8;
                let much = brightest(differs.abs());
                let hue = differs * (1.0 / much.max(1e-4));
                let mirrored = bit.mirrored * much.min(1.0);
                let darker = hue.negative().max(0.0) * (mirrored * c.mirror[3]);
                glass = glass * darker.rest();
                let lighter = ((under + hue).part() - glass).max(0.0);
                glass = glass + lighter * colors * mirrored;
            }
        }
        if self.is_lit() {
            glass = self.lit(glass, place);
        }
        glass = (glass * bit.open + bit.late).part();

        // Only what is not the panel itself. Light on dark glass is brighter than its opacity alone
        // would allow.
        let through = last(glass);
        let own = (glass - surface * through).part();
        let opaque = (1.0 - through).max(brightest(own));
        let own = joined(own, all(opaque));
        let outside = shade([0.0; 3], bit.shadow);
        let color = outside.to(own, all(bit.mask));
        let cover = bit.shadow + (1.0 - bit.shadow) * bit.mask;
        (color * c.opacity, cover * c.opacity)
    }

    /// Paints it over `pixels`, which begin at `corner` on the canvas, within `area`. With several
    /// threads it is done sooner, but takes more time of the processor in all.
    pub fn paint(&self, pixels: &mut Pixels, corner: (i32, i32), area: RECT, threads: usize) {
        let c = &self.constants;
        let whole = RECT {
            left: corner.0,
            top: corner.1,
            right: corner.0 + pixels.width as i32,
            bottom: corner.1 + pixels.height as i32,
        };
        let area = overlap(area, whole);
        let even = overlap(self.even, area);
        let is_wide = even.right - even.left >= 8;
        if is_empty(area) {
            return;
        }
        let row_length = pixels.width as usize * 4;
        let paint = |y: i32, line: &mut [u8]| {
            let line = line.as_chunks_mut::<4>().0;
            let local = all((y as f32 + 0.5 - c.center[1]) / c.unit);
            let bits = |x: i32| {
                let first = x as f32 + 0.5 - c.center[0];
                let x = Four(unsafe { _mm_setr_ps(0.0, 1.0, 2.0, 3.0) }) + first;
                self.bits(x * (1.0 / c.unit), local)
            };
            let mut single = |from: i32, to: i32| {
                for x in (from..to).step_by(4) {
                    let bits = bits(x);
                    for (x, bit) in (x..to).zip(&bits) {
                        let place = (x as f32 + 0.5, y as f32 + 0.5);
                        let pixel = &mut line[(x - corner.0) as usize];
                        self.put(
                            pixel,
                            bit,
                            place,
                            || self.seen(bit),
                            |mirror| mirror.at(place),
                        );
                    }
                }
            };
            if !is_wide || !(even.top..even.bottom).contains(&y) {
                return single(area.left, area.right);
            }
            single(area.left, even.left);
            single(even.right, area.right);
            let (from, to) = (bits(even.left)[0], bits(even.right - 1)[0]);
            let line = &mut line[(even.left - corner.0) as usize..(even.right - corner.0) as usize];
            self.paint_middle(line, (even.left, y), (&from, &to));
        };
        let lines = (area.top - corner.1) as usize..(area.bottom - corner.1) as usize;
        let rows = &mut pixels.data[lines.start * row_length..lines.end * row_length];
        share(rows, BAND * row_length, threads, |index, rows| {
            let top = area.top + (index * BAND) as i32;
            for (y, line) in (top..).zip(rows.chunks_exact_mut(row_length)) {
                paint(y, line);
            }
        });
    }

    #[inline(always)]
    fn put(
        &self,
        pixel: &mut [u8; 4],
        bit: &Bit,
        place: (f32, f32),
        seen: impl FnOnce() -> Shade,
        mirrored: impl FnOnce(&Mirror) -> (Shade, Shade),
    ) {
        if bit.mask <= 0.0 && bit.shadow <= 0.0 {
            return;
        }
        let (color, cover) = if bit.mask <= 0.0 {
            let shadow = bit.shadow * self.constants.opacity;
            (shade([0.0; 3], shadow), shadow)
        } else {
            let mirror = self.mirror.as_ref().filter(|_| bit.mirrored > 0.0);
            self.color(seen(), bit, place, mirror.map(mirrored))
        };
        unsafe {
            let before = read(pixel.as_ptr());
            write(pixel.as_mut_ptr(), before * (1.0 - cover) + color);
        }
    }

    /// The part of a line in which only what lies below changes, from the pixels at its ends. It begins
    /// at `start`.
    fn paint_middle(&self, line: &mut [[u8; 4]], start: (i32, i32), (from, to): (&Bit, &Bit)) {
        if from.mask <= 0.0 && from.shadow <= 0.0 {
            return;
        }
        let part = 1.0 / (line.len() - 1) as f32;
        let height = start.1 as f32 + 0.5;
        if self.below.is_none() && self.mirror.is_none() && !self.is_lit() {
            // The same is below all of it.
            let place = (start.0 as f32 + 0.5, height);
            let (mut color, cover) = self.color(self.seen(from), from, place, None);
            let (end, _) = self.color(self.seen(to), to, place, None);
            let step = (end - color) * part;
            for pixel in line {
                unsafe {
                    let before = read(pixel.as_ptr());
                    write(pixel.as_mut_ptr(), before * (1.0 - cover) + color);
                }
                color = color + step;
            }
            return;
        }
        let mut bit = *from;
        // Only the light from above becomes a little weaker to one side.
        let much = (to.much - from.much) * part;
        let more = (to.more - from.more) * part;
        let step = (to.at[0] - from.at[0]) * part;
        let is_plain = bit.is_flat
            && bit.mask >= 1.0
            && bit.shadow <= 0.0
            && bit.level <= 0.0
            && self.constants.saturation == 1.0
            && self.constants.opacity >= 1.0
            && !self.is_lit();
        if is_plain && self.below.is_some() {
            let surface = shade(self.constants.surface, 1.0);
            for pixel in line {
                // It shows what is there already.
                let own = unsafe { read(pixel.as_ptr()) };
                let through = 1.0 - last(own);
                let seen = joined(own + surface * through, all(through));
                let glass = (seen * bit.much + bit.more).part();
                let through = last(glass);
                let own = (glass - surface * through).part();
                let opaque = (1.0 - through).max(brightest(own));
                unsafe { write(pixel.as_mut_ptr(), joined(own, all(opaque))) };
                (bit.much, bit.more) = (bit.much + much, bit.more + more);
            }
            return;
        }
        let mirror = self.mirror.as_ref().filter(|_| bit.mirrored > 0.0);
        let mirrored = mirror.map_or(Vec::new(), |mirror| mirror.line(height));
        // Everything that such a line shows is on a line itself.
        let below = self
            .below
            .filter(|_| self.frost.is_none() && bit.split[0].abs() <= 0.03);
        let seen = below.map(|below| below.line(&bit, step, line.len()));
        for (index, pixel) in line.iter_mut().enumerate() {
            bit.at[0] = from.at[0] + index as f32 * step;
            let x = (start.0 + index as i32) as f32 + 0.5;
            let seen = || {
                seen.as_ref()
                    .map_or_else(|| self.seen(&bit), |seen| seen[index])
            };
            self.put(pixel, &bit, (x, height), seen, |mirror| {
                mirror.on(&mirrored, x)
            });
            (bit.much, bit.more) = (bit.much + much, bit.more + more);
        }
    }
}

impl Mirror {
    /// The last place before one in pixels, and how far it is from there to the next.
    #[inline(always)]
    fn before(&self, at: f32, corner: f32, count: usize) -> (usize, Shade) {
        let at = ((at - corner) / self.step).clamp(0.0, (count - 2) as f32);
        (at as usize, all(at - at as usize as f32))
    }

    #[inline(always)]
    fn at(&self, (x, y): (f32, f32)) -> (Shade, Shade) {
        let (row, way) = self.before(y, self.corner.1, self.rows);
        let start = row * self.columns;
        let one = self.on(&self.seen[start..start + self.columns], x);
        let other = self.on(&self.seen[start + self.columns..], x);
        (one.0.to(other.0, way), one.1.to(other.1, way))
    }

    /// The same for a place on a line.
    #[inline(always)]
    fn on(&self, line: &[(Shade, Shade)], x: f32) -> (Shade, Shade) {
        let (column, way) = self.before(x, self.corner.0, self.columns);
        let (one, other) = (line[column], line[column + 1]);
        (one.0.to(other.0, way), one.1.to(other.1, way))
    }

    fn line(&self, y: f32) -> Vec<(Shade, Shade)> {
        let (row, way) = self.before(y, self.corner.1, self.rows);
        let lines = self.seen[row * self.columns..].iter();
        let next = &self.seen[(row + 1) * self.columns..];
        let both = lines.zip(next).take(self.columns);
        both.map(|(one, other)| (one.0.to(other.0, way), one.1.to(other.1, way)))
            .collect()
    }
}

// ---- the panel leans in ----

/// Each pixel mixed with those around it, itself twice as strong as the next ones on a line.
fn softened(pixels: &Pixels) -> Pixels {
    let row_length = pixels.width as usize * 4;
    let length = row_length * pixels.height as usize;
    // Between two pixels on both sides of others, without becoming brighter each time.
    let mix = |before: &[u8], after: &[u8], own: &[u8], to: &mut [u8]| {
        let sides = before
            .as_chunks::<16>()
            .0
            .iter()
            .zip(after.as_chunks::<16>().0);
        let own = own.as_chunks::<16>().0;
        for (((before, after), own), to) in sides.zip(own).zip(to.as_chunks_mut::<16>().0) {
            unsafe {
                let load = |from: &[u8; 16]| _mm_loadu_si128(from.as_ptr().cast());
                let (before, after) = (load(before), load(after));
                let odd = _mm_and_si128(_mm_xor_si128(before, after), _mm_set1_epi8(1));
                let sides = _mm_sub_epi8(_mm_avg_epu8(before, after), odd);
                _mm_storeu_si128(to.as_mut_ptr().cast(), _mm_avg_epu8(sides, load(own)));
            }
        }
    };
    // Those at the ends of a line lose little by staying as they are, and so do the last ones, which do
    // not fill 16 bytes. The rim of the panel does not move.
    let mut across = pixels.data.clone();
    let from = &pixels.data[..length];
    mix(from, &from[8..], &from[4..], &mut across[4..length]);
    let mut data = across.clone();
    let from = &across[..length];
    let to = &mut data[row_length..length];
    mix(from, &from[2 * row_length..], &from[row_length..], to);
    Pixels {
        width: pixels.width,
        height: pixels.height,
        data,
    }
}

/// Whether nobody can see that a place has moved.
fn is_still(sway: Four) -> bool {
    let [right, down, blur, _] = sway.each();
    right.abs() + down.abs() + blur <= 0.2
}

/// Where it is this much out of focus, only every second pixel each way is worked out.
const HAZY: f32 = 2.5;

/// How many places around one are mixed where it is far out of focus.
const PLACES: usize = 16;

/// How far everything moves is worked out at every so many pixels. It changes slowly from one to the
/// next.
const NODE: usize = 4;

/// Length of the squares of which some have only one color.
const SQUARE: usize = 16;

/// How many lines a thread paints before it looks for more.
const LINES: usize = 2 * SQUARE;

/// All of the panel with everything on it, as it is while it does not lean in.
pub struct Upright {
    pixels: Pixels,
    below: Below,
    surface: [f32; 3],
    /// The same out of focus, first by the root of 2 and then by that of 6, the most below [`HAZY`].
    soft: [Pixels; 2],
    /// The color of each square, if it has only one.
    squares: Vec<Option<[u8; 4]>>,
}

impl Upright {
    /// Of a panel with this color.
    pub fn new(pixels: Pixels, surface: Color) -> Self {
        let surface = [surface.r, surface.g, surface.b];
        let below = Below::new(&pixels, (0, 0), surface);
        let row_length = pixels.width as usize * 4;
        let mut squares = Vec::new();
        for lines in pixels.data.chunks(SQUARE * row_length) {
            for start in (0..row_length).step_by(4 * SQUARE) {
                let end = (start + 4 * SQUARE).min(row_length);
                let parts = lines.chunks_exact(row_length).map(|line| &line[start..end]);
                let color = parts
                    .clone()
                    .next()
                    .and_then(|part| part.first_chunk::<4>());
                let is_plain = |color: &&[u8; 4]| {
                    let mut pixels = parts.clone().flat_map(|part| part.as_chunks::<4>().0);
                    pixels.all(|pixel| pixel == *color)
                };
                squares.push(color.filter(is_plain).copied());
            }
        }
        let first = softened(&below.levels[0]);
        let second = softened(&softened(&first));
        Self {
            pixels,
            below,
            surface,
            soft: [first, second],
            squares,
        }
    }

    /// What is seen at a place that is no more than [`HAZY`] out of focus.
    #[inline(always)]
    fn soft(&self, (x, y): (f32, f32), blur: f32) -> Shade {
        let sharp = &self.below.levels[0];
        let much = blur * blur;
        let [first, second] = &self.soft;
        let (one, other, way) = if much < 0.02 {
            return between(sharp, x, y, 1.0);
        } else if much < 2.0 {
            (sharp, first, much / 2.0)
        } else {
            (first, second, (much - 2.0) / 4.0)
        };
        between(one, x, y, 1.0).to(between(other, x, y, 1.0), all(way.min(1.0)))
    }

    /// The squares that stay as they are, because everything that is at most this far away has the
    /// same color.
    fn unmoved(&self, far: f32) -> Vec<bool> {
        // The smaller pictures reach a little further.
        let far = ((far + 8.0) / SQUARE as f32).ceil() as usize;
        let columns = (self.pixels.width as usize).div_ceil(SQUARE);
        let rows = self.squares.len() / columns;
        let is_unmoved = |index: usize| {
            let (row, column) = (index / columns, index % columns);
            self.squares[index].is_some()
                && (row.saturating_sub(far)..=(row + far).min(rows - 1)).all(|row| {
                    let (first, last) =
                        (column.saturating_sub(far), (column + far).min(columns - 1));
                    let squares = &self.squares[row * columns..][first..=last];
                    squares.iter().all(|square| *square == self.squares[index])
                })
        };
        (0..self.squares.len()).map(is_unmoved).collect()
    }

    /// What it looks like when it leans in, as `lean` in `glass.hlsl` says.
    pub fn lean(&self, lean: &Lean, scale: f32) -> Pixels {
        let mut content = self.pixels.clone();
        self.paint(&mut content, lean, scale);
        content
    }

    fn paint(&self, content: &mut Pixels, lean: &Lean, scale: f32) {
        let Lean {
            point,
            span,
            pull,
            haze,
            crest: (front, width, strength),
            corner,
            ..
        } = *lean;
        let size = (content.width as f32, content.height as f32);
        let point = (point.0 * scale, point.1 * scale);
        let reach = span * 1.15 * scale;
        let force = (span / 600.0).clamp(0.25, 1.0);
        let far = span * scale;
        let sway = |distance: usize| {
            let distance = distance as f32;
            let within = 1.0 - smooth(0.6 * reach, reach, distance);
            let near = (-distance / (0.45 * far)).exp();
            let from = 48.0 * scale;
            let blur =
                haze * scale * force * near * near * smooth(from, from + 0.22 * far, distance);
            let u = (distance - front * scale) / (width * scale).max(1.0);
            let crest = (-u * u).exp();
            let trough = (-((u + 2.6) / 1.4).powi(2)).exp();
            let wave = (trough * 8.0 - crest * 22.0) * scale * strength * force;
            let foam = (-(u + 0.4) * (u + 0.4) / 3.24).exp() * 14.0 * scale * strength * force;
            let pull = distance * pull * 0.16 * near + wave;
            let split = crest * strength * 2.0 * scale * force;
            Four(unsafe { _mm_setr_ps(pull, pull, blur + foam, split) }) * within
        };
        let sways: Vec<Four> = (0..=reach.ceil() as usize + 1).map(sway).collect();
        let area = RECT {
            left: (point.0 - reach).floor().max(0.0) as i32,
            top: (point.1 - reach).floor().max(0.0) as i32,
            right: (point.0 + reach).ceil().min(size.0) as i32,
            bottom: (point.1 + reach).ceil().min(size.1) as i32,
        };
        if is_empty(area) {
            return;
        }
        let below = &self.below;
        let surface = shade(self.surface, 1.0);
        let sum = |sway: &Four| {
            let [pull, _, blur, split] = sway.each();
            pull.abs() + blur + split
        };
        let unmoved = self.unmoved(sways.iter().map(sum).fold(0.0, f32::max));
        let squares = (content.width as usize).div_ceil(SQUARE);
        let middle = (size.0 / 2.0, size.1 / 2.0);
        let corner = corner * scale;
        // How far a place moves to the right and down, how much it is out of focus and split up.
        let moves = |x: f32, y: f32| {
            let (right, down) = (x - point.0, y - point.1);
            // `hypot` takes much longer, for numbers that do not come up here.
            let distance = (right * right + down * down).sqrt();
            if distance >= reach {
                return all(0.0);
            }
            let first = distance as usize;
            let sway = sways[first].to(sways[first + 1], all(distance.fract()));
            // The rim of the panel stays where it is. Otherwise there would be nothing behind it to show.
            let across = (x - middle.0).abs() - middle.0 + corner;
            let along = (y - middle.1).abs() - middle.1 + corner;
            let inside = if across > 0.0 && along > 0.0 {
                corner - (across * across + along * along).sqrt()
            } else {
                corner - across.max(along)
            };
            let part = 1.0 / distance.max(0.001);
            let way = Four(unsafe { _mm_setr_ps(right * part, down * part, 1.0, 1.0) });
            sway * way * smooth(0.0, 56.0 * scale, inside)
        };
        let columns = content.width as usize / NODE + 2;
        let rows = content.height as usize / NODE + 2;
        let place = |index: usize| (index * NODE) as f32 + 0.5;
        let nodes =
            (0..rows * columns).map(|index| moves(place(index % columns), place(index / columns)));
        let nodes: Vec<Four> = nodes.collect();
        let around: Vec<(f32, f32)> = (1..=PLACES)
            .map(|index| {
                let (down, across) = (index as f32 * 2.39996).sin_cos();
                let far = (index as f32 / PLACES as f32).sqrt();
                (across * far, down * far)
            })
            .collect();
        let level = |blur: f32| {
            if blur > 5.0 { (blur / 5.0).log2() } else { 0.0 }
        };
        let blurred = |(x, y): (f32, f32), blur: f32| {
            // So many places hide which of the smaller pictures they are from.
            let level = level(blur).round();
            let mut sum = below.at(x, y, level);
            for (across, down) in &around {
                sum = sum + below.at(x + across * blur, y + down * blur, level);
            }
            sum * (1.0 / (around.len() + 1) as f32)
        };
        let (width, row_length) = (content.width as usize, content.width as usize * 4);
        let paint = |top: usize, rows: &mut [u8]| {
            // What the hazy parts show at every second pixel, on the lines around the one that is
            // painted.
            let mut hazy = [(); 2].map(|_| (usize::MAX, vec![None; width / 2 + 2]));
            for (y, pixels) in (top..).zip(rows.chunks_exact_mut(row_length)) {
                let row = y / 2;
                for (index, line) in hazy.iter_mut().enumerate() {
                    let wanted = row + ((row ^ index) & 1);
                    if line.0 != wanted {
                        line.0 = wanted;
                        line.1.fill(None);
                    }
                }
                let on_line = |row: usize, down: usize, column: usize| {
                    let above = nodes[row * columns + column];
                    above.to(
                        nodes[(row + 1) * columns + column],
                        all(down as f32 / NODE as f32),
                    )
                };
                let pixels = pixels.as_chunks_mut::<4>().0;
                let unmoved = &unmoved[y / SQUARE * squares..][..squares];
                let mut next = on_line(y / NODE, y % NODE, 0);
                for (column, pixels) in pixels.chunks_mut(NODE).enumerate() {
                    let start = next;
                    next = on_line(y / NODE, y % NODE, column + 1);
                    let start_x = column * NODE;
                    if unmoved[start_x / SQUARE] || (is_still(start) && is_still(next)) {
                        continue;
                    }
                    let step = (next - start) * (1.0 / NODE as f32);
                    let mut sway = start;
                    for (x, pixel) in (start_x..).zip(pixels) {
                        let [right, down, blur, split] = sway.each();
                        sway = sway + step;
                        let shown = right.abs() + down.abs() + blur;
                        let shown = if shown < 3.0 {
                            smooth(0.2, 1.2, (right * right + down * down).sqrt() + blur)
                        } else {
                            1.0
                        };
                        let (at_x, at_y) = (x as f32 + 0.5, y as f32 + 0.5);
                        let from = (at_x + right, at_y + down);
                        let mut seen = if blur > HAZY {
                            let mut at = |line: usize, column: usize| {
                                let (row, line) = &mut hazy[line];
                                *line[column].get_or_insert_with(|| {
                                    let (x, y) = (2 * column, 2 * *row);
                                    let start = on_line(y / NODE, y % NODE, x / NODE);
                                    let end = on_line(y / NODE, y % NODE, x / NODE + 1);
                                    let way = all((x % NODE) as f32 / NODE as f32);
                                    let [right, down, blur, _] = start.to(end, way).each();
                                    blurred((x as f32 + 0.5 + right, y as f32 + 0.5 + down), blur)
                                })
                            };
                            let mut line = |line: usize| {
                                let color = at(line, x / 2);
                                if x % 2 == 0 {
                                    return color;
                                }
                                (color + at(line, x / 2 + 1)) * 0.5
                            };
                            let color = line(row % 2);
                            if y % 2 == 0 {
                                color
                            } else {
                                (color + line(1 - row % 2)) * 0.5
                            }
                        } else {
                            self.soft(from, blur)
                        };
                        if split > 0.05 {
                            let (right, down) = (at_x - point.0, at_y - point.1);
                            let far = (right * right + down * down).sqrt().max(0.001);
                            let away = [right * split / far, down * split / far];
                            let other = below.split(seen, from, away, level(blur));
                            seen = seen.to(other, all(0.5));
                        }
                        let through = last(seen);
                        let own = (seen - surface * through).part();
                        let opaque = (1.0 - through).max(brightest(own));
                        let own = joined(own, all(opaque));
                        unsafe {
                            let before = read(pixel.as_ptr());
                            write(pixel.as_mut_ptr(), before.to(own, all(shown)));
                        }
                    }
                }
            }
        };
        let lines = area.top as usize / LINES * LINES..area.bottom as usize;
        let rows = &mut content.data[lines.start * row_length..lines.end * row_length];
        share(rows, LINES * row_length, THREADS, |index, rows| {
            paint(lines.start + index * LINES, rows)
        });
    }
}

/// Paints bands of lines, `length` bytes each, with several threads. What is large moves for a moment
/// only, but has to do so evenly, and one thread would need longer for it than there is for a frame.
fn share(rows: &mut [u8], length: usize, threads: usize, paint: impl Fn(usize, &mut [u8]) + Sync) {
    if threads == 1 {
        let bands = rows.chunks_mut(length).enumerate();
        return bands.for_each(|(index, rows)| paint(index, rows));
    }
    let most = std::thread::available_parallelism().map_or(1, |count| count.get());
    let bands = Mutex::new(rows.chunks_mut(length).enumerate());
    let work = || {
        let next = || bands.lock().ok()?.next();
        while let Some((index, rows)) = next() {
            paint(index, rows);
        }
    };
    std::thread::scope(|scope| {
        for _ in 1..threads.min(most) {
            scope.spawn(work);
        }
        work();
    });
}

/// Of length 1.
#[inline(always)]
fn direction(across: Four, down: Four) -> [Four; 2] {
    let (across, down) = (across + 1e-6, down + 1e-6);
    let part = all(1.0) / (across * across + down * down).sqrt();
    [across * part, down * part]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn powers_are_close_enough_for_colors() {
        for index in 0..400 {
            let x = index as f32 / 400.0;
            for power in [1.0 / 2.2, 1.0 / 1.4, 1.3, 1.6, 6.0] {
                let [found, ..] = all(x).pow(power).each();
                assert!((found - x.powf(power)).abs() < 1e-5, "{x} {power}: {found}");
            }
            let [found, ..] = all(-8.0 * x).exp().each();
            assert!((found - (-8.0 * x).exp()).abs() < 1e-5);
        }
    }

    #[test]
    fn squares_that_are_left_out_would_look_the_same() {
        let (width, height) = (380, 560);
        let color = |index: u32| {
            let (x, y) = (index % width, index / width);
            match (x / 90 + y / 70) % 3 {
                0 => [0; 4],
                1 => [30, 60, 20, 80],
                _ => [(x * 7 % 200) as u8, (y * 5 % 200) as u8, 40, 200],
            }
        };
        let pixels = Pixels {
            width,
            height,
            data: (0..width * height).flat_map(color).collect(),
        };
        let upright = Upright::new(pixels, Color::hex(0x202020));
        let skipped = upright.unmoved(20.0).iter().filter(|it| **it).count();
        assert!(skipped > 10, "{skipped}");
        let mut every = Upright::new(upright.pixels.clone(), Color::hex(0x202020));
        every.squares.fill(None);
        for (pull, front, strength) in [(1.0, 0.0, 0.0), (0.3, 90.0, 0.9), (0.0, 170.0, 0.7)] {
            let lean = Lean {
                point: (190.0, 528.0),
                span: 420.0,
                pull,
                haze: 24.0 * pull,
                crest: (front, 28.0, strength),
                corner: 26.0,
                surface: Color::hex(0x202020),
            };
            let (one, other) = (upright.lean(&lean, 1.0), every.lean(&lean, 1.0));
            let differs = one.data.iter().zip(&other.data);
            let most = differs.map(|(a, b)| a.abs_diff(*b)).max().unwrap();
            assert!(most <= 1, "{pull} {front}: {most}");
        }
    }

    #[test]
    fn smaller_pictures_are_averages() {
        let content = Pixels {
            width: 5,
            height: 3,
            data: (0..15u8).flat_map(|at| [at * 10, 0, 100, 255]).collect(),
        };
        let below = Below::new(&content, (0, 0), [1.0; 3]);
        assert_eq!(below.levels[0].data[..4], [0, 0, 100, 0]);
        // 0, 10, 50 and 60, and at the edge 40 and 90 twice.
        assert_eq!(below.levels[1].data[..4], [30, 0, 100, 0]);
        assert_eq!(below.levels[1].data[8..12], [65, 0, 100, 0]);
        assert_eq!((below.levels[1].width, below.levels[1].height), (3, 2));
        // Where nothing was drawn, the color of the panel is seen.
        let content = Pixels {
            width: 3,
            height: 1,
            data: [[0; 4], [0, 0, 0, 128], [0; 4]].concat(),
        };
        let below = Below::new(&content, (0, 0), [1.0, 0.0, 0.5]);
        assert_eq!(below.levels[0].data[..4], [128, 0, 255, 255]);
        assert_eq!(below.levels[0].data[4..8], [64, 0, 127, 127]);
        assert_eq!(below.levels[0].data[8..12], [128, 0, 255, 255]);
    }
}
