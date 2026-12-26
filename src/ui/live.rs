//! The rim of a panel of glass, which bends what lies below it.
//!
//! The compositor of Windows shows what is behind the panel, but it cannot bend it. So a thread of its
//! own finds out what is seen in the panel and paints the rim from that, and the panel only has to show
//! the result. How it does that and what it costs is in docs/adr/0007.

use std::arch::x86_64::*;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::*;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::WindowsAndMessaging::*;

use super::canvas::Color;
use super::desktop::{Camera, Screen};
use super::glass::{Constants, GRAY, Lens, Mapping, is_empty, overlap, whole};
use super::{BELOW, screen_around, screens_in};
use crate::image::Pixels;
use crate::paste::is_shown;

/// From one picture to the next while the panel moves, while something below it changes, while
/// nothing did for a moment, and while nothing did for long. Only the rim waits for them, but what the
/// compositor shows beside it does not: with much longer ones, the rim is seen to lag behind a video.
const MOVING: Duration = Duration::from_millis(16);
const PACES: [Duration; 3] = [
    Duration::from_millis(20),
    Duration::from_millis(33),
    Duration::from_millis(60),
];
/// How long nothing has to change for the slower ones.
const MOMENT: Duration = Duration::from_secs(1);
const LONG: Duration = Duration::from_secs(5);
/// The panel does not move any more if it did not for this long.
const REST: Duration = Duration::from_millis(150);
/// From one frame of the panel until it is certainly on the screen.
const ARRIVAL: Duration = Duration::from_millis(60);
/// The sum of a cell with more pixels than 16 times 16 would not fit into 16 bits.
const LARGEST_CELL: usize = 16;
/// Changes of less than this, of 255, cannot be seen.
const VISIBLE: f32 = 1.2;
/// What the panel lets through is known less exactly.
const UNSURE: f32 = 2.5;
/// So much of a pixel has to let something through, of 255, and as a share of the cells. No more of the
/// rim than the last one must be above it.
const CLEAR: (i32, f32) = (32, 0.12);
const FADED: u8 = 128;
/// Where the rim bends by less than the first one, in pixels at a scale of 100 %, nobody can tell it
/// from what the compositor shows there. Up to the second one it fades into that.
const BENDS: (f32, f32) = (1.5, 6.0);
/// Where glass that is painted as a whole bends by less than this, it is painted as if it did not.
const LEAST_BEND: f32 = 0.05;

/// Blue, green and red from 0 to 255. The program is compiled to be small, so the compiler does not
/// make use of such registers by itself, which would take five times as long.
type Shade = __m128;

/// Where a pixel of the rim shows the blurred desktop, and how much of it.
#[derive(Clone, Copy)]
struct Place {
    cell: u32,
    /// How far it is on the way to the next cells, of 255.
    right: u8,
    below: u8,
    alpha: u8,
}

/// Where the glass does not bend: which cells the pixels of each column and of each row are between, and
/// how far they are on the way from the first one to the second one.
struct Middle {
    area: RECT,
    columns: Vec<(u32, f32)>,
    rows: Vec<(u32, f32)>,
}

/// One side of the rim.
struct Side {
    area: RECT,
    places: Vec<Place>,
}

/// The rim as it looks at a moment, without the lines around it: above and below, all across, and beside
/// them on the left and on the right. The last part is all the rest of the glass, if that is painted too.
#[derive(Clone)]
pub struct Rim {
    pub size: (u32, u32),
    pub sides: [(RECT, Vec<u8>); 5],
}

impl Rim {
    pub fn pixel(&self, x: i32, y: i32) -> Option<[u8; 4]> {
        let is_in = |area: &RECT| {
            (area.left..area.right).contains(&x) && (area.top..area.bottom).contains(&y)
        };
        let (area, data) = self.sides.iter().find(|(area, _)| is_in(area))?;
        let at = (y - area.top) * (area.right - area.left) + x - area.left;
        data[at as usize * 4..].first_chunk().copied()
    }

    /// The same for a panel of another size, until it is painted for that. Its corners stay as they
    /// are, and what is between them is repeated or left out.
    pub fn fitted(&self, size: (u32, u32)) -> Self {
        let before = [self.size.0, self.size.1].map(|length| length as i32);
        let after = [size.0, size.1].map(|length| length as i32);
        let sides = self.sides.each_ref().map(|(area, data)| {
            let from = [(area.left, area.right), (area.top, area.bottom)];
            let to = [0, 1].map(|axis| {
                let (start, end) = from[axis];
                let more = after[axis] - before[axis];
                // What is in the second half stays as far away from the end.
                let moved = |at: i32| if at * 2 > before[axis] { at + more } else { at };
                (moved(start).max(0), moved(end).max(0))
            });
            // For each place the one that was there before.
            let places = [0, 1].map(|axis| {
                let ((start, end), (first, last)) = (to[axis], from[axis]);
                let more = after[axis] - before[axis];
                let place = move |at: i32| {
                    let at = if at * 2 > after[axis] { at - more } else { at };
                    (at.clamp(first, (last - 1).max(first)) - first) as usize
                };
                (start..end).map(place).collect::<Vec<_>>()
            });
            let row = (area.right - area.left) as usize * 4;
            let mut pixels = Vec::with_capacity(places[0].len() * places[1].len() * 4);
            for y in &places[1] {
                let line = &data[y * row..(y + 1) * row];
                pixels.extend(places[0].iter().flat_map(|x| &line[x * 4..x * 4 + 4]));
            }
            let [(left, right), (top, bottom)] = to;
            let area = RECT {
                left,
                top,
                right: right.max(left),
                bottom: bottom.max(top),
            };
            (area, pixels)
        });
        Self { size, sides }
    }
}

/// Paints the rim of a panel of glass, the same as `lens` in `glass.hlsl` does. All that can be seen
/// through it is blurred, so nearly everything can be done with few large pixels.
pub struct Painter {
    size: (u32, u32),
    scale: f32,
    /// Length of the large pixels, and how many there are.
    cell: usize,
    grid: (usize, usize),
    kernel: Vec<f32>,
    saturation: f32,
    sides: [Side; 4],
    middle: Option<Middle>,
    /// For each cell the most of the rim that is above it, of 255. Nothing if the rim does not show it.
    above: Vec<Option<u8>>,
    /// What is below each cell, blurred and in stronger colors, and what it was when the rim was
    /// painted last.
    seen: Vec<Shade>,
    shown: Vec<Shade>,
    painted: Option<Rim>,
    /// Of which cells something could be found out the last time, unless some were new then. Those
    /// around them have to be looked at once more.
    found: Vec<bool>,
    spare: Vec<Shade>,
    /// How much of the desktop shows, and what the color of the glass adds to it.
    clearness: f32,
    color: Shade,
}

/// The panel on the screen, now and the last time, and what was drawn on it, which is above everything
/// else.
pub struct View<'a> {
    pub screen: &'a Pixels,
    pub before: Option<&'a Pixels>,
    pub page: &'a Pixels,
    /// Whether the rim that was painted last is on the screen for certain. Otherwise only what is seen
    /// beside it counts. That is nearly all that the rim shows, because it bends far towards the middle.
    pub has_rim: bool,
}

impl View<'_> {
    fn has_size(&self, size: (u32, u32)) -> bool {
        let fits = |pixels: &Pixels| (pixels.width, pixels.height) == size;
        fits(self.screen) && fits(self.page) && self.before.is_none_or(fits)
    }
}

fn constants(lens: &Lens, scale: f32, size: (u32, u32)) -> Constants {
    let mapping = Mapping {
        factor: scale,
        x: 0.0,
        y: 0.0,
        clip: whole(size),
        opacity: 1.0,
    };
    Constants::new(lens, &mapping)
}

impl Painter {
    pub fn new(lens: &Lens, scale: f32, size: (u32, u32)) -> Self {
        Self::with(lens, scale, size, false)
    }

    /// Paints all of the glass and not only its rim. Nothing else has to be behind it.
    pub fn of_all(lens: &Lens, scale: f32, size: (u32, u32)) -> Self {
        Self::with(lens, scale, size, true)
    }

