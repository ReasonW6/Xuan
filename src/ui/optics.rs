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
const THREADS: usize = 4;
/// The distance over which a slope is measured, in design units.
const STEP: f32 = 1.25;
/// Further than any canvas reaches, in pixels.
const FAR: i32 = 1 << 20;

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

/// The same for each of the colors, or for each color and the last part. Functions and loops that do
/// this are not always taken apart when the program is compiled to be small.
macro_rules! three {
    ($part:ident => $one:expr) => {
        [
            {
                let $part = 0;
                $one
            },
            {
                let $part = 1;
                $one
            },
            {
                let $part = 2;
                $one
            },
        ]
    };
}
macro_rules! four {
    ($part:ident => $one:expr) => {
        [
            {
                let $part = 0;
                $one
            },
            {
                let $part = 1;
                $one
            },
            {
                let $part = 2;
                $one
            },
            {
                let $part = 3;
                $one
            },
        ]
    };
}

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

    #[inline(always)]
    fn is_none_above(self, limit: f32) -> bool {
        unsafe { _mm_movemask_ps(_mm_cmpgt_ps(self.0, _mm_set1_ps(limit))) == 0 }
    }

    #[inline(always)]
    fn is_all_above(self, limit: f32) -> bool {
        unsafe { _mm_movemask_ps(_mm_cmpgt_ps(self.0, _mm_set1_ps(limit))) == 0b1111 }
    }

    /// Of a comparison.
    #[inline(always)]
    fn is_none(self) -> bool {
        unsafe { _mm_movemask_ps(self.0) == 0 }
    }

    #[inline(always)]
    fn up_to(self, limit: f32) -> Self {
        Self(unsafe { _mm_cmple_ps(self.0, _mm_set1_ps(limit)) })
    }

    #[inline(always)]
    fn first(self) -> f32 {
        unsafe { _mm_cvtss_f32(self.0) }
    }

    /// Each of the numbers four times.
    #[inline(always)]
    fn spread(self) -> [Self; 4] {
        unsafe {
            [
                Self(_mm_shuffle_ps::<0b00_00_00_00>(self.0, self.0)),
                Self(_mm_shuffle_ps::<0b01_01_01_01>(self.0, self.0)),
                Self(_mm_shuffle_ps::<0b10_10_10_10>(self.0, self.0)),
                Self(_mm_shuffle_ps::<0b11_11_11_11>(self.0, self.0)),
            ]
        }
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
unsafe fn read(from: *const u8) -> Shade {
    unsafe {
        let pixel = _mm_cvtsi32_si128(from.cast::<i32>().read_unaligned());
        let zero = _mm_setzero_si128();
        let wide = _mm_unpacklo_epi16(_mm_unpacklo_epi8(pixel, zero), zero);
        Four(_mm_cvtepi32_ps(wide)) * (1.0 / 255.0)
    }
}

fn smooth(from: f32, to: f32, at: f32) -> f32 {
    let t = ((at - from) / (to - from)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

// ---- what lies below ----

/// What was drawn so far above the color of the panel, and smaller and smaller pictures of it. The last
/// part of its pixels is how much of the panel itself can be seen.
#[derive(Default)]
pub struct Below {
    /// Where the pictures begin on the canvas.
    corner: (i32, i32),
    levels: Vec<Pixels>,
}

impl Below {
    /// Becomes what was drawn at `corner`, which has to be a whole pixel of the smallest picture.
    pub fn set(&mut self, content: &Pixels, corner: (i32, i32), surface: [f32; 3]) {
        let [r, g, b] = surface.map(|part| (part * 255.0).round() as i16);
        self.corner = corner;
        self.levels.resize_with(LEVELS, Pixels::default);
        let first = &mut self.levels[0];
        (first.width, first.height) = (content.width, content.height);
        let data = &mut first.data;
        data.clear();
        data.reserve(content.data.len() + SPARE);
        unsafe {
            let zero = _mm_setzero_si128();
            let color = _mm_setr_epi16(b, g, r, 255, b, g, r, 255);
            let colors = _mm_set1_epi32(0x00ff_ffff);
            let half = _mm_set1_epi16(128);
            let to: *mut u8 = data.as_mut_ptr();
            let pixels = content.data.as_chunks::<16>().0;
            for (index, pixels) in pixels.iter().enumerate() {
                let own = _mm_loadu_si128(pixels.as_ptr().cast());
                // How much is left of the panel, in each part of the pixel.
                let left = _mm_andnot_si128(own, _mm_set1_epi32(0xff00_0000_u32 as i32));
                let left = _mm_or_si128(left, _mm_srli_epi32::<8>(left));
                let left = _mm_or_si128(left, _mm_srli_epi32::<16>(left));
                let shown = |left: __m128i| {
                    // Divided by 255.
                    let shown = _mm_add_epi16(_mm_mullo_epi16(left, color), half);
                    let shown = _mm_add_epi16(shown, _mm_srli_epi16::<8>(shown));
                    _mm_srli_epi16::<8>(shown)
                };
                let shown = _mm_packus_epi16(
                    shown(_mm_unpacklo_epi8(left, zero)),
                    shown(_mm_unpackhi_epi8(left, zero)),
                );
                let sum = _mm_adds_epu8(_mm_and_si128(own, colors), shown);
                _mm_storeu_si128(to.add(16 * index).cast(), sum);
            }
            data.set_len(pixels.len() * 16);
        }
        for pixel in content.data[data.len()..].as_chunks::<4>().0 {
            let left = 255 - u16::from(pixel[3]);
            let over = |own: u8, below: i16| {
                (u16::from(own) + (left * below as u16 + 127) / 255).min(255) as u8
            };
            let [blue, green, red, _] = *pixel;
            data.extend([over(blue, b), over(green, g), over(red, r), left as u8]);
        }
        data.extend([0; SPARE]);
        for level in 1..LEVELS {
            let (before, after) = self.levels.split_at_mut(level);
            halve(&before[level - 1], &mut after[0]);
        }
    }

    /// The color around a place in pixels of the canvas, from one level or between two.
    #[inline(always)]
    fn at(&self, x: f32, y: f32, level: f32) -> Shade {
        self.on(x - self.corner.0 as f32, y - self.corner.1 as f32, level)
    }

    /// The same from the corner on.
    #[inline(always)]
    fn on(&self, x: f32, y: f32, level: f32) -> Shade {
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

/// One of the pictures along a line, already mixed from the lines of pixels above and below it.
struct Row<'a> {
    /// 256 times as much as they are.
    mixed: &'a [[u16; 4]],
    /// Which pixel the first of them is, and how many there are in all.
    left: f32,
    width: f32,
    /// Where the line begins, and how far it is from one pixel that is painted to the next.
    start: f32,
    step: f32,
}

/// What lies below along a line, from one level or between two.
struct Line<'a> {
    row: Row<'a>,
    next: Option<(Row<'a>, f32)>,
}

/// Memory that is used for one line after the other.
#[derive(Default)]
struct Spare {
    lines: [Vec<[u16; 8]>; 2],
    mirrored: Vec<(Shade, Shade)>,
}

impl Line<'_> {
    /// Four pixels from this one on.
    #[inline(always)]
    fn four(&self, index: usize) -> Colors {
        let colors = self.row.four(index);
        let Some((next, way)) = &self.next else {
            return colors;
        };
        let others = next.four(index);
        four!(part => colors[part].to(others[part], all(*way)))
    }
}

impl Row<'_> {
    #[inline(always)]
    fn four(&self, index: usize) -> Colors {
        let far = (lanes() + index as f32) * self.step;
        let at = (far + self.start).max(0.0).min(self.width - 1.0);
        unsafe {
            let whole = _mm_cvttps_epi32(at.0);
            let way = at - Four(_mm_cvtepi32_ps(whole));
            let first = _mm_sub_epi32(whole, _mm_cvttps_epi32(all(self.left).0));
            let first: [i32; 4] = std::mem::transmute(first);
            // Two pixels beside each other.
            let mixed = four!(lane => {
                let at = first[lane] as usize;
                _mm_loadu_si128(self.mixed[at..at + 2].as_ptr().cast())
            });
            across(mixed, way)
        }
    }
}

impl Below {
    /// [`at`](Self::at) for four places.
    #[inline(always)]
    fn four(&self, x: Four, y: Four, level: Four) -> Colors {
        let (x, y) = (x - self.corner.0 as f32, y - self.corner.1 as f32);
        let level = level.max(0.0).min((LEVELS - 1) as f32);
        let whole = level.first() as usize;
        let way = level - whole as f32;
        // Nearly always, all are from the same pictures.
        if way.below(0.0).is_none() && way.below(1.0).is_all() {
            let scale = 1.0 / (1 << whole) as f32;
            let colors = between_four(&self.levels[whole], x, y, scale);
            let is_one = way.below(0.004);
            if is_one.is_all() {
                return colors;
            }
            let others = between_four(&self.levels[whole + 1], x, y, 0.5 * scale);
            let way = is_one.pick(all(0.0), way);
            return four!(part => colors[part].to(others[part], way));
        }
        let (x, y, level) = (x.each(), y.each(), level.each());
        turned(four!(lane => self.on(x[lane], y[lane], level[lane])))
    }

    /// What four pixels show from these places, with red and blue from a little further away on each
    /// side.
    #[inline(always)]
    fn bent(&self, (x, y): (Four, Four), [right, down]: [Four; 2], level: Four) -> Colors {
        let seen = self.four(x, y, level);
        // Nobody can see less.
        let stays = right.abs().larger(down.abs()).up_to(0.03);
        if stays.is_all() {
            return seen;
        }
        let red = self.four(x + right, y + down, level);
        let blue = self.four(x - right, y - down, level);
        [
            stays.pick(seen[0], blue[0]),
            seen[1],
            stays.pick(seen[2], red[2]),
            seen[3],
        ]
    }

    /// The same for so many pixels beside each other. Each shows what is `step` further to the right
    /// than the last one, and red and blue are from `split` further above and below.
    fn line<'b>(
        &self,
        at: [f32; 2],
        split: f32,
        level: f32,
        step: f32,
        count: usize,
        [one, other]: &'b mut [Vec<[u16; 8]>; 2],
    ) -> Line<'b> {
        let level = level.clamp(0.0, (LEVELS - 1) as f32);
        let (first, way) = (level as usize, level.fract());
        Line {
            row: self.row(first, at, split, step, count, one),
            next: (way >= 0.004).then(|| (self.row(first + 1, at, split, step, count, other), way)),
        }
    }

    fn row<'b>(
        &self,
        level: usize,
        at: [f32; 2],
        split: f32,
        step: f32,
        count: usize,
        mixed: &'b mut Vec<[u16; 8]>,
    ) -> Row<'b> {
        let pixels = &self.levels[level];
        let (width, height) = (pixels.width as usize, pixels.height as usize);
        let scale = 1.0 / (1 << level) as f32;
        let start = (at[0] - self.corner.0 as f32) * scale - 0.5;
        let step = step * scale;
        // Four pixels are read at once, also at the end.
        let ends = [0, count.next_multiple_of(4) - 1]
            .map(|index| (start + index as f32 * step).clamp(0.0, (width - 1) as f32) as usize);
        // Numbers of that size have no place for all digits.
        let left = ends[0].min(ends[1]).saturating_sub(1);
        let right = ends[0].max(ends[1]) + 2;
        // Two lines and how much there is of each, for a color that is from so far below.
        let lines = |down: f32| {
            let at = (at[1] + down - self.corner.1 as f32) * scale - 0.5;
            let at = ((at * 256.0 + 0.5) as i32).clamp(0, (height as i32 - 1) * 256);
            let (row, way) = ((at >> 8) as usize, (at & 255) as i16);
            let first = &pixels.data[(row * width + left) * 4..];
            let second = &pixels.data[((row + 1).min(height - 1) * width + left) * 4..];
            (first, second, way)
        };
        // The order of the bytes is blue, green, red and how much is seen.
        let mut parts = [(lines(0.0), [0, -1, 0, -1]); 3];
        let parts = if split.abs() <= 0.03 {
            parts[0].1 = [-1i16; 4];
            &parts[..1]
        } else {
            parts[1] = (lines(split), [0, 0, -1, 0]);
            parts[2] = (lines(-split), [-1, 0, 0, 0]);
            &parts[..]
        };
        // Two pixels at once.
        mixed.clear();
        mixed.resize((right + 1 - left).div_ceil(2) + 1, [0; 8]);
        for (index, to) in mixed.iter_mut().enumerate() {
            // The last ones are only there so that none is missing.
            let at = (8 * index).min((width - 1 - left) * 4);
            unsafe {
                let zero = _mm_setzero_si128();
                let mut sum = zero;
                for ((one, other, way), [blue, green, red, seen]) in parts {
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
        Row {
            mixed: mixed.as_flattened().as_chunks::<4>().0,
            left: left as f32,
            width: width as f32,
            start,
            step,
        }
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
fn halve(pixels: &Pixels, half: &mut Pixels) {
    let (width, height) = (pixels.width as usize, pixels.height as usize);
    let (across, down) = (width.div_ceil(2), height.div_ceil(2));
    (half.width, half.height) = (across as u32, down as u32);
    let data = &mut half.data;
    data.resize(across * down * 4 + SPARE, 0);
    for (row, line) in data.chunks_exact_mut(across * 4).take(down).enumerate() {
        let start = |row: usize| row.min(height - 1) * width * 4;
        let (first, second) = (start(2 * row), start(2 * row + 1));
        // Two pixels at once, as long as there are four on both lines.
        let pairs = width / 4;
        for (pair, to) in line.as_chunks_mut::<8>().0[..pairs].iter_mut().enumerate() {
            unsafe {
                let zero = _mm_setzero_si128();
                let from = |line: usize| {
                    _mm_loadu_si128(pixels.data[line + 16 * pair..][..16].as_ptr().cast())
                };
                let (above, below) = (from(first), from(second));
                let both = |one: __m128i, other: __m128i| _mm_add_epi16(one, other);
                let left = both(
                    _mm_unpacklo_epi8(above, zero),
                    _mm_unpacklo_epi8(below, zero),
                );
                let right = both(
                    _mm_unpackhi_epi8(above, zero),
                    _mm_unpackhi_epi8(below, zero),
                );
                let sum = both(
                    _mm_unpacklo_epi64(left, right),
                    _mm_unpackhi_epi64(left, right),
                );
                let average = _mm_srli_epi16::<2>(_mm_add_epi16(sum, _mm_set1_epi16(2)));
                _mm_storel_epi64(to.as_mut_ptr().cast(), _mm_packus_epi16(average, average));
            }
        }
        let rest = line.as_chunks_mut::<4>().0.iter_mut().enumerate();
        for (column, pixel) in rest.skip(2 * pairs) {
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
}

/// [`between`] for four places at once.
#[inline(always)]
fn between_four(pixels: &Pixels, x: Four, y: Four, scale: f32) -> Colors {
    let (width, height) = (pixels.width as i32, pixels.height as i32);
    unsafe {
        let place = |at: Four, count: i32| {
            let at = (at * (scale * 256.0) - 127.5).max(0.0);
            let at = _mm_cvttps_epi32(at.min(((count - 1) * 256) as f32).0);
            (
                _mm_srli_epi32::<8>(at),
                _mm_and_si128(at, _mm_set1_epi32(255)),
            )
        };
        let ((column, right), (row, below)) = (place(x, width), place(y, height));
        // Pictures are smaller than 32768 pixels, so this multiplies them.
        let first = _mm_madd_epi16(row, _mm_set1_epi32(width));
        let first: [i32; 4] = std::mem::transmute(_mm_add_epi32(first, column));
        let has_next = _mm_cmplt_epi32(row, _mm_set1_epi32(height - 1));
        let next: [i32; 4] = std::mem::transmute(_mm_and_si128(has_next, _mm_set1_epi32(width)));
        // How much there is of the line below, eight times for each place.
        let below = _mm_packs_epi32(below, below);
        let below = _mm_unpacklo_epi16(below, below);
        let below = [
            _mm_shuffle_epi32::<0b00_00_00_00>(below),
            _mm_shuffle_epi32::<0b01_01_01_01>(below),
            _mm_shuffle_epi32::<0b10_10_10_10>(below),
            _mm_shuffle_epi32::<0b11_11_11_11>(below),
        ];
        let (zero, whole) = (_mm_setzero_si128(), _mm_set1_epi16(256));
        let data = pixels.data.as_ptr().cast::<[u8; 4]>();
        debug_assert!(pixels.data.len() >= (width * height) as usize * 4 + SPARE);
        let mixed = four!(lane => {
            let at = data.add(first[lane] as usize);
            // Two pixels beside each other.
            let above = _mm_unpacklo_epi8(_mm_loadl_epi64(at.cast()), zero);
            let under = _mm_loadl_epi64(at.add(next[lane] as usize).cast());
            let under = _mm_mullo_epi16(_mm_unpacklo_epi8(under, zero), below[lane]);
            _mm_add_epi16(_mm_mullo_epi16(above, _mm_sub_epi16(whole, below[lane])), under)
        });
        across(mixed, Four(_mm_cvtepi32_ps(right)) * (1.0 / 256.0))
    }
}

/// The colors between two pixels each, of which there are 256 times as much as they are.
#[inline(always)]
fn across([one, two, three, four]: [__m128i; 4], way: Four) -> Colors {
    unsafe {
        let (a, b) = (
            _mm_unpacklo_epi16(one, two),
            _mm_unpacklo_epi16(three, four),
        );
        let (c, d) = (
            _mm_unpackhi_epi16(one, two),
            _mm_unpackhi_epi16(three, four),
        );
        let zero = _mm_setzero_si128();
        let parts = |a: __m128i, b: __m128i| {
            let (one, other) = (_mm_unpacklo_epi32(a, b), _mm_unpackhi_epi32(a, b));
            [
                _mm_unpacklo_epi16(one, zero),
                _mm_unpackhi_epi16(one, zero),
                _mm_unpacklo_epi16(other, zero),
                _mm_unpackhi_epi16(other, zero),
            ]
        };
        let (own, next) = (parts(a, b), parts(c, d));
        four!(part => {
            let own = Four(_mm_cvtepi32_ps(own[part]));
            let next = Four(_mm_cvtepi32_ps(next[part]));
            own.to(next, way) * (1.0 / (255.0 * 256.0))
        })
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

    /// At four places.
    #[inline(always)]
    fn four(&self, x: Four, y: Four) -> Colors {
        let place = |at: Four, corner: f32, count: usize| {
            let at = ((at - corner) * (1.0 / self.cell) - 0.5).max(0.0);
            let at = at.min((count - 1) as f32);
            unsafe {
                let first = _mm_cvttps_epi32(at.0);
                let next = _mm_cmplt_epi32(first, _mm_set1_epi32(count as i32 - 1));
                let way = at - Four(_mm_cvtepi32_ps(first));
                let first: [i32; 4] = std::mem::transmute(first);
                (
                    first,
                    std::mem::transmute::<__m128i, [i32; 4]>(next),
                    way.each(),
                )
            }
        };
        let (column, next, right) = place(x, self.corner.0, self.size.0);
        let (row, under, below) = place(y, self.corner.1, self.size.1);
        turned(four!(lane => {
            let at = row[lane] as usize * self.size.0 + column[lane] as usize;
            // Either all bits are set or none.
            let next = (next[lane] & 1) as usize;
            let under = under[lane] as usize & self.size.0;
            let line = |at: usize| self.cells[at].to(self.cells[at + next], all(right[lane]));
            line(at).to(line(at + under), all(below[lane]))
        }))
    }
}

/// The same three or four numbers of four pixels: blue, green, red and the last part.
type Colors = [Four; 4];

/// From four pixels to their colors.
#[inline(always)]
fn turned([one, two, three, four]: [Shade; 4]) -> Colors {
    unsafe {
        let (a, b) = (_mm_unpacklo_ps(one.0, two.0), _mm_unpackhi_ps(one.0, two.0));
        let (c, d) = (
            _mm_unpacklo_ps(three.0, four.0),
            _mm_unpackhi_ps(three.0, four.0),
        );
        [
            Four(_mm_movelh_ps(a, c)),
            Four(_mm_movehl_ps(c, a)),
            Four(_mm_movelh_ps(b, d)),
            Four(_mm_movehl_ps(d, b)),
        ]
    }
}

/// The same color for four pixels, given as red, green and blue.
#[inline(always)]
fn everywhere([r, g, b]: [f32; 3], last: f32) -> Colors {
    [all(b), all(g), all(r), all(last)]
}

#[inline(always)]
unsafe fn read_four(from: *const u8) -> Colors {
    unsafe {
        let pixels = _mm_loadu_si128(from.cast());
        let bytes = [
            pixels,
            _mm_srli_epi32::<8>(pixels),
            _mm_srli_epi32::<16>(pixels),
            _mm_srli_epi32::<24>(pixels),
        ];
        four!(part => {
            let one = _mm_and_si128(bytes[part], _mm_set1_epi32(255));
            Four(_mm_cvtepi32_ps(one)) * (1.0 / 255.0)
        })
    }
}

#[inline(always)]
unsafe fn write_four(to: *mut u8, colors: Colors) {
    unsafe {
        let [b, g, r, last] = four!(part => _mm_cvtps_epi32((colors[part] * 255.0).0));
        let bytes = _mm_packus_epi16(_mm_packs_epi32(b, g), _mm_packs_epi32(r, last));
        // All blue parts are beside each other so far, and so on.
        let blue_green = _mm_unpacklo_epi8(bytes, _mm_srli_si128::<4>(bytes));
        let others = _mm_srli_si128::<8>(bytes);
        let red_last = _mm_unpacklo_epi8(others, _mm_srli_si128::<4>(others));
        _mm_storeu_si128(to.cast(), _mm_unpacklo_epi16(blue_green, red_last));
    }
}

/// Lets `change` have the pixels from `index` on as four, even if there are fewer.
#[inline(always)]
fn with_four(line: &mut [[u8; 4]], index: usize, change: impl FnOnce(*mut u8)) {
    let line = &mut line[index..];
    if line.len() >= 4 {
        return change(line.as_mut_ptr().cast());
    }
    let mut four = [[0u8; 4]; 4];
    four[..line.len()].copy_from_slice(line);
    change(four.as_mut_ptr().cast());
    line.copy_from_slice(&four[..line.len()]);
}

/// How four pixels beside each other are put together from what lies below. All that has to do with
/// them alone.
#[derive(Clone, Copy)]
struct Bits {
    /// How much of the glass is there, and how opaque its shadow is where it is not.
    mask: Four,
    shadow: Four,
    /// Where they show what lies below, in pixels from the middle of the glass, how far away red and
    /// blue are from that each way, and how blurred it is.
    at: [Four; 2],
    split: [Four; 2],
    level: Four,
    /// What is multiplied with that and added to it. Nothing is added to the last part.
    much: Colors,
    more: [Four; 3],
    /// The light on the rim, how much of it comes back from below, and from the other side.
    light: Four,
    down: Four,
    back: Four,
    /// How much they mirror.
    mirrored: Four,
    /// How much of all that the lines on the rim leave, and what is added at last.
    open: Four,
    late: [Four; 3],
}

impl Bits {
    /// Outside of the glass.
    #[inline(always)]
    fn none() -> Self {
        let zero = all(0.0);
        Self {
            mask: zero,
            shadow: zero,
            at: [zero; 2],
            split: [zero; 2],
            level: zero,
            much: [zero; 4],
            more: [zero; 3],
            light: zero,
            down: zero,
            back: zero,
            mirrored: zero,
            open: all(1.0),
            late: [zero; 3],
        }
    }

    /// Four times the first pixel.
    fn first(self) -> Self {
        let one = |four: Four| all(four.first());
        Self {
            mask: one(self.mask),
            shadow: one(self.shadow),
            at: self.at.map(one),
            split: self.split.map(one),
            level: one(self.level),
            much: self.much.map(one),
            more: self.more.map(one),
            light: one(self.light),
            down: one(self.down),
            back: one(self.back),
            mirrored: one(self.mirrored),
            open: one(self.open),
            late: self.late.map(one),
        }
    }
}

/// Up to four pixels beside each other.
struct Piece {
    x: i32,
    count: usize,
    shadow: Four,
    /// Which of the [`Bits`] they are, if any of the glass is there.
    bits: Option<usize>,
}

/// The part of a line between the corners, in which only what lies below changes.
struct Middle {
    /// Where the [`Bits`] of its first pixel and its last one are.
    bits: usize,
    /// It shows what lies below as it is.
    is_flat: bool,
}

/// Everything about a piece of glass that does not depend on what lies below it. That is most of the
/// work, and stays the same while the glass only moves.
#[derive(Default)]
pub struct Shape {
    constants: Constants,
    /// It has something to mirror.
    has_mirror: bool,
    area: RECT,
    /// Within this all pixels of a line are the same but for what lies below.
    even: RECT,
    /// Where the pieces of each line end, and what is between them.
    lines: Vec<(usize, Option<Middle>)>,
    pieces: Vec<Piece>,
    bits: Vec<Bits>,
}

impl Shape {
    /// Of the part of the glass that is within `area`.
    pub fn new(constants: Constants, has_below: bool, area: RECT) -> Self {
        let mut shape = Self::default();
        shape.set(constants, has_below, area);
        shape
    }

    /// Becomes another one, in the same memory.
    pub fn set(&mut self, constants: Constants, has_below: bool, area: RECT) {
        self.constants = constants;
        self.has_mirror = has_below && constants.mirrors();
        self.area = area;
        self.even = constants.find_even();
        let even = overlap(self.even, area);
        let is_wide = even.right - even.left >= 8;
        self.lines.clear();
        self.pieces.clear();
        self.bits.clear();
        for y in area.top..area.bottom {
            let local = all((y as f32 + 0.5 - constants.center[1]) / constants.unit);
            let bits = |x: i32| {
                let first = x as f32 + 0.5 - constants.center[0];
                let x = (lanes() + first) * (1.0 / constants.unit);
                constants.bits(x, local, self.has_mirror)
            };
            let mut pieces = |from: i32, to: i32| {
                for x in (from..to).step_by(4) {
                    let (bits, _) = bits(x);
                    let is_there = !bits.mask.is_none_above(0.0);
                    if !is_there && bits.shadow.is_none_above(0.0) {
                        continue;
                    }
                    self.pieces.push(Piece {
                        x,
                        count: (to - x).min(4) as usize,
                        shadow: bits.shadow,
                        bits: is_there.then_some(self.bits.len()),
                    });
                    if is_there {
                        self.bits.push(bits);
                    }
                }
            };
            if !is_wide || !(even.top..even.bottom).contains(&y) {
                pieces(area.left, area.right);
                self.lines.push((self.pieces.len(), None));
                continue;
            }
            pieces(area.left, even.left);
            pieces(even.right, area.right);
            let ((from, is_flat), (to, _)) = (bits(even.left), bits(even.right - 1));
            let middle = Middle {
                bits: self.bits.len(),
                is_flat,
            };
            self.bits.extend([from.first(), to.first()]);
            self.lines.push((self.pieces.len(), Some(middle)));
        }
    }

    /// How far it is away from this piece of glass, if that is the same but for its place and the light
    /// of something pressed.
    pub fn distance(
        &self,
        constants: &Constants,
        has_below: bool,
        area: RECT,
    ) -> Option<(i32, i32)> {
        let own = Constants {
            center: constants.center,
            glow: constants.glow,
            light: constants.light,
            opacity: constants.opacity,
            ..self.constants
        };
        let [right, down] = [0, 1].map(|axis| constants.center[axis] - self.constants.center[axis]);
        let is_same = own == *constants
            && self.has_mirror == (has_below && constants.mirrors())
            && right.fract() == 0.0
            && down.fract() == 0.0;
        let away = (right as i32, down as i32);
        (is_same && moved(self.area, away) == area).then_some(away)
    }
}

fn moved(area: RECT, (right, down): (i32, i32)) -> RECT {
    RECT {
        left: area.left + right,
        top: area.top + down,
        right: area.right + right,
        bottom: area.bottom + down,
    }
}

/// The numbers of four pixels beside each other.
#[inline(always)]
fn lanes() -> Four {
    Four(unsafe { _mm_setr_ps(0.0, 1.0, 2.0, 3.0) })
}

/// What lies below in one of the smallest pictures or between two, for looking at it very often.
struct Around {
    corner: Four,
    levels: [Vec<Shade>; 2],
    /// How much larger pixels are, how many there are in a line, and the last place in each.
    sizes: [(f32, usize, Four); 2],
    way: f32,
}

impl Around {
    /// What it sees has to be multiplied with this.
    const PART: f32 = 1.0 / (255.0 * 256.0);

    fn new(below: &Below, level: f32) -> Self {
        let level = level.clamp(0.0, (LEVELS - 1) as f32);
        let (first, way) = (level as usize, level.fract());
        let way = if way < 0.004 { 0.0 } else { way };
        let (x, y) = (below.corner.0 as f32, below.corner.1 as f32);
        let picture = |level: usize| &below.levels[level.min(LEVELS - 1)];
        let colors = |level: usize| {
            let pixels = picture(level);
            let count = (pixels.width * pixels.height) as usize;
            let pixels = pixels.data.as_chunks::<4>().0[..count].iter();
            pixels
                .map(|pixel| unsafe { read(pixel.as_ptr()) } * 255.0)
                .collect()
        };
        let size = |level: usize| {
            let pixels = picture(level);
            let last = |count: u32| ((count - 1) * 256) as f32;
            let last = [last(pixels.width), last(pixels.height)];
            (
                256.0 / (1 << level) as f32,
                pixels.width as usize,
                Four(unsafe { _mm_setr_ps(last[0], last[1], 0.0, 0.0) }),
            )
        };
        Self {
            corner: Four(unsafe { _mm_setr_ps(x, y, 0.0, 0.0) }),
            levels: [
                colors(first),
                if way > 0.0 {
                    colors(first + 1)
                } else {
                    Vec::new()
                },
            ],
            sizes: [size(first), size(first + 1)],
            way,
        }
    }

    /// The color around a place on the canvas, which is the first two numbers.
    #[inline(always)]
    fn at(&self, place: Four) -> Shade {
        let place = place - self.corner;
        let color = self.on(0, place);
        if self.way <= 0.0 {
            return color;
        }
        color.to(self.on(1, place), all(self.way))
    }

    /// The same as `between`.
    #[inline(always)]
    fn on(&self, level: usize, place: Four) -> Shade {
        let (scale, width, last) = &self.sizes[level];
        let at = (place * *scale - 127.5).max(0.0);
        let (column, row) = unsafe {
            let at = _mm_cvttps_epi32(_mm_min_ps(at.0, last.0));
            (
                _mm_cvtsi128_si32(at) as usize,
                _mm_cvtsi128_si32(_mm_shuffle_epi32::<1>(at)) as usize,
            )
        };
        let (right, below) = ((column & 255) as f32, (row & 255) as f32);
        let pixels = &self.levels[level][..];
        let first = (row >> 8) * width + (column >> 8);
        // At the end of a line, or of all lines, nothing is taken of what would come next.
        let next = usize::from(right > 0.0);
        let under = if below > 0.0 { *width } else { 0 };
        let line = |at: usize| pixels[at] * (256.0 - below) + pixels[at + under] * below;
        line(first).to(line(first + next), all(right * (1.0 / 256.0)))
    }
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
    shape: &'a Shape,
    /// How far it is away from where the shape was worked out.
    away: (i32, i32),
    below: Option<&'a Below>,
    mirror: Option<Mirror>,
    frost: Option<Frost>,
}

impl Constants {
    fn mirrors(&self) -> bool {
        self.mirror[0] + self.mirror[1] > 0.0 && self.rim > 0.0
    }

    /// Where all pixels of a line are the same but for what lies below.
    fn find_even(&self) -> RECT {
        if self.droplet[1] > 0.0 {
            return RECT::default();
        }
        let bends = self.radial[0].max(self.radial[1]) * self.unit;
        let (end, is_radial) = if bends > 0.0 {
            // It bends towards the middle, but only near the rim by enough to be seen.
            let least = (0.05 / bends).min(1.0).powf(1.0 / self.bend_curve);
            let lines = self.border_width.max(self.outline_width) + 2.0 * self.device_pixel;
            ((1.0 - least) * self.bend_depth().max(lines), true)
        } else {
            // Further inside, what is nearest is the edge above or below, or it is flat.
            let deep = self.bevel.max(self.band).max(10.0).min(self.half[1]);
            (deep.max(self.roundness()), false)
        };
        let end = end.max(self.radius) + 2.0 * STEP;
        let ends = |axis: usize| {
            let length = (self.half[axis] - end) * self.unit;
            let first = (self.center[axis] - length).ceil() as i32;
            (first, (self.center[axis] + length).floor() as i32)
        };
        let ((left, right), (top, bottom)) = (ends(0), ends(1));
        let (top, bottom) = if is_radial {
            (top, bottom)
        } else {
            (-FAR, FAR)
        };
        RECT {
            left,
            top,
            right,
            bottom,
        }
    }

    /// How deep the bend towards the middle reaches.
    fn bend_depth(&self) -> f32 {
        self.half[0].min(self.half[1]) * self.edge_band / 0.35
    }

    /// The radius of `field`.
    fn roundness(&self) -> f32 {
        let most = (self.half[0].min(self.half[1]) - 0.5 * self.device_pixel).max(0.0);
        self.radius.max(self.band).min(most)
    }

    #[inline(always)]
    fn round(&self, x: Four, y: Four, radius: f32) -> Four {
        let across = x.abs() - (self.half[0] - radius);
        let down = y.abs() - (self.half[1] - radius);
        let (right, below) = (across.max(0.0), down.max(0.0));
        let inside = across.larger(down).min(0.0);
        (right * right + below * below).sqrt() + inside - radius
    }

    fn shape(&self, x: Four, y: Four) -> Four {
        let body = self.round(x, y, self.radius);
        let [middle, radius, bridge] = self.droplet;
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
        let t = (distance * (-1.0 / self.bevel)).part();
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

    /// Everything about four pixels that does not depend on what lies below them, and whether they show
    /// it as it is. Their places are in design units from the middle.
    fn bits(&self, x: Four, y: Four, has_mirror: bool) -> (Bits, bool) {
        let c = self;
        let zero = all(0.0);
        let distance = c.shape(x, y);
        let ny = y * (1.0 / c.half[1]);
        let nx = x * (1.0 / c.half[0]);

        // The shadow is tight and ambient, and stays near the glass.
        let mut bits = Bits::none();
        if c.shadow > 0.0 && !distance.below(-4.0).is_all() {
            let fade = ny.smooth(-0.1, 0.9) * 0.92 + 0.08;
            let outside = distance.smooth(-4.0, 14.0);
            let outside = outside.to(all(1.0), all(c.shadow_flush));
            let near = c.shape(x, y - c.shadow_offset);
            let near = near.smooth(-6.0, c.shadow_softness).rest();
            let far = c.shape(x, y - c.shadow_offset * 1.6);
            let far = far.smooth(-10.0, c.shadow_softness * 1.5).rest();
            let strength = ((near + far) * c.shadow * fade * outside)
                .max(0.0)
                .min(0.85);
            let strength = strength.rest().dim().rest();
            bits.shadow = distance.below(-4.0).pick(zero, strength);
        }
        let soft = (c.device_pixel * 0.75).max(1e-4);
        bits.mask = distance.smooth(-soft, soft).rest();
        if bits.mask.below(1e-6).is_all() {
            bits.mask = zero;
            return (bits, false);
        }

        let is_clear = c.is_clear > 0.5;
        let tint = if is_clear { c.tint } else { 0.0 };
        let top = ny.smooth(-0.05, 0.75).rest() * (nx * 0.12).rest();
        let top = top * (c.top_reflection * 0.6) + c.top_base;
        // What is left of blue, green and red.
        let (dimmed, dimmed_blue) = (top.rest().dim(), (top * 0.72).rest().dim());
        let dimmed = [dimmed_blue, dimmed, dimmed];
        let turned = |[r, g, b]: [f32; 3]| [b, g, r];
        let (color, color_edge, surface) =
            (turned(c.color), turned(c.color_edge), turned(c.surface));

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
            bits.at = [x * c.unit, y * c.unit];
            bits.level = all(middle);
            if is_clear {
                let [b, g, r] = three!(part => dimmed[part] * (1.0 - tint));
                bits.much = [b, g, r, g];
                bits.more = three!(part => all(color[part] * tint));
            } else {
                bits.more = three!(part => dimmed[part] * color[part]);
            }
            return (bits, true);
        }

        // The surface, from the height of the bevel, where that makes a difference.
        let (across, down) = (c.shape(x + STEP, y), c.shape(x, y + STEP));
        let is_colored = is_clear && tint > 0.0 && c.color != c.color_edge;
        let is_seen = c.rim > 0.0 && c.fresnel > 0.0;
        let h = if is_seen || is_colored || c.caustic > 0.0 || c.magnify > 0.0 {
            c.height(distance)
        } else {
            zero
        };
        let depth = h.rest().part();
        let edge = distance
            .negative()
            .smooth(0.0, c.bevel * c.edge_band)
            .rest();
        let way = direction(across - distance, down - distance);
        let steps = [across, down];

        // Where it shows what lies below.
        let (mut bend, mut place, mut level) = ([zero; 2], [x, y], zero);
        if is_clear && is_radial {
            // Towards the middle, strongest at the rim.
            let ratio = (distance.abs() * (-1.0 / c.bend_depth()) + 1.0).part();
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
                let radius = c.roundness();
                let inner = c.round(x, y, radius);
                along = direction(
                    c.round(x + STEP, y, radius) - inner,
                    c.round(x, y + STEP, radius) - inner,
                );
                strength = inner.negative().smooth(0.0, c.band).rest();
            }
            let much = flat.pick(zero, strength.pow(c.bend_curve) * -c.refraction);
            bend = [along[0] * much, along[1] * much];
            let smaller = all(1.0) / (h * c.magnify + 1.0);
            place = [x * smaller, y * smaller];
            let blur = all(c.blur[0]).to(all(c.blur[1]), strength.pow(1.3)) + c.blur_shift;
            level = flat.pick(all(middle), blur.max(0.0));
        }
        let split = c.dispersion * 0.35 * c.unit;
        bits.at = [(place[0] + bend[0]) * c.unit, (place[1] + bend[1]) * c.unit];
        bits.split = [bend[0] * split, bend[1] * split];
        bits.level = level;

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
        let dimmed = three!(part => dimmed[part] * dark);
        if is_clear {
            let [b, g, r] = three!(part => dimmed[part] * (1.0 - tint));
            bits.much = [b, g, r, g];
            let own = if is_colored { depth.pow(1.6) } else { zero };
            bits.more = three!(part => {
                (own * (color_edge[part] - color[part]) + color[part]) * tint * dark
            });
        } else {
            // Tinted glass has its own color in the middle, and is thinner towards the rim.
            let thin = (edge * c.edge_clear).rest();
            bits.more = three!(part => {
                (thin * (color[part] - surface[part]) + surface[part]) * dimmed[part]
            });
        }

        // The light on the rim leans a little towards the mouse.
        let width = (c.device_pixel * 1.1).max(1.0) * c.rim_width;
        bits.down = down;
        if c.rim > 0.0 {
            let fresnel = if is_seen {
                let steep = [
                    (c.height(steps[0]) - h) * (42.0 / STEP),
                    (c.height(steps[1]) - h) * (42.0 / STEP),
                ];
                let steep = steep[0] * steep[0] + steep[1] * steep[1] + 1.0;
                let normal = all(1.0) / steep.sqrt();
                let fresnel = normal.rest().part();
                let fresnel = fresnel * fresnel * fresnel;
                fresnel * fresnel
            } else {
                zero
            };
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
            bits.back = left.to(away, lean);
            let light = line * studio.to(aimed, lean) * c.rim + fresnel * front * c.fresnel;
            bits.light = flat.pick(zero, light);
            if has_mirror {
                let into = (distance * (-1.0 / c.mirror[2].max(1e-3))).part();
                let inner = distance.negative().smooth(0.0, width * 1.8);
                let inner = into.rest() * inner * c.mirror[1];
                let much = (line * c.mirror[0]).larger(inner).min(1.0);
                bits.mirrored = into.below(1.0).pick(flat.pick(zero, much), zero);
            }
        }

        let caustic = flat.pick(zero, depth.smooth(0.72, 0.98) * down * c.caustic);
        let line = |width: f32, [r, g, b, a]: [f32; 4]| {
            if width < 1e-4 {
                return (zero, [b, g, r]);
            }
            (distance.smooth(-width - soft, -width + soft) * a, [b, g, r])
        };
        let (bordered, border) = line(c.border_width, c.border);
        let (outlined, outline) = line(c.outline_width, c.outline);
        bits.open = bordered.rest() * outlined.rest();
        let warm = [0.86, 0.92, 1.0];
        bits.late = three!(part => {
            caustic * warm[part] * bits.open
                + bordered * border[part] * outlined.rest()
                + outlined * outline[part]
        });
        (bits, false)
    }

    /// Works out what the rim mirrors. Between the ends of `even` it is much the same.
    fn look_around(&self, below: &Below, even: RECT) -> Mirror {
        let c = self;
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
        let around = Around::new(below, level);
        let length = step / c.unit;
        let inside = c.half[0].min(c.half[1]);
        // Along the edges it only changes with what is there, which is much more blurred than this.
        let is_between = |column: usize| {
            let x = |column: usize| (corner[0] + column as f32 * step) as i32;
            column % 2 == 1 && x(column - 1) > even.left && x(column + 1) < even.right
        };
        for row in 0..count[1] {
            let y = (corner[1] - c.center[1]) / c.unit + row as f32 * length;
            for column in (0..count[0]).step_by(4) {
                let first = (corner[0] - c.center[0]) / c.unit + column as f32 * length;
                let x = lanes() * length + first;
                let (distance, way) = c.edge(x, all(y));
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
                    // Places on the canvas from here on.
                    let place = |[x, y]: [f32; 2]| Four(unsafe { _mm_setr_ps(x, y, 0.0, 0.0) });
                    let aside = c.softness * 0.7 * c.unit;
                    let across = place([-way[1] * aside, way[0] * aside]);
                    let way = place([way[0] * c.unit, way[1] * c.unit]);
                    let rim = place([c.center[0] + rim[0] * c.unit, c.center[1] + rim[1] * c.unit]);
                    let (mut out, mut under) = (all(0.0), all(0.0));
                    for (index, share) in [0.25, 0.35, 0.4].into_iter().enumerate() {
                        let ahead = look * (0.4 + 0.3 * index as f32);
                        let gathered = |far: f32| {
                            let middle = rim + way * far;
                            let sides = around.at(middle + across) + around.at(middle - across);
                            around.at(middle) * 0.4 + sides * 0.3
                        };
                        out = out + gathered(ahead) * share;
                        under = under + gathered(-ahead.min(inside)) * share;
                    }
                    let (out, under) = (out * Around::PART, under * Around::PART);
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
}

impl<'a> Glass<'a> {
    /// Glass of a shape that was worked out `away` from it. Without something below, it lies on nothing
    /// but the panel.
    pub fn new(
        constants: Constants,
        shape: &'a Shape,
        away: (i32, i32),
        below: Option<&'a Below>,
    ) -> Self {
        let clear = below.filter(|_| constants.is_clear > 0.5 && constants.tint < 1.0);
        let softness = constants.frost_blur * constants.unit;
        let is_frosted = constants.frost_blur > 0.0;
        let mirrored = below.filter(|_| shape.has_mirror);
        let even = moved(shape.even, away);
        Self {
            constants,
            shape,
            away,
            below: clear,
            mirror: mirrored.map(|below| constants.look_around(below, even)),
            frost: clear
                .filter(|_| is_frosted)
                .map(|below| Frost::new(below, softness)),
        }
    }

    fn is_lit(&self) -> bool {
        self.constants.glow[3] + self.constants.light[3] > 0.0
    }

    /// The light of something pressed on four pixels. It is worked out for each of them, so that all
    /// else can stay the same along a line.
    #[inline]
    fn lit(&self, mut glass: Colors, (x, y): (Four, Four)) -> Colors {
        let c = &self.constants;
        let away = |[to_x, to_y, radius, _]: [f32; 4]| {
            let x = (x - c.center[0]) * (1.0 / c.unit) - to_x;
            let y = (y - c.center[1]) * (1.0 / c.unit) - to_y;
            (x * x + y * y) * (1.0 / (radius * radius))
        };
        if c.glow[3] > 0.0 {
            // It brightens what is there and keeps its color.
            let near = away(c.glow).negative().exp();
            let light = gray(&glass).max(1e-4);
            let power = all(1.0) / (near * c.glow[3] + 1.0) - 1.0;
            let brighter = (light.log2() * power).exp2();
            let [_, _, _, last] = glass;
            let [blue, green, red] = three!(part => glass[part] * brighter);
            glass = [blue, green, red, last];
        }
        if c.light[3] > 0.0 {
            let white = away(c.light).sqrt().rest().max(0.0) * c.light[3];
            let white = white.min(1.0);
            let [blue, green, red, last] = glass;
            let one = all(1.0);
            glass = [
                blue.to(one, white),
                green.to(one, white),
                red.to(one, white),
                last * white.rest(),
            ];
        }
        glass
    }

    /// What four pixels show of what lies below, before the glass itself changes it.
    #[inline(always)]
    fn seen(&self, bits: &Bits) -> Colors {
        let c = &self.constants;
        let Some(below) = self.below else {
            return everywhere(c.surface, 1.0);
        };
        let (x, y) = (bits.at[0] + c.center[0], bits.at[1] + c.center[1]);
        let blurred = self.frost.as_ref().map(|frost| frost.four(x, y));
        match blurred {
            Some(blurred) if c.frost_mix >= 1.0 => blurred,
            Some(blurred) => {
                let seen = below.bent((x, y), bits.split, bits.level);
                four!(part => seen[part].to(blurred[part], all(c.frost_mix)))
            }
            None => below.bent((x, y), bits.split, bits.level),
        }
    }

    /// The colors of four pixels at these places in pixels in which this is `seen` through the glass and
    /// `mirrored`, and how much of what was there before they replace.
    #[inline(always)]
    fn color(
        &self,
        seen: Colors,
        bits: &Bits,
        place: (Four, Four),
        mirrored: impl FnOnce() -> [Colors; 2],
    ) -> (Colors, Four) {
        let c = &self.constants;
        let surface = everywhere(c.surface, 1.0);
        let mut glass = three!(part => seen[part]);
        if c.saturation != 1.0 {
            let gray = gray(&seen);
            glass = three!(part => gray.to(glass[part], all(c.saturation)).max(0.0));
        }
        glass = three!(part => glass[part] * bits.much[part] + bits.more[part]);
        let mut through = seen[3] * bits.much[3];
        let mirrors = !bits.mirrored.is_none_above(0.0);
        if mirrors || !bits.light.is_none_above(0.0) {
            let [seen, under] = if mirrors {
                mirrored()
            } else {
                [surface, surface]
            };
            // The far side is lit by what bounces back from the surroundings, and takes their color.
            let bright = seen[0].larger(seen[1]).larger(seen[2]);
            let much = bright.smooth(0.08, 0.5) * c.is_clear;
            let whole = all(1.0) / bright.max(1e-3);
            let (down, back) = (bits.down * 0.6, bits.back * 0.85);
            glass = three!(part => {
                let bounce = all(1.0).to(seen[part] * whole, much);
                let color = all(1.0).to(bounce, down).to(bounce * 0.6, back);
                glass[part] + color * bits.light
            });
            if mirrors {
                let differs = three!(part => (seen[part] - under[part]) * 1.8);
                let [blue, green, red] = three!(part => differs[part].abs());
                let much = blue.larger(green).larger(red);
                let whole = all(1.0) / much.max(1e-4);
                let mirrored = bits.mirrored * much.min(1.0);
                let darkens = mirrored * c.mirror[3];
                glass = three!(part => {
                    let hue = differs[part] * whole;
                    let own = glass[part] * (hue.negative().max(0.0) * darkens).rest();
                    let lighter = ((under[part] + hue).part() - own).max(0.0);
                    own + lighter * mirrored
                });
            }
        }
        if self.is_lit() {
            let [blue, green, red] = glass;
            let lit = self.lit([blue, green, red, through], place);
            glass = three!(part => lit[part]);
            through = lit[3];
        }
        glass = three!(part => (glass[part] * bits.open + bits.late[part]).part());
        let through = (through * bits.open).part();
        let [blue, green, red, opaque] = over_panel(glass, through, surface);
        let color = [
            blue * bits.mask,
            green * bits.mask,
            red * bits.mask,
            bits.shadow.to(opaque, bits.mask),
        ];
        let cover = bits.shadow + bits.shadow.rest() * bits.mask;
        (four!(part => color[part] * c.opacity), cover * c.opacity)
    }

    /// Paints it over `pixels`, which begin at `corner` on the canvas.
    pub fn paint(&self, pixels: &mut Pixels, corner: (i32, i32)) {
        let area = moved(self.shape.area, self.away);
        if is_empty(area) {
            return;
        }
        let even = overlap(moved(self.shape.even, self.away), area);
        let row_length = pixels.width as usize * 4;
        let lines = (area.top - corner.1) as usize..(area.bottom - corner.1) as usize;
        let rows = &mut pixels.data[lines.start * row_length..lines.end * row_length];
        let mut spare = Spare::default();
        let mut start = 0;
        let lines = self
            .shape
            .lines
            .iter()
            .zip(rows.chunks_exact_mut(row_length));
        for (y, ((end, middle), line)) in (area.top..).zip(lines) {
            let line = line.as_chunks_mut::<4>().0;
            for piece in &self.shape.pieces[start..*end] {
                self.paint_piece(line, corner.0, y, piece);
            }
            start = *end;
            if let Some(middle) = middle {
                let ends = (even.left - corner.0) as usize..(even.right - corner.0) as usize;
                let line = &mut line[ends];
                self.paint_middle(line, (even.left, y), middle, &mut spare);
            }
        }
    }

    #[inline(always)]
    fn paint_piece(&self, line: &mut [[u8; 4]], left: i32, y: i32, piece: &Piece) {
        let x = piece.x + self.away.0;
        let start = (x - left) as usize;
        let line = &mut line[..start + piece.count];
        let (color, cover) = match piece.bits {
            None => {
                let shadow = piece.shadow * self.constants.opacity;
                let none = all(0.0);
                ([none, none, none, shadow], shadow)
            }
            Some(index) => {
                let bits = &self.shape.bits[index];
                let place = (lanes() + (x as f32 + 0.5), all(y as f32 + 0.5));
                self.color(self.seen(bits), bits, place, || {
                    let (across, much) = (place.0.each(), bits.mirrored.each());
                    let plain = shade(self.constants.surface, 1.0);
                    self.mirrored(|mirror, lane| {
                        if much[lane] > 0.0 {
                            mirror.at((across[lane], y as f32 + 0.5))
                        } else {
                            (plain, plain)
                        }
                    })
                })
            }
        };
        with_four(line, start, |pixels| put(pixels, color, cover));
    }

    /// What four pixels mirror, from what each of them does.
    #[inline(always)]
    fn mirrored(&self, one: impl Fn(&Mirror, usize) -> (Shade, Shade)) -> [Colors; 2] {
        let Some(mirror) = &self.mirror else {
            return [everywhere(self.constants.surface, 1.0); 2];
        };
        let both = four!(lane => one(mirror, lane));
        [
            turned(four!(lane => both[lane].0)),
            turned(four!(lane => both[lane].1)),
        ]
    }

    /// The part of a line in which only what lies below changes, from the pixels at its ends. It begins
    /// at `start`.
    fn paint_middle(
        &self,
        line: &mut [[u8; 4]],
        start: (i32, i32),
        middle: &Middle,
        spare: &mut Spare,
    ) {
        let (from, to) = (
            self.shape.bits[middle.bits],
            self.shape.bits[middle.bits + 1],
        );
        if from.mask.is_none_above(0.0) {
            // Nothing but the shadow is there.
            let shadow = from.shadow * self.constants.opacity;
            if !shadow.is_none_above(0.0) {
                let none = all(0.0);
                for index in (0..line.len()).step_by(4) {
                    let color = [none, none, none, shadow];
                    with_four(line, index, |pixels| put(pixels, color, shadow));
                }
            }
            return;
        }
        let part = 1.0 / (line.len() - 1) as f32;
        let height = all(start.1 as f32 + 0.5);
        let left = start.0 as f32 + 0.5;
        if self.below.is_none() && self.mirror.is_none() && !self.is_lit() {
            // The same is below all of it.
            let none = || [everywhere(self.constants.surface, 1.0); 2];
            let place = (all(left), height);
            let (color, cover) = self.color(self.seen(&from), &from, place, none);
            let (end, _) = self.color(self.seen(&to), &to, place, none);
            let step = four!(index => (end[index] - color[index]) * part);
            for index in (0..line.len()).step_by(4) {
                let far = lanes() + index as f32;
                let color = four!(part => color[part] + step[part] * far);
                with_four(line, index, |pixels| put(pixels, color, cover));
            }
            return;
        }
        // Only the light from above becomes a little weaker to one side.
        let much = four!(index => (to.much[index] - from.much[index]) * part);
        let more = three!(index => (to.more[index] - from.more[index]) * part);
        let step = ((to.at[0] - from.at[0]) * part).first();
        let is_plain = middle.is_flat
            && from.mask.first() >= 1.0
            && from.shadow.first() <= 0.0
            && from.level.first() <= 0.0
            && self.constants.saturation == 1.0
            && self.constants.opacity >= 1.0
            && !self.is_lit();
        if is_plain && self.below.is_some() {
            let surface = everywhere(self.constants.surface, 1.0);
            for index in (0..line.len()).step_by(4) {
                let far = lanes() + index as f32;
                with_four(line, index, |pixels| {
                    // It shows what is there already.
                    let [blue, green, red, last] = unsafe { read_four(pixels) };
                    let through = last.rest();
                    let own = [blue, green, red];
                    let glass = three!(part => {
                        let seen = own[part] + surface[part] * through;
                        let much = from.much[part] + much[part] * far;
                        (seen * much + from.more[part] + more[part] * far).part()
                    });
                    let through = (through * (from.much[3] + much[3] * far)).part();
                    unsafe { write_four(pixels, over_panel(glass, through, surface)) };
                });
            }
            return;
        }
        if from.mirrored.first() > 0.0
            && let Some(mirror) = &self.mirror
        {
            mirror.line(start.1 as f32 + 0.5, &mut spare.mirrored);
        }
        // Everything that such a line shows is on a line itself.
        let on_line = self
            .below
            .filter(|_| self.frost.is_none() && from.split[0].first().abs() <= 0.03);
        let on_line = on_line.map(|below| {
            let at = [0, 1].map(|axis| from.at[axis].first() + self.constants.center[axis]);
            let (split, level) = (from.split[1].first(), from.level.first());
            below.line(at, split, level, step, line.len(), &mut spare.lines)
        });
        for index in (0..line.len()).step_by(4) {
            let far = lanes() + index as f32;
            let mut bits = from;
            bits.at[0] = from.at[0] + far * step;
            bits.more = three!(part => from.more[part] + more[part] * far);
            bits.much = four!(part => from.much[part] + much[part] * far);
            let seen = match &on_line {
                Some(line) => line.four(index),
                None => self.seen(&bits),
            };
            let x = far + left;
            let (color, cover) = self.color(seen, &bits, (x, height), || {
                let x = x.each();
                self.mirrored(|mirror, lane| mirror.on(&spare.mirrored, x[lane]))
            });
            with_four(line, index, |pixels| put(pixels, color, cover));
        }
    }
}

/// How bright four pixels are.
#[inline(always)]
fn gray([blue, green, red, _]: &Colors) -> Four {
    *red * GRAY[0] + *green * GRAY[1] + *blue * GRAY[2]
}

/// Only what is not the panel itself, of which this much is seen. Light on dark glass is brighter than
/// its opacity alone would allow.
#[inline(always)]
fn over_panel(glass: [Four; 3], through: Four, surface: Colors) -> Colors {
    let [blue, green, red] = three!(part => (glass[part] - surface[part] * through).part());
    let opaque = through.rest().larger(blue.larger(green).larger(red));
    [blue, green, red, opaque]
}

/// Puts four pixels over others, of which they replace this much.
#[inline(always)]
fn put(pixels: *mut u8, color: Colors, cover: Four) {
    unsafe {
        let before = read_four(pixels);
        let left = cover.rest();
        write_four(pixels, four!(part => before[part] * left + color[part]));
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

    fn line(&self, y: f32, line: &mut Vec<(Shade, Shade)>) {
        let (row, way) = self.before(y, self.corner.1, self.rows);
        let lines = self.seen[row * self.columns..].iter();
        let next = &self.seen[(row + 1) * self.columns..];
        let both = lines.zip(next).take(self.columns);
        line.clear();
        line.extend(both.map(|(one, other)| (one.0.to(other.0, way), one.1.to(other.1, way))));
    }
}

// ---- the panel leans in ----

/// Each pixel mixed with those around it, itself twice as strong as the next ones on a line. `lines` is
/// only memory for this.
fn soften(from: &Pixels, to: &mut Pixels, lines: &mut [Vec<u8>; 3]) {
    let row_length = from.width as usize * 4;
    let height = from.height as usize;
    let length = row_length * height;
    (to.width, to.height) = (from.width, from.height);
    to.data.resize(length + SPARE, 0);
    // Between two pixels on both sides of others, without becoming brighter each time.
    let mix = |before: *const u8, after: *const u8, own: *const u8, to: *mut u8| unsafe {
        let load = |from: *const u8| _mm_loadu_si128(from.cast());
        let (before, after) = (load(before), load(after));
        let odd = _mm_and_si128(_mm_xor_si128(before, after), _mm_set1_epi8(1));
        let sides = _mm_sub_epi8(_mm_avg_epu8(before, after), odd);
        _mm_storeu_si128(to.cast(), _mm_avg_epu8(sides, load(own)));
    };
    // The first and the last pixels, which do not have others on both sides, stay as they are, and so
    // do those on the first line and the last one. The rim of the panel does not move.
    let across = |row: usize, line: &mut Vec<u8>| {
        let start = row * row_length;
        line.clear();
        line.extend_from_slice(&from.data[start..start + row_length]);
        line.resize(row_length + 16, 0);
        let first = if row == 0 { 4 } else { 0 };
        for at in (first..row_length).step_by(16) {
            let own = start + at;
            if own + 20 > length {
                break;
            }
            unsafe {
                let pixels = from.data.as_ptr().add(own);
                mix(
                    pixels.sub(4),
                    pixels.add(4),
                    pixels,
                    line.as_mut_ptr().add(at),
                );
            }
        }
    };
    let [above, own, below] = lines;
    across(0, own);
    for row in 0..height {
        let to = &mut to.data[row * row_length..][..row_length];
        if row + 1 < height {
            across(row + 1, below);
        }
        if row == 0 || row + 1 == height {
            to.copy_from_slice(&own[..row_length]);
        } else {
            let (parts, rest) = to.as_chunks_mut::<16>();
            let count = parts.len();
            let mixed = |at: usize, to: *mut u8| {
                let line = |line: &Vec<u8>| line[at..at + 16].as_ptr();
                mix(line(above), line(below), line(own), to);
            };
            for (index, part) in parts.iter_mut().enumerate() {
                mixed(16 * index, part.as_mut_ptr());
            }
            if !rest.is_empty() {
                let mut last = [0; 16];
                mixed(16 * count, last.as_mut_ptr());
                rest.copy_from_slice(&last[..rest.len()]);
            }
        }
        std::mem::swap(above, own);
        std::mem::swap(own, below);
    }
}

/// Whether nobody can see that a place has moved.
fn is_still(sway: Four) -> bool {
    let [right, down, blur, _] = sway.each();
    right.abs() + down.abs() + blur <= 0.2
}

/// Where it is this much out of focus, only every second pixel each way is worked out.
const HAZY: f32 = 2.5;

/// Up to this, no smaller pictures are looked at.
const NEAR: f32 = 5.0;

/// How many places around one are mixed where it is far out of focus, four at once.
const PLACES: usize = 16;

/// How far everything moves is worked out at every so many pixels. It changes slowly from one to the
/// next, and as many are painted at once.
const NODE: usize = 4;

/// Length of the squares of which some have only one color.
const SQUARE: usize = 16;

/// How many lines a thread paints before it looks for more.
const LINES: usize = 2 * SQUARE;

/// All of the panel with everything on it, as it is while it does not lean in.
#[derive(Default)]
pub struct Upright {
    /// It has to be filled, and then [`set`](Self::set).
    pub pixels: Pixels,
    below: Below,
    surface: [f32; 3],
    /// The same out of focus, first by the root of 2 and then by that of 6, the most below [`HAZY`].
    soft: [Pixels; 2],
    /// The color of each square, if it has only one.
    squares: Vec<Option<[u8; 4]>>,
    /// What it looked like the last time it leaned in.
    content: Pixels,
    lines: [Vec<u8>; 3],
}

impl Upright {
    /// Takes the pixels of a panel with this color as they are now.
    pub fn set(&mut self, surface: Color) {
        self.surface = [surface.r, surface.g, surface.b];
        self.below.set(&self.pixels, (0, 0), self.surface);
        let row_length = self.pixels.width as usize * 4;
        self.squares.clear();
        for lines in self.pixels.data.chunks(SQUARE * row_length) {
            for start in (0..row_length).step_by(4 * SQUARE) {
                let end = (start + 4 * SQUARE).min(row_length);
                let color: [u8; 4] = std::array::from_fn(|part| lines[start + part]);
                let is_plain = |line: &[u8]| {
                    let (parts, rest) = line[start..end].as_chunks::<16>();
                    let same = parts.iter().all(|part| unsafe {
                        let color = _mm_set1_epi32(i32::from_le_bytes(color));
                        let same = _mm_cmpeq_epi8(_mm_loadu_si128(part.as_ptr().cast()), color);
                        _mm_movemask_epi8(same) == 0xffff
                    });
                    same && rest.as_chunks::<4>().0.iter().all(|pixel| *pixel == color)
                };
                let is_plain = lines.chunks_exact(row_length).all(is_plain);
                self.squares.push(is_plain.then_some(color));
            }
        }
        let [first, second] = &mut self.soft;
        soften(&self.below.levels[0], first, &mut self.lines);
        // Twice, with the memory for what it looks like in between.
        soften(first, &mut self.content, &mut self.lines);
        soften(&self.content, second, &mut self.lines);
    }

    /// What is seen at four places that are no more than [`HAZY`] out of focus.
    #[inline(always)]
    fn soft(&self, x: Four, y: Four, blur: Four) -> Colors {
        let sharp = &self.below.levels[0];
        let much = blur * blur;
        let [first, second] = &self.soft;
        let is_sharp = much.below(0.02);
        if is_sharp.is_all() {
            return between_four(sharp, x, y, 1.0);
        }
        let little = much.below(2.0);
        let first = between_four(first, x, y, 1.0);
        let near = || {
            let sharp = between_four(sharp, x, y, 1.0);
            let way = is_sharp.pick(all(0.0), much * 0.5);
            four!(part => sharp[part].to(first[part], way))
        };
        if little.is_all() {
            return near();
        }
        let second = between_four(second, x, y, 1.0);
        let way = ((much - 2.0) * 0.25).min(1.0);
        let far = four!(part => first[part].to(second[part], way));
        if little.is_none() {
            return far;
        }
        let near = near();
        four!(part => little.pick(near[part], far[part]))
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
    pub fn lean(&mut self, lean: &Lean, scale: f32) -> &Pixels {
        let mut content = std::mem::take(&mut self.content);
        (content.width, content.height) = (self.pixels.width, self.pixels.height);
        content.data.clear();
        content.data.extend_from_slice(&self.pixels.data);
        self.paint(&mut content, lean, scale);
        self.content = content;
        &self.content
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
        let surface = everywhere(self.surface, 1.0);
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
        let place = |index: usize| (index * NODE) as f32 + 0.5;
        let around: [(Four, Four); PLACES / 4] = std::array::from_fn(|index| {
            let four: [[f32; 2]; 4] = std::array::from_fn(|lane| {
                let index = 4 * index + lane + 1;
                let (down, across) = (index as f32 * 2.39996).sin_cos();
                let far = (index as f32 / PLACES as f32).sqrt();
                [across * far, down * far]
            });
            let axis = |axis: usize| {
                let [a, b, c, d] = four.map(|place| place[axis]);
                Four(unsafe { _mm_setr_ps(a, b, c, d) })
            };
            (axis(0), axis(1))
        });
        let level = |blur: f32| {
            if blur > NEAR {
                (blur / NEAR).log2()
            } else {
                0.0
            }
        };
        let blurred = |(x, y): (f32, f32), blur: f32| {
            // So many places hide which of the smaller pictures they are from.
            let level = level(blur).round().min((LEVELS - 1) as f32) as usize;
            let (pixels, scale) = (&below.levels[level], 1.0 / (1 << level) as f32);
            let mut sum = [all(0.0); 4];
            for (across, down) in &around {
                let colors = between_four(pixels, *across * blur + x, *down * blur + y, scale);
                sum = four!(part => sum[part] + colors[part]);
            }
            let [one, two, three, four] = turned(sum);
            let sum = one + two + three + four + between(pixels, x, y, scale);
            sum * (1.0 / (PLACES + 1) as f32)
        };
        let (width, row_length) = (content.width as usize, content.width as usize * 4);
        let paint = |top: usize, rows: &mut [u8]| {
            // The hazy parts look a little further down.
            let first = top / NODE;
            let last = (top + rows.len() / row_length + 2) / NODE + 1;
            let mut nodes = Vec::with_capacity((last + 1 - first) * columns);
            for row in first..=last {
                nodes.extend((0..columns).map(|column| moves(place(column), place(row))));
            }
            // What the hazy parts show at every second pixel of the two lines around the one that is
            // painted, and of which line each of them is.
            let mut hazy = vec![(usize::MAX, all(0.0)); 2 * (width / 2 + 3)];
            for (y, pixels) in (top..).zip(rows.chunks_exact_mut(row_length)) {
                let on_line = |row: usize, down: usize, column: usize| {
                    let row = row - first;
                    let above = nodes[row * columns + column];
                    above.to(
                        nodes[(row + 1) * columns + column],
                        all(down as f32 / NODE as f32),
                    )
                };
                let pixels = pixels.as_chunks_mut::<4>().0;
                let unmoved = &unmoved[y / SQUARE * squares..][..squares];
                let mut next = on_line(y / NODE, y % NODE, 0);
                for column in 0..width.div_ceil(NODE) {
                    let start = next;
                    next = on_line(y / NODE, y % NODE, column + 1);
                    let start_x = column * NODE;
                    if unmoved[start_x / SQUARE] || (is_still(start) && is_still(next)) {
                        continue;
                    }
                    let step = ((next - start) * (1.0 / NODE as f32)).spread();
                    let start = start.spread();
                    let [right, down, blur, split] =
                        four!(part => start[part] + lanes() * step[part]);
                    let (at_x, at_y) = (lanes() + (start_x as f32 + 0.5), all(y as f32 + 0.5));
                    let shown = (right * right + down * down).sqrt() + blur;
                    let shown = (right.abs() + down.abs() + blur)
                        .below(3.0)
                        .pick(shown.smooth(0.2, 1.2), all(1.0));
                    let (from_x, from_y) = (at_x + right, at_y + down);
                    let mut seen = if blur.is_all_above(HAZY) {
                        [all(0.0); 4]
                    } else {
                        self.soft(from_x, from_y, blur)
                    };
                    if !blur.is_none_above(HAZY) {
                        let mut at = |row: usize, column: usize| {
                            let known = &mut hazy[2 * column + row % 2];
                            if known.0 != row {
                                let (x, y) = (2 * column, 2 * row);
                                let start = on_line(y / NODE, y % NODE, x / NODE);
                                let end =
                                    on_line(y / NODE, y % NODE, (x / NODE + 1).min(columns - 1));
                                let way = all((x % NODE) as f32 / NODE as f32);
                                let [right, down, blur, _] = start.to(end, way).each();
                                let place = (x as f32 + 0.5 + right, y as f32 + 0.5 + down);
                                *known = (row, blurred(place, blur));
                            }
                            known.1
                        };
                        let [one, two, three] = three!(index => {
                            let column = start_x / 2 + index;
                            let color = at(y / 2, column);
                            if y % 2 == 0 {
                                color
                            } else {
                                (color + at(y / 2 + 1, column)) * 0.5
                            }
                        });
                        let colors = [one, (one + two) * 0.5, two, (two + three) * 0.5];
                        let (colors, sharp) = (turned(colors), blur.up_to(HAZY));
                        seen = four!(part => sharp.pick(seen[part], colors[part]));
                    }
                    if !split.is_none_above(0.05) {
                        let (right, down) = (at_x - point.0, at_y - point.1);
                        let far = (right * right + down * down).sqrt().max(0.001);
                        let away = [right * split / far, down * split / far];
                        let stays = split.up_to(0.05);
                        let other = if blur.is_none_above(NEAR) {
                            let picture = &below.levels[0];
                            let red =
                                between_four(picture, from_x + away[0], from_y + away[1], 1.0);
                            let blue =
                                between_four(picture, from_x - away[0], from_y - away[1], 1.0);
                            // Nobody can see less.
                            let least = away[0].abs().larger(away[1].abs()).up_to(0.03);
                            [
                                least.pick(seen[0], blue[0]),
                                seen[1],
                                least.pick(seen[2], red[2]),
                                seen[3],
                            ]
                        } else {
                            let (x, y) = (from_x.each(), from_y.each());
                            let (away, blur) = ([away[0].each(), away[1].each()], blur.each());
                            let mut pixels = turned(seen);
                            for (lane, pixel) in pixels.iter_mut().enumerate() {
                                let away = [away[0][lane], away[1][lane]];
                                let at = (x[lane], y[lane]);
                                *pixel = below.split(*pixel, at, away, level(blur[lane]));
                            }
                            turned(pixels)
                        };
                        seen = four!(part => {
                            stays.pick(seen[part], seen[part].to(other[part], all(0.5)))
                        });
                    }
                    let own = over_panel([seen[0], seen[1], seen[2]], seen[3], surface);
                    with_four(pixels, start_x, |pixels| unsafe {
                        let before = read_four(pixels);
                        write_four(pixels, four!(part => before[part].to(own[part], shown)));
                    });
                }
            }
        };
        let lines = area.top as usize / LINES * LINES..area.bottom as usize;
        let rows = &mut content.data[lines.start * row_length..lines.end * row_length];
        share(rows, LINES * row_length, |index, rows| {
            paint(lines.start + index * LINES, rows)
        });
    }
}

/// Paints bands of lines, `length` bytes each, with several threads. What is large moves for a moment
/// only, but has to do so evenly, and one thread would need longer for it than there is for a frame.
fn share(rows: &mut [u8], length: usize, paint: impl Fn(usize, &mut [u8]) + Sync) {
    let most = std::thread::available_parallelism().map_or(1, |count| count.get());
    let bands = Mutex::new(rows.chunks_mut(length).enumerate());
    let work = || {
        let next = || bands.lock().ok()?.next();
        while let Some((index, rows)) = next() {
            paint(index, rows);
        }
    };
    std::thread::scope(|scope| {
        for _ in 1..THREADS.min(most) {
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

    impl Below {
        pub fn of(content: &Pixels, corner: (i32, i32), surface: [f32; 3]) -> Self {
            let mut below = Self::default();
            below.set(content, corner, surface);
            below
        }
    }

    impl Upright {
        pub fn of(pixels: Pixels, surface: Color) -> Self {
            let mut upright = Self {
                pixels,
                ..Self::default()
            };
            upright.set(surface);
            upright
        }
    }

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
        let mut upright = Upright::of(pixels, Color::hex(0x202020));
        let skipped = upright.unmoved(20.0).iter().filter(|it| **it).count();
        assert!(skipped > 10, "{skipped}");
        let mut every = Upright::of(upright.pixels.clone(), Color::hex(0x202020));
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
        let below = Below::of(&content, (0, 0), [1.0; 3]);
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
        let below = Below::of(&content, (0, 0), [1.0, 0.0, 0.5]);
        assert_eq!(below.levels[0].data[..4], [128, 0, 255, 255]);
        assert_eq!(below.levels[0].data[4..8], [64, 0, 127, 127]);
        assert_eq!(below.levels[0].data[8..12], [128, 0, 255, 255]);
    }
}