    fn with(lens: &Lens, scale: f32, size: (u32, u32), is_whole: bool) -> Self {
        let constants = constants(lens, scale, size);
        let sigma = constants.frost_blur * constants.unit;
        let cell = ((sigma / 2.5) as usize).clamp(1, LARGEST_CELL);
        let grid = [size.0, size.1].map(|length| length.div_ceil(cell as u32) as usize);
        let sigma = sigma / cell as f32;
        let reach = (2.5 * sigma).ceil() as i32;
        let weight = |at: i32| (-0.5 * (at as f32 / sigma).powi(2)).exp();
        let total: f32 = (-reach..=reach).map(weight).sum();
        let kernel = (-reach..=reach).map(|at| weight(at) / total).collect();
        let ((width, height), columns) = ((size.0 as i32, size.1 as i32), grid[0] as u32);
        // The four quarters of the glass mirror each other, so only one of them is found out.
        let half = ((width + 1) / 2, (height + 1) / 2);
        let bends = if is_whole { LEAST_BEND } else { BENDS.0 };
        let areas = constants.rim(size, bends);
        let [above, _, beside, _] = areas;
        let quarter: Vec<([f32; 2], u8)> = (0..half.1)
            .flat_map(|y| (0..half.0).map(move |x| (x, y)))
            .map(|(x, y)| {
                if y >= above.bottom && x >= beside.right {
                    return ([0.0; 2], 0);
                }
                let (place, alpha) = constants.place([x as f32 + 0.5, y as f32 + 0.5], is_whole);
                (place, share(alpha))
            })
            .collect();
        let side = |area: RECT| {
            let rows = area.top..area.bottom;
            let pixels = rows.flat_map(|y| (area.left..area.right).map(move |x| (x, y)));
            let place = |(x, y): (i32, i32)| {
                let (is_right, is_below) = (x >= half.0, y >= half.1);
                let near = |at: i32, length: i32, is_far: bool| {
                    if is_far { length - 1 - at } else { at }
                };
                let at = near(y, height, is_below) * half.0 + near(x, width, is_right);
                let ([x, y], alpha) = quarter[at as usize];
                let x = if is_right { width as f32 - x } else { x };
                let y = if is_below { height as f32 - y } else { y };
                let ((column, right), (row, below)) = (
                    along(x, cell as f32, grid[0]),
                    along(y, cell as f32, grid[1]),
                );
                Place {
                    cell: row * columns + column,
                    right: share(right),
                    below: share(below),
                    alpha,
                }
            };
            Side {
                area,
                places: pixels.map(place).collect(),
            }
        };
        let sides = areas.map(side);
        let middle = is_whole.then(|| {
            let area = RECT {
                left: areas[2].right,
                top: areas[0].bottom,
                right: areas[3].left,
                bottom: areas[1].top,
            };
            let all = |from: i32, to: i32, count: usize| {
                let places = (from..to).map(|at| along(at as f32 + 0.5, cell as f32, count));
                places.collect::<Vec<_>>()
            };
            Middle {
                area,
                columns: all(area.left, area.right, grid[0]),
                rows: all(area.top, area.bottom, grid[1]),
            }
        });
        let mut above: Vec<Option<u8>> = vec![None; grid[0] * grid[1]];
        for place in sides.iter().flat_map(|side| &side.places) {
            if place.alpha > 0 {
                let at = place.cell as usize;
                for at in [at, at + 1, at + grid[0], at + grid[0] + 1] {
                    above[at] = Some(0);
                }
            }
        }
        for Side { area, places } in &sides {
            let row = (area.right - area.left).max(1) as usize;
            for (index, place) in places.iter().enumerate() {
                let (x, y) = (
                    area.left as usize + index % row,
                    area.top as usize + index / row,
                );
                if let Some(most) = &mut above[y / cell * grid[0] + x / cell] {
                    *most = place.alpha.max(*most);
                }
            }
        }
        for (at, above) in above.iter_mut().enumerate() {
            let middle =
                [at % grid[0], at / grid[0]].map(|place| (place as f32 + 0.5) * cell as f32);
            let (_, distance) = constants.inside(middle);
            // Beside its round corners the panel is not there.
            if above.is_some() && distance * constants.unit > -(cell as f32) {
                *above = Some(u8::MAX);
            }
        }
        let mut painter = Self {
            size,
            scale,
            cell,
            grid: (grid[0], grid[1]),
            kernel,
            saturation: constants.saturation,
            sides,
            middle,
            above,
            seen: Vec::new(),
            shown: Vec::new(),
            painted: None,
            found: Vec::new(),
            spare: Vec::new(),
            clearness: 0.0,
            color: unsafe { _mm_setzero_ps() },
        };
        painter.set_color(lens);
        painter
    }

    pub fn fits(&self, scale: f32, size: (u32, u32)) -> bool {
        (self.scale, self.size) == (scale, size)
    }

    /// Paints with another color from now on, and returns whether it is one.
    pub fn set_color(&mut self, lens: &Lens) -> bool {
        let Color { r, g, b, .. } = lens.color;
        let [r, g, b] = [r, g, b].map(|value| value * lens.tint * 255.0);
        let (color, clearness) = (unsafe { _mm_setr_ps(b, g, r, 0.0) }, 1.0 - lens.tint);
        let is_same = unsafe { _mm_movemask_ps(_mm_cmpneq_ps(color, self.color)) } == 0;
        if is_same && clearness == self.clearness {
            return false;
        }
        (self.color, self.clearness) = (color, clearness);
        true
    }

    /// Looks at what is below the panel, and returns whether the rim looks different with it than it
    /// did when it was painted last. There are as many `pixels` as the panel has.
    pub fn look(&mut self, pixels: &Pixels) -> bool {
        debug_assert_eq!((pixels.width, pixels.height), self.size);
        self.look_from(&pixels.data, pixels.width as usize * 4)
    }

    /// The same if the pixels are in a larger picture, of which each row has this many bytes. `data`
    /// begins with the first of them.
    pub fn look_from(&mut self, data: &[u8], stride: usize) -> bool {
        self.found.clear();
        self.gather(data, stride);
        self.blur();
        self.has_changed()
    }

    fn has_changed(&self) -> bool {
        if self.shown.len() != self.seen.len() {
            return true;
        }
        unsafe {
            let visible = if self.middle.is_some() { 0.5 } else { VISIBLE };
            let least = visible / self.clearness.max(0.001);
            let mut cells = self.shown.iter().zip(&self.seen);
            cells.any(|(one, other)| differs(*one, *other, least))
        }
    }

    /// The same for what is seen in the panel itself. The compositor has blurred and colored that
    /// already, so only what was drawn above it has to be taken away. Where that lets nothing through,
    /// or where `is_free` says that something else is above, it stays as it was if nothing has changed
    /// around that, and is guessed otherwise.
    pub fn look_through(&mut self, view: &View, is_free: impl Fn(RECT) -> bool) -> bool {
        debug_assert!(view.has_size(self.size));
        let (columns, rows) = self.grid;
        if self.seen.len() != columns * rows || self.clearness < 0.02 {
            return false;
        }
        unsafe {
            let (zero, one) = (_mm_setzero_ps(), _mm_set1_ps(1.0));
            let (clearness, own) = (_mm_set1_ps(self.clearness), self.color);
            let color_of = move |seen: Shade| {
                let color = _mm_add_ps(_mm_mul_ps(seen, clearness), own);
                _mm_min_ps(color, _mm_set1_ps(255.0))
            };
            // The last part counts the cells of which something is known.
            let counted = |shade: Shade| {
                let high = _mm_unpackhi_ps(shade, one);
                _mm_shuffle_ps::<0b01_00_01_00>(shade, high)
            };
            let mut found = vec![zero; columns * rows];
            let mut before = vec![zero; columns * rows];
            let mut has_changed = false;
            let last = view.before.filter(|_| self.found.len() == self.seen.len());
            self.found.resize(self.seen.len(), false);
            for (at, above) in self.above.iter().enumerate() {
                let most = if view.has_rim { FADED } else { 0 };
                let Some(above) = above.filter(|above| *above <= most) else {
                    self.found[at] = false;
                    continue;
                };
                let (left, top) = (at % columns * self.cell, at / columns * self.cell);
                let area = RECT {
                    left: left as i32,
                    top: top as i32,
                    right: (left + self.cell).min(self.size.0 as usize) as i32,
                    bottom: (top + self.cell).min(self.size.1 as usize) as i32,
                };
                // Mostly it is only the caret that has changed.
                if last.is_some_and(|last| is_same(last, view.screen, area)) {
                    if self.found[at] {
                        let known = counted(color_of(self.seen[at]));
                        (before[at], found[at]) = (known, known);
                    }
                    continue;
                }
                let rim = self.painted.as_ref().filter(|_| above > 0);
                let color = uncover(view, rim, area).filter(|_| is_free(area));
                self.found[at] = color.is_some();
                let Some((color, center)) = color else {
                    continue;
                };
                // What was found is not from the middle of the cell, and next to an edge that makes
                // more of a difference than many changes do.
                let known = color_of(self.seen[at]);
                let there = color_of(self.seen_at(at, center));
                let color = _mm_add_ps(known, _mm_sub_ps(color, there));
                let color = _mm_max_ps(_mm_min_ps(color, _mm_set1_ps(255.0)), zero);
                let is_other = differs(color, known, UNSURE);
                has_changed |= is_other;
                before[at] = counted(known);
                found[at] = counted(if is_other { color } else { known });
            }
            if !has_changed {
                return false;
            }
            self.found.clear();
            self.guess(&mut found, &mut before);
            let part = _mm_set1_ps(1.0 / self.clearness);
            for (at, seen) in self.seen.iter_mut().enumerate() {
                let (found, before) = (found[at], before[at]);
                if self.above[at].is_none() || weight(found) <= 0.0 {
                    continue;
                }
                let known = color_of(*seen);
                let change = _mm_sub_ps(found, before);
                let far = away(change);
                let far = _mm_max_ps(far, _mm_shuffle_ps::<0b11_00_00_01>(far, far));
                let far = _mm_max_ss(far, _mm_shuffle_ps::<0b11_10_01_10>(far, far));
                let is_other = smooth(4.0, 24.0, _mm_cvtss_f32(far));
                // Where it is known, this comes to the same.
                let near = _mm_add_ps(known, change);
                let other = _mm_mul_ps(_mm_sub_ps(found, near), _mm_set1_ps(is_other));
                let color = _mm_add_ps(near, other);
                // Brighter than the screen can be, or no different.
                if differs(color, known, 0.1) {
                    let light = _mm_mul_ps(_mm_sub_ps(color, own), part);
                    *seen = _mm_max_ps(light, zero);
                }
            }
        }
        self.has_changed()
    }

    /// What is known of a place in a cell. The colors go on evenly from one cell to the next, and
    /// beyond those that the rim shows as they do before them.
    unsafe fn seen_at(&self, at: usize, center: [f32; 2]) -> Shade {
        let (columns, rows) = self.grid;
        let mut color = self.seen[at];
        for (place, count, step, center) in [
            (at % columns, columns, 1, center[0]),
            (at / columns, rows, columns, center[1]),
        ] {
            let away = center / self.cell as f32 - 0.5 - place as f32;
            let is_known = |at: &usize| self.above[*at].is_some();
            let before = (place > 0).then(|| at - step).filter(is_known);
            let after = (place + 1 < count).then(|| at + step).filter(is_known);
            let (from, to) = match (before, after) {
                (Some(before), _) if away < 0.0 => (before, at),
                (_, Some(after)) => (at, after),
                (Some(before), None) => (before, at),
                (None, None) => continue,
            };
            unsafe {
                let change = _mm_sub_ps(self.seen[to], self.seen[from]);
                color = _mm_add_ps(color, _mm_mul_ps(change, _mm_set1_ps(away)));
            }
        }
        color
    }

    /// Fills the cells of which nothing is known from those around them, the nearest if possible.
    /// Behind that, the last part of every cell that has a value is 1.
    unsafe fn guess(&mut self, found: &mut [Shade], before: &mut [Shade]) {
        let is_open = |found: &[Shade]| {
            let mut cells = found.iter().zip(&self.above);
            cells.any(|(cell, above)| above.is_some() && unsafe { weight(*cell) } <= 0.0)
        };
        let known: [Vec<Shade>; 2] = [found.to_vec(), before.to_vec()];
        for reach in [2, 6, 18, 60, 200] {
            if !is_open(found) {
                return;
            }
            let mut wide = known.clone();
            for cells in &mut wide {
                unsafe { spread(cells, &mut self.spare, self.grid, reach) };
            }
            for at in 0..found.len() {
                unsafe {
                    let share = weight(wide[0][at]);
                    if weight(found[at]) <= 0.0 && share > 1e-4 {
                        let part = _mm_set1_ps(1.0 / share);
                        found[at] = _mm_mul_ps(wide[0][at], part);
                        before[at] = _mm_mul_ps(wide[1][at], part);
                    }
                }
            }
        }
    }

    /// Averages the pixels of each cell.
    fn gather(&mut self, data: &[u8], stride: usize) {
        unsafe {
            let (columns, cell) = (self.grid.0, self.cell);
            let (width, height) = (self.size.0 as usize, self.size.1 as usize);
            let row = width * 4;
            self.seen.clear();
            let mut sums = vec![_mm_setzero_si128(); columns];
            for first in (0..height).step_by(cell) {
                sums.fill(_mm_setzero_si128());
                let lines = first..(first + cell).min(height);
                for line in lines.clone() {
                    let line = &data[line * stride..][..row];
                    let (whole, last) = line.split_at((columns - 1) * cell * 4);
                    let mut from = whole.as_ptr();
                    // Two pixels in each sum, which are added up at the end. This goes through every
                    // pixel, so it is written without anything that could be called.
                    let mut column = 0;
                    while column + 1 < columns {
                        let mut sum = sums[column];
                        let mut left = cell;
                        while left >= 4 {
                            let pixels = _mm_loadu_si128(from.cast());
                            let zero = _mm_setzero_si128();
                            let one = _mm_unpacklo_epi8(pixels, zero);
                            let other = _mm_unpackhi_epi8(pixels, zero);
                            sum = _mm_add_epi16(sum, _mm_add_epi16(one, other));
                            from = from.add(16);
                            left -= 4;
                        }
                        while left > 0 {
                            sum = _mm_add_epi16(sum, widen(*from.cast()));
                            from = from.add(4);
                            left -= 1;
                        }
                        sums[column] = sum;
                        column += 1;
                    }
                    for pixel in last.as_chunks().0 {
                        sums[column] = _mm_add_epi16(sums[column], widen(*pixel));
                    }
                }
                let height = lines.len();
                // The last ones can be narrower.
                let last = width - (columns - 1) * cell;
                for (column, sum) in sums.iter().enumerate() {
                    let width = if column + 1 == columns { last } else { cell };
                    let share = _mm_set1_ps(1.0 / (width * height) as f32);
                    let zero = _mm_setzero_si128();
                    let one = _mm_unpacklo_epi16(*sum, zero);
                    let sum = _mm_add_epi32(one, _mm_unpackhi_epi16(*sum, zero));
                    self.seen.push(_mm_mul_ps(_mm_cvtepi32_ps(sum), share));
                }
            }
        }
    }

    /// Blurs what was gathered and makes its colors stronger.
    fn blur(&mut self) {
        unsafe {
            let (columns, rows) = self.grid;
            let reach = self.kernel.len() / 2;
            self.spare.clear();
            self.spare.resize(columns * rows, _mm_setzero_ps());
            // Each line with as much at both ends as is needed there. Every step goes along all of it:
            // the next sum of the same cell would have to wait for the one before.
            let mut wide = vec![_mm_setzero_ps(); columns + 2 * reach];
            let lines = self.seen.chunks_exact(columns);
            for (from, to) in lines.zip(self.spare.chunks_exact_mut(columns)) {
                wide[..reach].fill(from[0]);
                wide[reach..][..columns].copy_from_slice(from);
                wide[reach + columns..].fill(from[columns - 1]);
                for (step, weight) in self.kernel.iter().enumerate() {
                    let weight = _mm_set1_ps(*weight);
                    for (to, from) in to.iter_mut().zip(&wide[step..step + columns]) {
                        add(to, *from, weight);
                    }
                }
            }
            let [r, g, b] = GRAY.map(|value| _mm_set1_ps(value));
            let more = _mm_set1_ps(self.saturation);
            for (row, to) in self.seen.chunks_exact_mut(columns).enumerate() {
                to.fill(_mm_setzero_ps());
                for (step, weight) in self.kernel.iter().enumerate() {
                    let place = (row + step).saturating_sub(reach).min(rows - 1) * columns;
                    let weight = _mm_set1_ps(*weight);
                    for (to, from) in to.iter_mut().zip(&self.spare[place..place + columns]) {
                        add(to, *from, weight);
                    }
                }
                for cell in to {
                    let blue = _mm_mul_ps(_mm_shuffle_ps::<0b00_00_00_00>(*cell, *cell), b);
                    let green = _mm_mul_ps(_mm_shuffle_ps::<0b01_01_01_01>(*cell, *cell), g);
                    let red = _mm_mul_ps(_mm_shuffle_ps::<0b10_10_10_10>(*cell, *cell), r);
                    let gray = _mm_add_ps(_mm_add_ps(blue, green), red);
                    let strong = _mm_add_ps(gray, _mm_mul_ps(_mm_sub_ps(*cell, gray), more));
                    *cell = _mm_max_ps(strong, _mm_setzero_ps());
                }
            }
        }
    }

    /// Paints the rim above what [`look`](Self::look) has seen.
    pub fn paint(&mut self) -> Rim {
        self.paint_over(None)
    }

    /// The same in the memory of one that is not needed any more. New memory would have to be cleared by
    /// Windows each time, which takes as long as painting.
    pub fn paint_over(&mut self, spare: Option<Rim>) -> Rim {
        self.shown.clone_from(&self.seen);
        let (cells, columns) = (&self.shown, self.grid.0);
        assert_eq!(cells.len(), columns * self.grid.1);
        let (clearness, color) = (unsafe { _mm_set1_ps(self.clearness) }, self.color);
        let mut spare = spare.map_or_else(Default::default, |spare| spare.sides.map(|side| side.1));
        let paint = |side: &Side, spare: Vec<u8>| unsafe {
            let mut data = sized(spare, side.places.len() * 4);
            for (pixel, place) in data.as_chunks_mut::<4>().0.iter_mut().zip(&side.places) {
                if place.alpha == 0 {
                    *pixel = [0; 4];
                    continue;
                }
                // The places were made for this many cells.
                let at = cells.as_ptr().add(place.cell as usize);
                let next = at.add(columns);
                let right = part(place.right);
                let above = mix(*at, *at.add(1), right);
                let below = mix(*next, *next.add(1), right);
                let seen = mix(above, below, part(place.below));
                let seen = _mm_add_ps(_mm_mul_ps(seen, clearness), color);
                // This rounds, and ends at 255 before the opacity is applied.
                let mut seen = _mm_min_ps(seen, _mm_set1_ps(255.0));
                if place.alpha < 255 {
                    seen = _mm_mul_ps(seen, part(place.alpha));
                }
                let value = _mm_cvtps_epi32(seen);
                let value = _mm_packs_epi32(value, value);
                *pixel = _mm_cvtsi128_si32(_mm_packus_epi16(value, value)).to_le_bytes();
                pixel[3] = place.alpha;
            }
            (side.area, data)
        };
        let [above, below, left, right] =
            [0, 1, 2, 3].map(|side| paint(&self.sides[side], std::mem::take(&mut spare[side])));
        let middle = self.middle.as_ref();
        let rest = middle.map(|middle| {
            (middle.area, unsafe {
                self.paint_middle(middle, std::mem::take(&mut spare[4]))
            })
        });
        let rim = Rim {
            size: self.size,
            sides: [above, below, left, right, rest.unwrap_or_default()],
        };
        if middle.is_none() {
            self.painted = Some(rim.clone());
        }
        rim
    }

    /// The same where it does not bend, so that each row lies between the same two rows of cells.
    unsafe fn paint_middle(&self, middle: &Middle, spare: Vec<u8>) -> Vec<u8> {
        unsafe {
            let (cells, columns) = (&self.shown, self.grid.0);
            let (clearness, most) = (_mm_set1_ps(self.clearness), _mm_set1_ps(255.0));
            // All of it is opaque.
            let color = _mm_add_ps(self.color, _mm_setr_ps(0.0, 0.0, 0.0, 255.0));
            let last = middle.columns.iter().map(|(cell, _)| cell).max();
            assert!(last.is_none_or(|last| (*last as usize) + 1 < columns));
            let mut data = sized(spare, middle.columns.len() * middle.rows.len() * 4);
            let mut line = vec![_mm_setzero_ps(); columns];
            let rows = data.chunks_exact_mut((middle.columns.len() * 4).max(1));
            for (row, (above, below)) in rows.zip(&middle.rows) {
                let above = &cells[*above as usize * columns..][..2 * columns];
                let (above, next) = above.split_at(columns);
                let below = _mm_set1_ps(*below);
                for (to, (above, next)) in line.iter_mut().zip(above.iter().zip(next)) {
                    let seen = _mm_mul_ps(mix(*above, *next, below), clearness);
                    *to = _mm_min_ps(_mm_add_ps(seen, color), most);
                }
                let line = line.as_ptr();
                let (four, rest) = row.as_chunks_mut::<16>();
                let (places, last) = middle.columns.as_chunks::<4>();
                for (to, [a, b, c, d]) in four.iter_mut().zip(places) {
                    let one = _mm_packs_epi32(between(line, *a), between(line, *b));
                    let other = _mm_packs_epi32(between(line, *c), between(line, *d));
                    _mm_storeu_si128(to.as_mut_ptr().cast(), _mm_packus_epi16(one, other));
                }
                for (to, place) in rest.as_chunks_mut::<4>().0.iter_mut().zip(last) {
                    let value = between(line, *place);
                    let value = _mm_packs_epi32(value, value);
                    *to = _mm_cvtsi128_si32(_mm_packus_epi16(value, value)).to_le_bytes();
                }
            }
            data
        }
    }
}

/// A share of 255.
#[inline(always)]
unsafe fn part(value: u8) -> Shade {
    unsafe {
        let value = _mm_cvtepi32_ps(_mm_set1_epi32(i32::from(value)));
        _mm_mul_ps(value, _mm_set1_ps(1.0 / 255.0))
    }
}

/// Memory for so many bytes, whatever is in them.
fn sized(spare: Vec<u8>, length: usize) -> Vec<u8> {
    if spare.len() == length {
        spare
    } else {
        vec![0; length]
    }
}

/// Between two colors. Without being told, the compiler calls such small functions for every pixel.
#[inline(always)]
unsafe fn mix(from: Shade, to: Shade, much: Shade) -> Shade {
    unsafe { _mm_add_ps(from, _mm_mul_ps(_mm_sub_ps(to, from), much)) }
}

#[inline(always)]
unsafe fn add(to: &mut Shade, from: Shade, weight: Shade) {
    *to = unsafe { _mm_add_ps(*to, _mm_mul_ps(from, weight)) };
}

/// Which cell of `count` a pixel is behind, if they are this large, and how far.
#[inline(always)]
fn along(place: f32, cell: f32, count: usize) -> (u32, f32) {
    let place = (place / cell - 0.5).clamp(0.0, (count - 1) as f32 - 0.004);
    let before = place as u32;
    (before, place - before as f32)
}

/// Rounding with a function of the standard library would take most of the time.
#[inline(always)]
fn share(value: f32) -> u8 {
    (value * 255.0 + 0.5) as u8
}

/// A pixel between two cells of a line, as whole numbers.
#[inline(always)]
unsafe fn between(line: *const Shade, (cell, right): (u32, f32)) -> __m128i {
    unsafe {
        let at = line.add(cell as usize);
        _mm_cvtps_epi32(mix(*at, *at.add(1), _mm_set1_ps(right)))
    }
}

/// How far from zero these are.
unsafe fn away(values: Shade) -> Shade {
    unsafe { _mm_max_ps(values, _mm_sub_ps(_mm_setzero_ps(), values)) }
}

/// Whether any of the three colors does by at least so much. The last part is none of them.
unsafe fn differs(one: Shade, other: Shade, least: f32) -> bool {
    unsafe {
        let differs = away(_mm_sub_ps(one, other));
        _mm_movemask_ps(_mm_cmpge_ps(differs, _mm_set1_ps(least))) & 0b111 != 0
    }
}

unsafe fn weight(cell: Shade) -> f32 {
    unsafe { _mm_cvtss_f32(_mm_shuffle_ps::<0b11_11_11_11>(cell, cell)) }
}

fn is_same(one: &Pixels, other: &Pixels, area: RECT) -> bool {
    (area.top..area.bottom).all(|y| {
        let at = |x: i32| (y as usize * one.width as usize + x as usize) * 4;
        let line = at(area.left)..at(area.right);
        one.data[line.clone()] == other.data[line]
    })
}

/// The color below what was drawn in an area, unless that hides it. `rim` is there if some of it is in
/// between. The pixels are a mixture of all that, and of those that let more through more is known. Also
/// returns where the middle of those is.
fn uncover(view: &View, rim: Option<&Rim>, area: RECT) -> Option<(Shade, [f32; 2])> {
    let row = view.page.width as usize * 4;
    let (mut sum, mut total, mut count, mut center) = ([0; 3], 0, 0, [0; 2]);
    // What is blurred is nearly the same in all of them, so half of them each way are enough.
    for y in (area.top..area.bottom).step_by(2) {
        for x in (area.left..area.right).step_by(2) {
            let at = y as usize * row + x as usize * 4;
            let (shown, drawn) = (&view.screen.data[at..at + 4], &view.page.data[at..at + 4]);
            let mut clear = 255 - i32::from(drawn[3]);
            count += 1;
            if clear < CLEAR.0 {
                continue;
            }
            let mut left = [0, 1, 2].map(|part| i32::from(shown[part]) - i32::from(drawn[part]));
            if let Some(rim) = rim.and_then(|rim| rim.pixel(x, y)) {
                for part in 0..3 {
                    left[part] -= (i32::from(rim[part]) * clear + 127) / 255;
                }
                clear = (clear * (255 - i32::from(rim[3])) + 127) / 255;
            }
            for part in 0..3 {
                sum[part] += left[part] * clear;
            }
            let weight = clear * clear;
            total += weight;
            center[0] += (x - area.left) * weight;
            center[1] += (y - area.top) * weight;
        }
    }
    let is_seen = total as f32 > CLEAR.1 * (count * 255 * 255) as f32;
    is_seen.then(|| {
        let [blue, green, red] = sum.map(|part| part as f32 * 255.0 / total as f32);
        let [x, y] = center.map(|part| part as f32 / total as f32 + 0.5);
        let center = [area.left as f32 + x, area.top as f32 + y];
        (unsafe { _mm_setr_ps(blue, green, red, 0.0) }, center)
    })
}

/// Averages each cell with all of those up to `reach` away from it. Beyond the edges is nothing.
unsafe fn spread(
    cells: &mut [Shade],
    spare: &mut Vec<Shade>,
    (columns, rows): (usize, usize),
    reach: usize,
) {
    unsafe {
        let share = _mm_set1_ps(1.0 / (2 * reach + 1) as f32);
        spare.clear();
        spare.resize(cells.len(), _mm_setzero_ps());
        let line = |cells: &[Shade], to: &mut [Shade], start: usize, step: usize, length| {
            let at = |place: usize| start + place * step;
            let mut sum = _mm_setzero_ps();
            for place in 0..reach.min(length) {
                sum = _mm_add_ps(sum, cells[at(place)]);
            }
            for place in 0..length {
                if place + reach < length {
                    sum = _mm_add_ps(sum, cells[at(place + reach)]);
                }
                if place > reach {
                    sum = _mm_sub_ps(sum, cells[at(place - reach - 1)]);
                }
                to[at(place)] = _mm_mul_ps(sum, share);
            }
        };
        for row in 0..rows {
            line(cells, spare, row * columns, 1, columns);
        }
        for column in 0..columns {
            line(spare, cells, column, columns, rows);
        }
    }
}

/// The parts of a pixel in 16 bits each.
#[inline(always)]
fn widen(pixel: [u8; 4]) -> __m128i {
    unsafe {
        _mm_unpacklo_epi8(
            _mm_cvtsi32_si128(i32::from_le_bytes(pixel)),
            _mm_setzero_si128(),
        )
    }
}

/// The numbers are small, so this is as good as `hypot`, which is a call into the library of C.
#[inline(always)]
fn length(x: f32, y: f32) -> f32 {
    (x * x + y * y).sqrt()
}

#[inline(always)]
fn smooth(from: f32, to: f32, at: f32) -> f32 {
    let t = ((at - from) / (to - from)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

impl Constants {
    /// How far a pixel is from the middle of the glass, and from its edge.
    #[inline(always)]
    fn inside(&self, pixel: [f32; 2]) -> ([f32; 2], f32) {
        let local = [0, 1].map(|axis| (pixel[axis] - self.center[axis]) / self.unit);
        let corner = [0, 1].map(|axis| local[axis].abs() - self.half[axis] + self.radius);
        let distance = length(corner[0].max(0.0), corner[1].max(0.0))
            + corner[0].max(corner[1]).min(0.0)
            - self.radius;
        (local, distance)
    }

    /// How deep the bend reaches, in design units.
    fn depth(&self) -> f32 {
        self.half[0].min(self.half[1]) * self.edge_band / 0.35
    }

    /// The areas around the glass in which it bends by more than this: above, below, and beside them.
    fn rim(&self, (width, height): (u32, u32), bends: f32) -> [RECT; 4] {
        // Where `place` reaches the smallest bend, solved for the distance.
        let length = |bend: f32, most: i32| {
            let least = bends * self.css_pixel / bend.max(1e-3);
            let part = 1.0 - least.min(1.0).powf(1.0 / self.bend_curve);
            let length = (part * self.depth()).max(self.radius) * self.unit;
            (length.ceil() as i32 + 1).min(most / 2)
        };
        let (right, bottom) = (width as i32, height as i32);
        // In the corners it bends both ways.
        let most = self.radial[0].max(self.radial[1]);
        let (across, down) = (length(most, right), length(most, bottom));
        let area = |left, top, right, bottom| RECT {
            left,
            top,
            right,
            bottom,
        };
        [
            area(0, 0, right, down),
            area(0, bottom - down, right, bottom),
            area(0, down, across, bottom - down),
            area(right - across, down, right, bottom - down),
        ]
    }

    /// What a pixel shows, as `lens` in `glass.hlsl` has it for glass without any light on it.
    /// Returns which point that is, and how much of it is there. Where nobody can tell that the glass
    /// bends, there is nothing of it unless it `is_whole`.
    #[inline(always)]
    fn place(&self, pixel: [f32; 2], is_whole: bool) -> ([f32; 2], f32) {
        let (local, distance) = self.inside(pixel);
        let soft = (self.device_pixel * 0.75).max(1e-4);
        // The panel ends with its window, so only its corners are soft if nothing else is behind it.
        let mask = if is_whole {
            (0.5 - distance / self.device_pixel).clamp(0.0, 1.0)
        } else {
            1.0 - smooth(-soft, soft, distance)
        };
        let ratio = (1.0 - distance.abs() / self.depth()).clamp(0.0, 1.0);
        // Further inside it bends by nothing at all, and to find that out takes long.
        let strength = if ratio < 0.4 {
            0.0
        } else {
            ratio.powf(self.bend_curve)
        };
        let k = strength * (1.0 - smooth(-0.5 * self.css_pixel, 1.5 * self.css_pixel, distance));
        let far = length(local[0], local[1]).max(1e-4);
        let way = [0, 1].map(|axis| -local[axis] / far * self.radial[axis]);
        let place =
            [0, 1].map(|axis| self.center[axis] + (local[axis] + way[axis] * k) * self.unit);
        let bend = length(way[0], way[1]) * strength;
        let (from, to) = (BENDS.0 * self.css_pixel, BENDS.1 * self.css_pixel);
        let shown = if is_whole {
            1.0
        } else {
            smooth(from, to, bend)
        };
        (place, mask * shown)
    }

    /// The lines around the glass at a pixel, above as much of its color as `opacity` says. Outside of it
    /// is nothing but its color, and corners are cut out later.
    fn veil(&self, pixel: [f32; 2], opacity: f32) -> [u8; 4] {
        let (_, distance) = self.inside(pixel);
        let soft = (self.device_pixel * 0.75).max(1e-4);
        let mut share = 1.0 - opacity;
        let mut color = self.color.map(|value| value * opacity);
        for (line, width) in [
            (self.border, self.border_width),
            (self.outline, self.outline_width),
        ] {
            if width >= 1e-4 {
                let much = smooth(-width - soft, -width + soft, distance) * line[3];
                share *= 1.0 - much;
                color = [0, 1, 2].map(|at| color[at] * (1.0 - much) + line[at] * much);
            }
        }
        let mask = 1.0 - smooth(-soft, soft, distance);
        share *= mask;
        let [r, g, b] = [0, 1, 2].map(|at| color[at] * mask + self.color[at] * (1.0 - mask));
        [b, g, r, 1.0 - share].map(|value| (value * 255.0).round() as u8)
    }
}

/// The lines around a panel of glass, above as much of its color as `opacity` says. Its corners are not
/// round yet.
pub fn paint_veil(lens: &Lens, opacity: f32, scale: f32, size: (u32, u32)) -> Pixels {
    let constants = constants(lens, scale, size);
    let (width, height) = (size.0 as usize, size.1 as usize);
    let at = |x: usize, y: usize| constants.veil([x as f32 + 0.5, y as f32 + 0.5], opacity);
    // Further inside, all of it looks the same.
    let lines = constants.border_width.max(constants.outline_width) + 2.0 * constants.device_pixel;
    let edge = (lines.max(constants.radius) * constants.unit).ceil() as usize + 1;
    let middle = at(width / 2, height / 2);
    let mut data = middle.repeat(width * height);
    for (y, row) in data.chunks_exact_mut(width * 4).enumerate() {
        let is_edge = y < edge || y + edge >= height;
        let ends = if is_edge { width } else { edge.min(width) };
        for x in (0..ends).chain(width.saturating_sub(ends)..width) {
            row[x * 4..x * 4 + 4].copy_from_slice(&at(x, y));
        }
    }
    Pixels {
        width: size.0,
        height: size.1,
        data,
    }
}

/// What the rim should be painted for.
#[derive(Clone)]
pub struct Wish {
    pub panel: HWND,
    /// Belongs to the panel and is below it.
    pub shadow: Option<HWND>,
    pub area: RECT,
    pub lens: Lens,
    pub scale: f32,
}

// Windows can be asked about from every thread.
unsafe impl Send for Wish {}

/// What was drawn on the panel, as long as that is what the screen shows. The panel says with every
/// frame that it is not any more, and must not wait for that: the thread that looks at it has a lower
/// priority, and can be held up for long while it does.
struct Page {
    start: Instant,
    /// Since when it is shown, in microseconds from the start, or 0. No two have the same.
    since: AtomicU64,
    pixels: Mutex<Lent>,
}

/// The pixels are away while they are looked at. There is only one set of them, as they are large.
#[derive(Default)]
struct Lent {
    pixels: Option<Pixels>,
    is_away: bool,
    /// Whether the panel has something newer for them by now.
    is_awaited: bool,
}

impl Default for Page {
    fn default() -> Self {
        Self {
            start: Instant::now(),
            since: AtomicU64::new(0),
            pixels: Mutex::default(),
        }
    }
}

impl Page {
    fn forget(&self) {
        self.since.store(0, Ordering::SeqCst);
    }

    fn is_shown(&self) -> bool {
        self.since.load(Ordering::SeqCst) != 0
    }

    /// `copy` brings the pixels that were there before up to date. It is not called while they are away.
    fn show(&self, copy: impl FnOnce(&mut Pixels) -> crate::win::Result<()>) {
        let mut lent = lock(&self.pixels);
        if lent.is_away {
            lent.is_awaited = true;
            return;
        }
        self.forget();
        if copy(lent.pixels.get_or_insert_default()).is_ok() {
            let since = self.start.elapsed().as_micros() as u64;
            self.since.store(since.max(1), Ordering::SeqCst);
        }
    }

    /// Which page the screen shows for certain, if it is a known one.
    fn arrived(&self) -> Option<u64> {
        let since = self.since.load(Ordering::SeqCst);
        let time = self.start.elapsed().as_micros() as u64;
        let has_arrived = time.saturating_sub(since) > ARRIVAL.as_micros() as u64;
        (since != 0 && has_arrived).then_some(since)
    }

    /// The pixels of this page, unless it was forgotten or there is another one by now. What was on the
    /// screen before this was asked for belongs to them.
    fn borrow(&self, since: u64) -> Option<Pixels> {
        let mut lent = lock(&self.pixels);
        if self.since.load(Ordering::SeqCst) != since {
            return None;
        }
        let pixels = lent.pixels.take();
        lent.is_away = pixels.is_some();
        pixels
    }

    /// Returns whether the panel should hear that they are there again.
    fn give_back(&self, pixels: Pixels) -> bool {
        let mut lent = lock(&self.pixels);
        (lent.pixels, lent.is_away) = (Some(pixels), false);
        std::mem::take(&mut lent.is_awaited)
    }
}

#[derive(Default)]
struct State {
    wish: Option<Wish>,
    /// How often there was none any more. A rim that was begun before that is not wanted.
    stops: u64,
    /// The panel may not have got the last rim because of that.
    starts_over: bool,
    /// When it changed last, and whether something has happened after which much may look different.
    moved: Option<Instant>,
    hurries: bool,
    /// Something of this is new.
    is_new: bool,
    /// The last rim until the panel takes it, and when it did that.
    rim: Option<Rim>,
    taken: Option<Instant>,
    ends: bool,
}

#[derive(Default)]
struct Shared {
    state: Mutex<State>,
    page: Page,
    news: Condvar,
}

/// The thread that watches the desktop, as the panel sees it.
pub struct Watch {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

fn lock<T>(value: &Mutex<T>) -> MutexGuard<'_, T> {
    value.lock().unwrap_or_else(|error| error.into_inner())
}

impl Watch {
    /// `begun` has painted the rim of a panel in this area already.
    pub fn start(begun: Option<(Painter, RECT)>) -> Self {
        Self::start_with(begun, || {
            let mut camera = Camera::new();
            move |area| camera.take(area)
        })
    }

    /// `prepare` makes what takes the pictures of the screen, in the thread that does it.
    fn start_with<Take: FnMut(RECT) -> crate::win::Result<Pixels>>(
        begun: Option<(Painter, RECT)>,
        prepare: impl FnOnce() -> Take + Send + 'static,
    ) -> Self {
        let shared = Arc::new(Shared::default());
        let thread = std::thread::spawn({
            let shared = Arc::clone(&shared);
            move || watch(&shared, begun, prepare())
        });
        Self {
            shared,
            thread: Some(thread),
        }
    }

    /// Goes on with something else.
    pub fn follow(&self, wish: Wish) {
        let mut state = lock(&self.shared.state);
        (state.wish, state.moved, state.is_new) = (Some(wish), Some(Instant::now()), true);
        self.shared.news.notify_one();
    }

    /// Waits, because the panel goes away. It has to be told before the screen shows anything of that: no
    /// picture that is taken from now on is used, and no rim comes any more.
    pub fn stop(&self) {
        self.forget_page();
        let mut state = lock(&self.shared.state);
        (state.wish, state.rim) = (None, None);
        (state.starts_over, state.is_new) = (true, true);
        state.stops += 1;
        self.shared.news.notify_one();
    }

    /// Looks at once, because something is about to change.
    pub fn hurry(&self) {
        let mut state = lock(&self.shared.state);
        (state.hurries, state.is_new) = (true, true);
        self.shared.news.notify_one();
    }

    /// Something else is drawn on the panel from now on.
    pub fn forget_page(&self) {
        self.shared.page.forget();
    }

    /// Whether what is drawn on the panel is known.
    pub fn has_page(&self) -> bool {
        self.shared.page.is_shown()
    }

    /// Tells whether it is stopped at a moment, also while something else has it.
    #[cfg(test)]
    pub fn stopped(&self) -> impl Fn() -> bool + use<> {
        let shared = Arc::clone(&self.shared);
        move || !shared.page.is_shown() && lock(&shared.state).wish.is_none()
    }

    /// Tells what is drawn on the panel. It has not changed since the last frame. `copy` brings the
    /// pixels that were there before up to date. If they are still being looked at, nothing happens, and
    /// [`BELOW`] tells when it is worth another try.
    pub fn show_page(&self, copy: impl FnOnce(&mut Pixels) -> crate::win::Result<()>) {
        self.shared.page.show(copy);
    }

    /// The last rim, if there is a new one.
    pub fn next(&self) -> Option<Rim> {
        let mut state = lock(&self.shared.state);
        let rim = state.rim.take()?;
        state.taken = Some(Instant::now());
        Some(rim)
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        {
            let mut state = lock(&self.shared.state);
            (state.ends, state.is_new) = (true, true);
        }
        self.shared.news.notify_one();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn tell(panel: HWND) {
    let _ = unsafe { PostMessageW(Some(panel), BELOW, WPARAM(0), LPARAM(0)) };
}

/// The last picture of the screen that was looked at.
struct Seen {
    /// Which page was on it.
    page: u64,
    screen: Pixels,
    /// Whether the rim was on it for certain, so that nothing was left out.
    is_whole: bool,
}

fn watch(
    shared: &Shared,
    begun: Option<(Painter, RECT)>,
    mut take: impl FnMut(RECT) -> crate::win::Result<Pixels>,
) {
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
    }
    let (mut painter, mut at) = begun.unzip();
    // A picture of what is around the panel while that moves, taken without it.
    let mut around: Option<Screen> = None;
    let mut last: Option<Seen> = None;
    let mut changed = Instant::now();
    // The same for what cannot be seen in the rim, such as a video in which little happens.
    let mut stirred: Option<Instant> = None;
    let mut state = lock(&shared.state);
    loop {
        let start = Instant::now();
        if state.ends {
            return;
        }
        state.is_new = false;
        if std::mem::take(&mut state.hurries) {
            changed = start;
        }
        let Some(wish) = state.wish.clone() else {
            around = None;
            state = shared
                .news
                .wait_while(state, |state| !state.is_new)
                .unwrap_or_else(|error| error.into_inner());
            continue;
        };
        let is_moving = |state: &State| state.moved.is_some_and(|at| at.elapsed() < REST);
        let moves = is_moving(&state);
        let has_arrived = |at: Option<Instant>| at.is_none_or(|at| at.elapsed() > ARRIVAL);
        let (stops, starts_over) = (state.stops, std::mem::take(&mut state.starts_over));
        let is_rim_there = state.rim.is_none() && has_arrived(state.taken) && !starts_over;
        drop(state);

        let RECT {
            left,
            top,
            right,
            bottom,
        } = wish.area;
        let size = ((right - left).max(1) as u32, (bottom - top).max(1) as u32);
        let painter = match &mut painter {
            Some(painter) if painter.fits(wish.scale, size) => painter,
            painter => {
                at = None;
                painter.insert(Painter::new(&wish.lens, wish.scale, size))
            }
        };
        let mut is_new = painter.set_color(&wish.lens) || starts_over;
        if at != Some(wish.area) {
            let screens = screen_around(wish.area);
            if !around
                .as_ref()
                .is_some_and(|screen| screen.is_enough(wish.area, screens))
            {
                let windows: Vec<HWND> = [Some(wish.panel), wish.shadow]
                    .into_iter()
                    .flatten()
                    .collect();
                // What moves once will move on.
                around = Screen::capture_without(screens, &windows).ok();
            }
            let color = wish.lens.color;
            let around = around.get_or_insert_with(|| Screen::plain(screens, color));
            painter.look(&around.below(wish.area));
            (at, is_new, last) = (Some(wish.area), true, None);
        } else if !moves {
            around = None;
            if let Some(number) = shared.page.arrived()
                && let Ok(screen) = take(wish.area)
            {
                let before = last.as_ref().filter(|last| last.page == number);
                let is_same = before.is_some_and(|last| last.screen.data == screen.data);
                // The rim that has arrived meanwhile is a change as well, but not one of the desktop.
                let was_whole = last.as_ref().is_some_and(|last| last.is_whole);
                if before.is_some() && !is_same && was_whole {
                    stirred = Some(start);
                }
                let is_known = is_same && (was_whole || !is_rim_there);
                if !is_known && let Some(page) = shared.page.borrow(number) {
                    let view = View {
                        screen: &screen,
                        before: last
                            .as_ref()
                            .filter(|last| last.is_whole)
                            .map(|last| &last.screen),
                        page: &page,
                        has_rim: is_rim_there,
                    };
                    // The panel may have got another size since the wish was read. There is a new one then.
                    if view.has_size(size) {
                        let above = Above::new(&wish);
                        is_new |= painter.look_through(&view, |area| above.lets_see(area));
                        last = Some(Seen {
                            page: number,
                            screen,
                            is_whole: is_rim_there,
                        });
                    }
                    if shared.page.give_back(page) {
                        tell(wish.panel);
                    }
                }
            }
        }
        if is_new {
            changed = Instant::now();
            let rim = painter.paint();
            let mut state = lock(&shared.state);
            if state.stops == stops {
                state.rim = Some(rim);
                tell(wish.panel);
            }
        }

        // However often it is woken, there is nothing more to see before this.
        std::thread::sleep(MOVING.saturating_sub(start.elapsed()));
        state = lock(&shared.state);
        let stirs = stirred.is_some_and(|at| at.elapsed() < MOMENT);
        let pace = match changed.elapsed() {
            _ if is_moving(&state) => MOVING,
            time if time < MOMENT => PACES[0],
            time if time < LONG || stirs => PACES[1],
            _ => PACES[2],
        };
        let time = pace.saturating_sub(start.elapsed());
        (state, _) = shared
            .news
            .wait_timeout_while(state, time, |state| !state.is_new)
            .unwrap_or_else(|error| error.into_inner());
    }
}

/// What hides parts of the panel: other windows, and the edges of the screen.
struct Above {
    panel: RECT,
    windows: Vec<RECT>,
    screens: Vec<RECT>,
}

impl Above {
    fn new(wish: &Wish) -> Self {
        let mut windows = Vec::new();
        let mut window = wish.panel;
        unsafe {
            // Such as the words that an input method offers.
            while let Ok(above) = GetWindow(window, GW_HWNDPREV) {
                let mut area = RECT::default();
                let _ = GetWindowRect(above, &mut area);
                let common = overlap(area, wish.area);
                // What is above all of the panel lets it be seen, as the displays of games and graphics
                // cards do, or nobody sees the rim anyway.
                if !is_empty(common) && common != wish.area && is_shown(above) {
                    windows.push(area);
                }
                window = above;
            }
        }
        Self {
            panel: wish.area,
            windows,
            screens: screens_in(wish.area),
        }
    }

    /// Whether nothing is above this area of the panel.
    fn lets_see(&self, area: RECT) -> bool {
        let area = RECT {
            left: area.left + self.panel.left,
            top: area.top + self.panel.top,
            right: area.right + self.panel.left,
            bottom: area.bottom + self.panel.top,
        };
        let is_on = |screen: &RECT| overlap(area, *screen) == area;
        self.screens.iter().any(is_on)
            && self
                .windows
                .iter()
                .all(|above| is_empty(overlap(area, *above)))
    }
}

#[cfg(test)]
mod tests {
    use super::super::canvas::rect;
    use super::super::theme::Theme;
    use super::*;
    use crate::settings::{Material, Settings, Theme as Choice};
    use crate::win::with_private_clipboard;

    const SIZE: (u32, u32) = (120, 90);

    fn glass() -> Lens {
        let settings = Settings {
            material: Material::Glass,
            theme: Choice::Light,
            ..Default::default()
        };
        let whole = rect(0.0, 0.0, SIZE.0 as f32, SIZE.1 as f32);
        Theme::new(&settings).panel(whole, 0.6)
    }

    fn gray(shade: u8, (width, height): (u32, u32)) -> Pixels {
        Pixels {
            width,
            height,
            data: [shade, shade, shade, 255].repeat((width * height) as usize),
        }
    }

    #[test]
    fn only_changes_that_can_be_seen_are_painted() {
        let mut painter = Painter::new(&glass(), 1.0, SIZE);
        assert!(painter.look(&gray(100, SIZE)));
        painter.paint();
        assert!(!painter.look(&gray(100, SIZE)));
        // A step of gray is less than one behind the color of the glass.
        assert!(!painter.look(&gray(101, SIZE)));
        // Slow changes add up, because they are compared with what was painted.
        assert!(!painter.look(&gray(102, SIZE)) && painter.look(&gray(104, SIZE)));
        painter.paint();
        // So does a small thing in strong colors, but not the caret of a text.
        let mut desktop = gray(104, SIZE);
        let mut fill = |width: u32| {
            for y in 30..46 {
                for x in 40..40 + width {
                    let at = ((y * desktop.width + x) * 4) as usize;
                    desktop.data[at..at + 3].fill(0);
                }
            }
            painter.look(&desktop)
        };
        assert!(!fill(1));
        assert!(fill(16));
    }

    #[test]
    fn glass_is_as_light_at_every_scale() {
        let shade = |scale: f32| {
            let mut painter = Painter::new(&glass(), scale, SIZE);
            painter.look(&gray(255, SIZE));
            let rim = painter.paint();
            let mut pixels = rim.sides.iter().flat_map(|(_, data)| data.chunks_exact(4));
            pixels.find(|pixel| pixel[3] == 255).unwrap()[0]
        };
        for scale in [1.5, 4.0, 4.5, 6.0] {
            assert!(shade(scale).abs_diff(shade(1.0)) <= 1, "{scale}");
        }
    }

    /// The panel as the compositor shows it above `desktop`, with `page` and the rim on it. What is
    /// blurred only changes slowly, so it is taken from the cells.
    fn compose(painter: &Painter, rim: &Rim, page: &Pixels) -> Pixels {
        let (width, height) = painter.size;
        let mut data = Vec::with_capacity((width * height * 4) as usize);
        for y in 0..height as i32 {
            for x in 0..width as i32 {
                let at = |place: i32, count: usize| {
                    let place = (place as f32 + 0.5) / painter.cell as f32 - 0.5;
                    let place = place.clamp(0.0, (count - 1) as f32 - 0.004);
                    (place as usize, place.fract())
                };
                let ((column, right), (row, below)) =
                    (at(x, painter.grid.0), at(y, painter.grid.1));
                let cell = |column: usize, row: usize| -> [f32; 4] {
                    unsafe { std::mem::transmute(painter.seen[row * painter.grid.0 + column]) }
                };
                let color: [f32; 4] = unsafe { std::mem::transmute(painter.color) };
                let rim = rim.pixel(x, y).unwrap_or_default();
                let start = ((y * width as i32 + x) * 4) as usize;
                let page = &page.data[start..start + 4];
                for channel in 0..3 {
                    let mix = |a: f32, b: f32, much: f32| a + (b - a) * much;
                    let across = |row| {
                        mix(
                            cell(column, row)[channel],
                            cell(column + 1, row)[channel],
                            right,
                        )
                    };
                    let seen = mix(across(row), across(row + 1), below);
                    let mut shown = (seen * painter.clearness + color[channel])
                        .clamp(0.0, 255.0)
                        .round();
                    for over in [&rim[..], page] {
                        let left = 1.0 - f32::from(over[3]) / 255.0;
                        shown = (f32::from(over[channel]) + shown * left).round();
                    }
                    data.push(shown as u8);
                }
                data.push(255);
            }
        }
        Pixels {
            width,
            height,
            data,
        }
    }

    /// Rows with text on them, and a picture that hides what is below it.
    fn page((width, height): (u32, u32)) -> Pixels {
        let color = |x: u32, y: u32| {
            let is_row = y % 80 > 8 && x > 12 && x < width - 12;
            let is_text = is_row && (x / 3 + y / 4).is_multiple_of(3) && y % 80 < 40;
            match (y / 80, x % 4) {
                (2, _) if is_row => [40, 90, 140, 255],
                (_, 0) if is_text => [120, 120, 120, 120],
                _ if is_text => [245, 245, 245, 255],
                _ if is_row => [18, 18, 18, 18],
                _ => [0; 4],
            }
        };
        let places = (0..height).flat_map(|y| (0..width).map(move |x| (x, y)));
        Pixels {
            width,
            height,
            data: places.flat_map(|(x, y)| color(x, y)).collect(),
        }
    }

    /// Bright above, dark in the middle, and colorful below.
    fn scenery(size: (u32, u32), shift: u32) -> Pixels {
        let color = |x: u32, y: u32| match (y + shift) / 200 % 3 {
            0 => [240, 240, 240, 255],
            1 => [40, 30, 30, 255],
            _ if (x + shift) % 200 < 100 => [200, 120, 30, 255],
            _ => [60, 180, 220, 255],
        };
        let places = (0..size.1).flat_map(|y| (0..size.0).map(move |x| (x, y)));
        Pixels {
            width: size.0,
            height: size.1,
            data: places.flat_map(|(x, y)| color(x, y)).collect(),
        }
    }

    /// The average and the largest difference.
    fn difference(one: &Rim, other: &Rim) -> (f32, u8) {
        let (mut sum, mut count, mut most) = (0, 0, 0);
        for ((_, one), (_, other)) in one.sides.iter().zip(&other.sides) {
            for (a, b) in one.iter().zip(other) {
                (sum, count) = (sum + u64::from(a.abs_diff(*b)), count + 1);
                most = most.max(a.abs_diff(*b));
            }
        }
        (sum as f32 / count as f32, most)
    }

    #[test]
    fn what_is_below_is_found_out_from_what_the_panel_lets_through() {
        let size = (380, 560);
        for scale in [1.0, 1.5] {
            let page = page(size);
            let whole = rect(0.0, 0.0, size.0 as f32 / scale, size.1 as f32 / scale);
            let lens = Lens {
                area: whole,
                tint: 0.4,
                ..glass()
            };
            let mut real = Painter::new(&lens, scale, size);
            real.look(&scenery(size, 0));
            let mut painter = Painter::new(&lens, scale, size);
            painter.look(&scenery(size, 0));
            let mut rim = painter.paint();
            // Without a change it stays exactly the same, whatever is drawn above it.
            let screen = compose(&real, &rim, &page);
            let view = View {
                screen: &screen,
                before: None,
                page: &page,
                has_rim: true,
            };
            assert!(!painter.look_through(&view, |_| true));

            // Something else is below now.
            real.look(&scenery(size, 70));
            let expected = real.paint();
            println!("{scale}: {:?} before", difference(&rim, &expected));
            assert!(difference(&rim, &expected).0 > 8.0);
            let mut last = None;
            for _ in 0..5 {
                let screen = compose(&real, &rim, &page);
                let view = View {
                    screen: &screen,
                    before: last.as_ref(),
                    page: &page,
                    has_rim: true,
                };
                painter.look_through(&view, |_| true);
                rim = painter.paint();
                last = Some(screen);
            }
            let (average, most) = difference(&rim, &expected);
            println!("{scale}: {average} {most}");
            assert!(average < 2.0, "{scale}: {average} {most}");
            // It comes to rest.
            let screen = compose(&real, &rim, &page);
            let view = View {
                screen: &screen,
                before: None,
                page: &page,
                has_rim: true,
            };
            assert!(!painter.look_through(&view, |_| true));
            // What is hidden by another window does not count.
            assert!(!painter.look_through(
                &View {
                    screen: &gray(255, size),
                    before: None,
                    page: &page,
                    has_rim: true,
                },
                |_| false
            ));
        }
    }

    #[test]
    fn a_panel_is_only_seen_through_with_a_page_of_its_size() {
        let (screen, narrow, high) = (gray(0, SIZE), gray(0, (119, 90)), gray(0, (120, 91)));
        let fits = |before, page| {
            let view = View {
                screen: &screen,
                before,
                page,
                has_rim: true,
            };
            view.has_size(SIZE)
        };
        assert!(fits(None, &screen) && fits(Some(&screen), &screen));
        assert!(!fits(None, &narrow) && !fits(None, &high));
        assert!(!fits(Some(&narrow), &screen));
    }

    #[test]
    fn a_rim_keeps_its_corners_when_the_panel_gets_another_size() {
        let mut painter = Painter::new(&glass(), 1.0, (380, 560));
        painter.look(&gray(200, (380, 560)));
        let rim = painter.paint();
        for size in [(380, 560), (500, 400), (381, 700), (320, 560)] {
            let fitted = rim.fitted(size);
            let mut painter = Painter::new(&glass(), 1.0, size);
            painter.look(&gray(200, size));
            let new = painter.paint();
            assert_eq!(fitted.size, size);
            for ((area, one), (other_area, other)) in fitted.sides.iter().zip(&new.sides) {
                assert_eq!(area, other_area);
                if is_empty(*area) {
                    continue;
                }
                assert_eq!(one.len(), other.len());
                let row = (area.right - area.left) as usize * 4;
                // The first and the last pixels of the first and the last rows.
                for at in [0, row - 80, one.len() - row, one.len() - 80] {
                    let (one, other) = (&one[at..at + 80], &other[at..at + 80]);
                    let most = one.iter().zip(other).map(|(a, b)| a.abs_diff(*b)).max();
                    assert!(most.unwrap() <= 12, "{size:?} {at}: {most:?}");
                }
            }
        }
    }

    /// The rim that comes within this time.
    fn wait_for(watch: &Watch, milliseconds: u64) -> Option<Rim> {
        let start = Instant::now();
        while start.elapsed() < Duration::from_millis(milliseconds) {
            if let Some(rim) = watch.next() {
                return Some(rim);
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        None
    }

    #[test]
    fn a_screen_without_the_panel_says_nothing_about_its_rim() {
        const SIZE: (u32, u32) = (380, 560);
        let area = whole(SIZE);
        let lens = Lens {
            area: rect(0.0, 0.0, SIZE.0 as f32, SIZE.1 as f32),
            ..glass()
        };
        let mut painter = Painter::new(&lens, 1.0, SIZE);
        painter.look(&gray(200, SIZE));
        painter.paint();
        // What the screen shows, how many pictures of it were begun, and what holds them up.
        let shade = Arc::new(AtomicU64::new(200));
        let begun = Arc::new(AtomicU64::new(0));
        let gate = Arc::new(Mutex::new(()));
        let watch = Watch::start_with(Some((painter, area)), {
            let (shade, begun, gate) = (shade.clone(), begun.clone(), gate.clone());
            move || {
                move |_| {
                    let shade = shade.load(Ordering::SeqCst) as u8;
                    begun.fetch_add(1, Ordering::SeqCst);
                    drop(lock(&gate));
                    Ok(gray(shade, SIZE))
                }
            }
        });
        let follow = || {
            watch.follow(Wish {
                panel: HWND::default(),
                shadow: None,
                area,
                lens,
                scale: 1.0,
            });
        };
        let show_page = || {
            watch.show_page(|pixels| {
                // Nothing is drawn on it.
                pixels.data = vec![0; (SIZE.0 * SIZE.1 * 4) as usize];
                (pixels.width, pixels.height) = SIZE;
                Ok(())
            });
        };
        follow();
        assert!(wait_for(&watch, 300).is_none());
        assert_eq!(begun.load(Ordering::SeqCst), 0, "its page is not known");
        show_page();
        let before = wait_for(&watch, 5000).unwrap();

        // The panel is hidden while a picture is taken, which shows only a bright desktop.
        let hold = lock(&gate);
        let pictures = begun.load(Ordering::SeqCst);
        shade.store(255, Ordering::SeqCst);
        let start = Instant::now();
        while begun.load(Ordering::SeqCst) == pictures {
            assert!(start.elapsed() < Duration::from_secs(5));
            std::thread::sleep(Duration::from_millis(1));
        }
        watch.stop();
        drop(hold);
        assert!(wait_for(&watch, 400).is_none());

        // It comes back with the rim that it had, and is only looked at once its page is known.
        follow();
        let after = wait_for(&watch, 5000).unwrap();
        assert_eq!(difference(&before, &after).1, 0);
        let pictures = begun.load(Ordering::SeqCst);
        assert!(wait_for(&watch, 300).is_none());
        assert_eq!(begun.load(Ordering::SeqCst), pictures);
        show_page();
        let bright = wait_for(&watch, 5000).unwrap();
        assert!(difference(&before, &bright).0 > 8.0);

        // One that the panel has not taken yet is dropped as well.
        shade.store(40, Ordering::SeqCst);
        let start = Instant::now();
        while lock(&watch.shared.state).rim.is_none() {
            assert!(start.elapsed() < Duration::from_secs(5));
            std::thread::sleep(Duration::from_millis(1));
        }
        watch.stop();
        assert!(watch.next().is_none() && watch.stopped()());

        // So is one that is still being painted.
        follow();
        while lock(&watch.shared.state).is_new {
            std::thread::yield_now();
        }
        watch.stop();
        assert!(wait_for(&watch, 300).is_none());
    }

    #[test]
    fn the_panel_does_not_wait_while_its_page_is_looked_at() {
        let page = Page::default();
        let draw = |shade: u8| {
            move |pixels: &mut Pixels| {
                if pixels.data.is_empty() {
                    *pixels = gray(0, SIZE);
                }
                pixels.data[0] = shade;
                Ok(())
            }
        };
        let arrive = || {
            std::thread::sleep(ARRIVAL + Duration::from_millis(2));
            page.arrived().unwrap()
        };
        page.show(draw(1));
        assert!(page.is_shown() && page.arrived().is_none());
        let first = arrive();
        let pixels = page.borrow(first).unwrap();
        let place = pixels.data.as_ptr();

        // Each of these would wait for ever if they were locked.
        page.forget();
        page.show(|_| panic!("they are away"));
        assert!(!page.is_shown());
        assert!(page.give_back(pixels), "the panel has something newer");
        page.show(draw(2));
        let second = arrive();
        // It is the same memory, and a page that is gone is not mixed up with the one after it.
        assert!(page.borrow(first).is_none());
        let pixels = page.borrow(second).unwrap();
        assert_eq!((pixels.data[0], pixels.data.as_ptr()), (2, place));
        assert!(!page.give_back(pixels));
        page.forget();
        assert!(page.borrow(second).is_none() && page.arrived().is_none());
    }

    /// It takes pictures of the real screen, but keeps none of them.
    #[test]
    #[ignore]
    fn the_desktop_is_followed_until_that_ends() {
        with_private_clipboard(|window| {
            let watch = Watch::start(None);
            let wait = |time: u64| {
                let start = Instant::now();
                while start.elapsed() < Duration::from_millis(time) {
                    if let Some(rim) = watch.next() {
                        println!("a rim after {:.1?}", start.elapsed());
                        return Some(rim);
                    }
                    std::thread::sleep(Duration::from_millis(1));
                }
                None
            };
            for (left, top) in [(300, 200), (700, 300), (-20, 0), (301, 200)] {
                let area = RECT {
                    left,
                    top,
                    right: left + SIZE.0 as i32,
                    bottom: top + SIZE.1 as i32,
                };
                watch.follow(Wish {
                    panel: window,
                    shadow: None,
                    area,
                    lens: glass(),
                    scale: 1.0,
                });
                assert!(wait(5000).is_some_and(|rim| rim.size == SIZE));
            }
            watch.stop();
            assert!(wait(400).is_none());
            let start = Instant::now();
            drop(watch);
            assert!(start.elapsed() < Duration::from_millis(500));
        });
    }

    /// The compositor shows a change at once, so the rim must not wait until its last one has arrived.
    #[test]
    fn the_rim_follows_a_change_before_the_last_one_is_on_the_screen() {
        const SIZE: (u32, u32) = (380, 560);
        let page = page(SIZE);
        let lens = Lens {
            area: rect(0.0, 0.0, SIZE.0 as f32, SIZE.1 as f32),
            tint: 0.4,
            ..glass()
        };
        let mut real = Painter::new(&lens, 1.0, SIZE);
        real.look(&gray(200, SIZE));
        let mut painter = Painter::new(&lens, 1.0, SIZE);
        painter.look(&gray(200, SIZE));
        let first = painter.paint();
        let screen = Arc::new(Mutex::new(compose(&real, &first, &page)));
        let watch = Watch::start_with(Some((painter, whole(SIZE))), {
            let screen = Arc::clone(&screen);
            move || move |_| Ok(lock(&screen).clone())
        });
        watch.follow(Wish {
            panel: HWND::default(),
            shadow: None,
            area: whole(SIZE),
            lens,
            scale: 1.0,
        });
        watch.show_page(|pixels| {
            pixels.clone_from(&page);
            Ok(())
        });
        // The panel takes none of them, so the screen goes on showing the first one.
        for shade in [20, 240, 90] {
            real.look(&gray(shade, SIZE));
            let expected = real.paint();
            *lock(&screen) = compose(&real, &first, &page);
            let start = Instant::now();
            let follows = |rim: &Rim| difference(rim, &expected).0 < 1.0;
            while !lock(&watch.shared.state).rim.as_ref().is_some_and(follows) {
                assert!(start.elapsed() < Duration::from_secs(5), "{shade}");
                std::thread::sleep(Duration::from_millis(1));
            }
        }
    }
}
