//! Follows what lies below a panel of glass while it changes.
//!
//! A thread of its own takes the pictures and paints the panel from them, so that the panel only has
//! to show the result. How it does that and what it costs is in docs/adr/0004.

use std::arch::x86_64::*;
use std::cell::RefCell;
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::DwmFlush;
use windows::Win32::Graphics::Gdi::HRGN;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::Magnification::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{BOOL, w};

use super::BELOW;
use super::desktop::Screen;
use super::glass::{Constants, Desktop, Lens, Mapping, is_empty, overlap, whole};
use crate::image::Pixels;
use crate::win::Result;

/// From one picture to the next while something changes, while nothing did for a moment, and while
/// nothing did for long. What is blurred does not look smoother with more of them.
const PACES: [Duration; 3] = [
    Duration::from_millis(33),
    Duration::from_millis(100),
    Duration::from_millis(250),
];
/// How long nothing has to change for the slower ones.
const MOMENT: Duration = Duration::from_secs(1);
const LONG: Duration = Duration::from_secs(5);
/// When glass that lies on the panel should look exactly right again.
const REST: Duration = Duration::from_millis(150);
/// The sum of a cell with more pixels than 16 times 16 would not fit into 16 bits.
const LARGEST_CELL: usize = 16;
/// Changes of less than this, of 255, cannot be seen.
const VISIBLE: f32 = 1.2;

/// Blue, green and red from 0 to 255. The program is compiled to be small, so the compiler does not
/// make use of such registers by itself, which would take five times as long.
type Shade = __m128;

/// Where a pixel of the panel shows the blurred desktop, and how much of it.
#[derive(Clone, Copy)]
struct Place {
    cell: u32,
    /// How far it is on the way to the next cells, of 255.
    right: u8,
    below: u8,
    /// Of 65535.
    share: u16,
    color: [u8; 4],
}

/// Paints the panel as a piece of glass, the same as `lens` in `glass.hlsl` does. All that can be
/// seen through it is blurred, so nearly everything can be done with few large pixels, and a single
/// thread needs much less time for that than software that runs shaders.
pub struct Painter {
    size: (u32, u32),
    /// Length of the large pixels, and how many there are.
    cell: usize,
    grid: (usize, usize),
    margin: u32,
    kernel: Vec<f32>,
    saturation: f32,
    places: Vec<Place>,
    /// What was painted last.
    shown: Vec<Shade>,
    next: Vec<Shade>,
    spare: Vec<Shade>,
    /// The most of the desktop that shows anywhere.
    clearness: f32,
}

impl Painter {
    pub fn new(lens: &Lens, scale: f32, size: (u32, u32), margin: u32) -> Self {
        let mapping = Mapping {
            factor: scale,
            x: 0.0,
            y: 0.0,
            clip: whole(size),
            opacity: 1.0,
        };
        let constants = Constants::new(lens, &mapping);
        let sigma = constants.frost_blur * constants.unit;
        let cell = ((sigma / 2.5) as usize).clamp(1, LARGEST_CELL);
        let length = |length: u32| (length + 2 * margin).div_ceil(cell as u32) as usize;
        let grid = (length(size.0), length(size.1));
        let sigma = sigma / cell as f32;
        let reach = (2.5 * sigma).ceil() as i32;
        let weight = |at: i32| (-0.5 * (at as f32 / sigma).powi(2)).exp();
        let total: f32 = (-reach..=reach).map(weight).sum();
        let kernel = (-reach..=reach).map(|at| weight(at) / total).collect();
        let mut places = Vec::with_capacity(size.0 as usize * size.1 as usize);
        for y in 0..size.1 {
            for x in 0..size.0 {
                let pixel = [x as f32 + 0.5, y as f32 + 0.5];
                places.push(constants.place(pixel, |[x, y]| {
                    let at = |place: f32, count: usize| {
                        let place = (place + margin as f32) / cell as f32 - 0.5;
                        let place = place.clamp(0.0, (count - 1) as f32 - 0.004);
                        (place as usize, (place.fract() * 255.0).round() as u8)
                    };
                    let ((column, right), (row, below)) = (at(x, grid.0), at(y, grid.1));
                    ((row * grid.0 + column) as u32, right, below)
                }));
            }
        }
        Self {
            size,
            cell,
            grid,
            margin,
            kernel,
            saturation: constants.saturation,
            places,
            shown: Vec::new(),
            next: Vec::new(),
            spare: Vec::new(),
            clearness: 1.0 - constants.tint,
        }
    }

    /// Looks at `desktop`, and returns whether the panel looks different with it than it did when it
    /// was painted last.
    pub fn look(&mut self, desktop: &Desktop) -> bool {
        unsafe {
            debug_assert_eq!(desktop.margin, self.margin);
            self.gather(&desktop.pixels);
            self.blur();
            if self.shown.len() != self.next.len() {
                return true;
            }
            let least = _mm_set1_ps(VISIBLE / self.clearness.max(0.001));
            self.shown.iter().zip(&self.next).any(|(one, other)| {
                let differs = _mm_sub_ps(*one, *other);
                let differs = _mm_max_ps(differs, _mm_sub_ps(_mm_setzero_ps(), differs));
                _mm_movemask_ps(_mm_cmpge_ps(differs, least)) != 0
            })
        }
    }

    /// Averages the pixels of each cell.
    fn gather(&mut self, pixels: &Pixels) {
        unsafe {
            let columns = self.grid.0;
            let row = pixels.width as usize * 4;
            self.next.clear();
            let mut sums = vec![_mm_setzero_si128(); columns];
            for lines in pixels.data.chunks(row * self.cell) {
                sums.fill(_mm_setzero_si128());
                for line in lines.chunks_exact(row) {
                    for (sum, part) in sums.iter_mut().zip(line.chunks(4 * self.cell)) {
                        for pixel in part.as_chunks().0 {
                            *sum = _mm_add_epi16(*sum, widen(*pixel));
                        }
                    }
                }
                let height = lines.len() / row;
                // The last ones can be narrower.
                let last = pixels.width as usize - (columns - 1) * self.cell;
                for (column, sum) in sums.iter().enumerate() {
                    let width = if column + 1 == columns {
                        last
                    } else {
                        self.cell
                    };
                    let share = _mm_set1_ps(1.0 / (width * height) as f32);
                    let sum = _mm_unpacklo_epi16(*sum, _mm_setzero_si128());
                    self.next.push(_mm_mul_ps(_mm_cvtepi32_ps(sum), share));
                }
            }
        }
    }

    /// Blurs `next` and makes its colors stronger.
    fn blur(&mut self) {
        unsafe {
            let (columns, rows) = self.grid;
            let reach = self.kernel.len() / 2;
            let add = |to: &mut Shade, from: Shade, weight: f32| {
                *to = _mm_add_ps(*to, _mm_mul_ps(from, _mm_set1_ps(weight)));
            };
            self.spare.clear();
            self.spare.resize(columns * rows, _mm_setzero_ps());
            let lines = self.next.chunks_exact(columns);
            for (from, to) in lines.zip(self.spare.chunks_exact_mut(columns)) {
                for (at, to) in to.iter_mut().enumerate() {
                    for (step, weight) in self.kernel.iter().enumerate() {
                        let place = (at + step).saturating_sub(reach).min(columns - 1);
                        add(to, from[place], *weight);
                    }
                }
            }
            let [b, g, r, more] =
                [0.0722, 0.7152, 0.2126, self.saturation].map(|value| _mm_set1_ps(value));
            for (row, to) in self.next.chunks_exact_mut(columns).enumerate() {
                to.fill(_mm_setzero_ps());
                for (step, weight) in self.kernel.iter().enumerate() {
                    let place = (row + step).saturating_sub(reach).min(rows - 1) * columns;
                    for (to, from) in to.iter_mut().zip(&self.spare[place..place + columns]) {
                        add(to, *from, *weight);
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

    /// Paints the panel above what [`look`](Self::look) has seen.
    pub fn paint(&mut self) -> Pixels {
        unsafe {
            std::mem::swap(&mut self.shown, &mut self.next);
            let (cells, columns) = (&self.shown, self.grid.0);
            let part = |value: f32, of: f32| _mm_set1_ps(value * (1.0 / of));
            let mix = |from: Shade, to: Shade, much: Shade| {
                _mm_add_ps(from, _mm_mul_ps(_mm_sub_ps(to, from), much))
            };
            let mut data = vec![0; self.places.len() * 4];
            for (pixel, place) in data.as_chunks_mut::<4>().0.iter_mut().zip(&self.places) {
                let at = place.cell as usize;
                let (above, below) = (&cells[at..at + 2], &cells[at + columns..at + columns + 2]);
                let right = part(place.right.into(), 255.0);
                let above = mix(above[0], above[1], right);
                let below = mix(below[0], below[1], right);
                let seen = mix(above, below, part(place.below.into(), 255.0));
                let color = _mm_unpacklo_epi16(widen(place.color), _mm_setzero_si128());
                let seen = _mm_mul_ps(seen, part(place.share.into(), 65535.0));
                // This rounds, and ends at 0 and 255.
                let value = _mm_cvtps_epi32(_mm_add_ps(seen, _mm_cvtepi32_ps(color)));
                let value = _mm_packs_epi32(value, value);
                *pixel = _mm_cvtsi128_si32(_mm_packus_epi16(value, value)).to_le_bytes();
                pixel[3] = 255;
            }
            Pixels {
                width: self.size.0,
                height: self.size.1,
                data,
            }
        }
    }
}

/// The parts of a pixel in 16 bits each.
fn widen(pixel: [u8; 4]) -> __m128i {
    unsafe {
        _mm_unpacklo_epi8(
            _mm_cvtsi32_si128(i32::from_le_bytes(pixel)),
            _mm_setzero_si128(),
        )
    }
}

impl Constants {
    /// What a pixel shows, as `lens` in `glass.hlsl` has it for glass without any light on it.
    /// `find` tells where a point is in the blurred picture.
    fn place(&self, pixel: [f32; 2], find: impl Fn([f32; 2]) -> (u32, u8, u8)) -> Place {
        let smooth = |from: f32, to: f32, at: f32| {
            let t = ((at - from) / (to - from)).clamp(0.0, 1.0);
            t * t * (3.0 - 2.0 * t)
        };
        let local = [0, 1].map(|axis| (pixel[axis] - self.center[axis]) / self.unit);
        let corner = [0, 1].map(|axis| local[axis].abs() - self.half[axis] + self.radius);
        let distance = corner[0].max(0.0).hypot(corner[1].max(0.0))
            + corner[0].max(corner[1]).min(0.0)
            - self.radius;
        let soft = (self.device_pixel * 0.75).max(1e-4);
        let mask = 1.0 - smooth(-soft, soft, distance);
        let least = self.half[0].min(self.half[1]);
        let ratio = 1.0 - distance.abs() / (least * self.edge_band / 0.35);
        let k = ratio.clamp(0.0, 1.0).powf(self.bend_curve)
            * (1.0 - smooth(-0.5 * self.css_pixel, 1.5 * self.css_pixel, distance));
        let far = local[0].hypot(local[1]).max(1e-4);
        let (cell, right, below) = find([0, 1].map(|axis| {
            let bend = -local[axis] / far * k * self.radial[axis];
            self.center[axis] + (local[axis] + bend) * self.unit
        }));
        let mut share = 1.0 - self.tint;
        let mut color = self.color.map(|value| value * self.tint);
        let mut cover = |with: [f32; 3], much: f32| {
            share *= 1.0 - much;
            color = [0, 1, 2].map(|at| color[at] * (1.0 - much) + with[at] * much);
        };
        for (line, width) in [
            (self.border, self.border_width),
            (self.outline, self.outline_width),
        ] {
            if width >= 1e-4 {
                let much = smooth(-width - soft, -width + soft, distance) * line[3];
                cover([line[0], line[1], line[2]], much);
            }
        }
        // Outside of it is nothing but its color, and corners are cut out later.
        cover(self.color, 1.0 - mask);
        let [r, g, b] = color.map(|value| (value * 255.0).round() as u8);
        Place {
            cell,
            right,
            below,
            share: (share * 65535.0).round() as u16,
            color: [b, g, r, 0],
        }
    }
}

/// What the panel should be painted for.
#[derive(Clone)]
pub struct Wish {
    /// Comes back with each picture.
    pub ticket: u64,
    pub panel: HWND,
    /// Belongs to the panel and is below it.
    pub shadow: Option<HWND>,
    /// Where the panel is, and the screen that it is on.
    pub area: RECT,
    pub screen: RECT,
    pub lens: Lens,
    pub scale: f32,
}

// Windows can be asked about from every thread.
unsafe impl Send for Wish {}

/// The panel above what was below it just now.
pub struct Picture {
    pub ticket: u64,
    pub screen: Screen,
    pub panel: Pixels,
}

#[derive(Default)]
struct State {
    wish: Option<Wish>,
    /// The last one, until the panel takes it.
    picture: Option<Picture>,
    /// Nothing has changed since then for a while.
    rests: bool,
    /// The thread, once it can be woken.
    thread: u32,
    ends: bool,
    has_failed: bool,
}

/// The thread that watches the desktop, as the panel sees it.
pub struct Watch {
    state: Arc<Mutex<State>>,
    thread: Option<JoinHandle<()>>,
}

fn lock(state: &Mutex<State>) -> MutexGuard<'_, State> {
    state.lock().unwrap_or_else(|error| error.into_inner())
}

impl Watch {
    /// With several screens, Windows can crash the process that asks for pictures in this way.
    pub fn is_possible() -> bool {
        unsafe { GetSystemMetrics(SM_CMONITORS) == 1 }
    }

    pub fn start() -> Self {
        let state = Arc::new(Mutex::new(State::default()));
        let shared = Arc::clone(&state);
        let thread = std::thread::spawn(move || {
            if watch(&shared).is_err() {
                lock(&shared).has_failed = true;
            }
        });
        Self {
            state,
            thread: Some(thread),
        }
    }

    /// Goes on with something else, or waits.
    pub fn follow(&self, wish: Option<Wish>) {
        let mut state = lock(&self.state);
        state.wish = wish;
        (state.picture, state.rests) = (None, false);
        wake(&state);
    }

    pub fn has_failed(&self) -> bool {
        lock(&self.state).has_failed
    }

    /// The last picture, and whether nothing has changed since then.
    pub fn next(&self) -> (Option<Picture>, bool) {
        let mut state = lock(&self.state);
        (state.picture.take(), std::mem::take(&mut state.rests))
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        {
            let mut state = lock(&self.state);
            state.ends = true;
            wake(&state);
        }
        // Its windows have to be gone before the process ends.
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// A thread that has not begun to wait yet looks at its wish before it does.
fn wake(state: &State) {
    if state.thread != 0 {
        let _ = unsafe { PostThreadMessageW(state.thread, WM_NULL, WPARAM(0), LPARAM(0)) };
    }
}

/// Waits until it is woken or the time is over. Windows expects answers from every thread that has
/// windows.
fn wait(time: Option<Duration>) {
    let time = time.map_or(INFINITE, |time| time.as_millis() as u32);
    unsafe {
        MsgWaitForMultipleObjectsEx(None, time, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
        let mut message = MSG::default();
        while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
            DispatchMessageW(&message);
        }
    }
}

fn watch(shared: &Mutex<State>) -> Result<()> {
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
        // From now on there is a queue for messages.
        let _ = PeekMessageW(&mut MSG::default(), None, 0, 0, PM_NOREMOVE);
        lock(shared).thread = GetCurrentThreadId();
    }
    let mut glass: Option<Magnifier> = None;
    let mut painter: Option<(u64, Painter)> = None;
    let (mut changed, mut rests) = (Instant::now(), true);
    loop {
        let start = Instant::now();
        let wish = {
            let state = lock(shared);
            if state.ends {
                return Ok(());
            }
            state.wish.clone()
        };
        let Some(wish) = wish else {
            wait(None);
            continue;
        };
        // The panel hears later of another screen.
        if !Watch::is_possible() {
            glass = None;
            wait(Some(LONG));
            continue;
        }
        let around = overlap(Screen::seen_in(wish.area), wish.screen);
        if is_empty(around) {
            wait(None);
            continue;
        }
        let size = (around.right - around.left, around.bottom - around.top);
        if glass.as_ref().is_none_or(|glass| glass.size != size) {
            // Another size would need a new one: this one crashes if its window changes.
            drop(glass.take());
            glass = Some(Magnifier::new(size)?);
        }
        let Some(magnifier) = &mut glass else {
            unreachable!("made above");
        };
        let is_new = painter
            .as_ref()
            .is_none_or(|(ticket, _)| *ticket != wish.ticket);
        let before = (!is_new).then_some(());
        let hidden = hidden_for(&wish, around);
        let taken = magnifier.look(around, &hidden)?;
        if taken || before.is_none() {
            let screen = magnifier.screen();
            let desktop = screen.below(wish.area);
            let (_, painter) = match &mut painter {
                Some(painter) if !is_new => painter,
                painter => {
                    let RECT {
                        left,
                        top,
                        right,
                        bottom,
                    } = wish.area;
                    let size = ((right - left) as u32, (bottom - top) as u32);
                    let new = Painter::new(&wish.lens, wish.scale, size, desktop.margin);
                    painter.insert((wish.ticket, new))
                }
            };
            if painter.look(&desktop) {
                let picture = Picture {
                    ticket: wish.ticket,
                    panel: painter.paint(),
                    screen,
                };
                (changed, rests) = (Instant::now(), false);
                let mut state = lock(shared);
                // Meanwhile the panel may be somewhere else.
                if state
                    .wish
                    .as_ref()
                    .is_some_and(|now| now.ticket == wish.ticket)
                {
                    state.picture = Some(picture);
                    tell(wish.panel);
                }
            }
        }
        if !rests && changed.elapsed() > REST {
            rests = true;
            lock(shared).rests = true;
            tell(wish.panel);
        }
        let pace = match changed.elapsed() {
            time if time < MOMENT => PACES[0],
            time if time < LONG => PACES[1],
            _ => PACES[2],
        };
        wait(Some(pace.saturating_sub(start.elapsed())));
    }
}

fn tell(panel: HWND) {
    let _ = unsafe { PostMessageW(Some(panel), BELOW, WPARAM(0), LPARAM(0)) };
}

/// The panel with its shadow and what is above them, such as the words that an input method offers.
fn hidden_for(wish: &Wish, around: RECT) -> Vec<HWND> {
    let mut windows: Vec<HWND> = [Some(wish.panel), wish.shadow]
        .into_iter()
        .flatten()
        .collect();
    let mut window = wish.panel;
    unsafe {
        while let Ok(above) = GetWindow(window, GW_HWNDPREV) {
            let mut area = RECT::default();
            let is_seen = IsWindowVisible(above).as_bool()
                && GetWindowRect(above, &mut area).is_ok()
                && !is_empty(overlap(area, around));
            if is_seen {
                windows.push(above);
            }
            window = above;
        }
    }
    windows
}

thread_local! {
    /// What Windows passed on last.
    static TAKEN: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

/// Takes pictures of the screen without certain windows, which stay visible to everything else that
/// takes pictures. The magnifier of Windows can do that, and this one is never shown.
struct Magnifier {
    host: HWND,
    window: HWND,
    size: (i32, i32),
    area: RECT,
    hidden: Vec<HWND>,
    /// The last picture.
    pixels: Vec<u8>,
}

impl Magnifier {
    fn new(size: (i32, i32)) -> Result<Self> {
        unsafe {
            MagInitialize().ok()?;
            let mut made = Self {
                host: HWND::default(),
                window: HWND::default(),
                size,
                area: RECT::default(),
                hidden: Vec::new(),
                pixels: Vec::new(),
            };
            let instance = Some(GetModuleHandleW(None)?.into());
            let class = WNDCLASSW {
                lpfnWndProc: Some(window_proc),
                hInstance: GetModuleHandleW(None)?.into(),
                lpszClassName: w!("XuanMagnifier"),
                ..Default::default()
            };
            RegisterClassW(&class);
            let style = WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT;
            let class = w!("XuanMagnifier");
            made.host = CreateWindowExW(
                style, class, None, WS_POPUP, 0, 0, size.0, size.1, None, None, instance, None,
            )?;
            made.window = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("Magnifier"),
                None,
                WS_CHILD | WS_VISIBLE,
                0,
                0,
                size.0,
                size.1,
                Some(made.host),
                None,
                instance,
                None,
            )?;
            MagSetImageScalingCallback(made.window, Some(take)).ok()?;
            Ok(made)
        }
    }

    /// Takes a picture, and returns whether it is another one than before.
    fn look(&mut self, area: RECT, hidden: &[HWND]) -> Result<bool> {
        let is_same = self.area == area && self.hidden == hidden;
        unsafe {
            if self.hidden != hidden {
                self.hidden = hidden.to_vec();
                let (count, windows) = (self.hidden.len() as i32, self.hidden.as_mut_ptr());
                MagSetWindowFilterList(self.window, MW_FILTERMODE_EXCLUDE, count, windows).ok()?;
            }
            if !is_same {
                // It takes effect with the next picture that Windows puts together. Until then
                // there may still be the one before.
                self.area = area;
                MagSetWindowSource(self.window, area).ok()?;
                let _ = DwmFlush();
            }
            TAKEN.with_borrow_mut(Vec::clear);
            MagSetWindowSource(self.window, area).ok()?;
        }
        TAKEN.with_borrow_mut(|taken| {
            if taken.len() != self.size.0 as usize * self.size.1 as usize * 4 {
                return Err("无法截取屏幕".into());
            }
            let is_new = *taken != self.pixels;
            std::mem::swap(taken, &mut self.pixels);
            Ok(is_new)
        })
    }

    fn screen(&self) -> Screen {
        let pixels = Pixels {
            width: self.size.0 as u32,
            height: self.size.1 as u32,
            data: self.pixels.clone(),
        };
        Screen::new(self.area, pixels)
    }
}

impl Drop for Magnifier {
    fn drop(&mut self) {
        unsafe {
            if !self.host.is_invalid() {
                let _ = DestroyWindow(self.host);
            }
            let _ = MagUninitialize();
        }
    }
}

/// Called by Windows with the picture, while it is asked for.
unsafe extern "system" fn take(
    _: HWND,
    source: *mut std::ffi::c_void,
    header: MAGIMAGEHEADER,
    _: *mut std::ffi::c_void,
    _: MAGIMAGEHEADER,
    _: RECT,
    _: RECT,
    _: HRGN,
) -> BOOL {
    let (row, stride) = (header.width as usize * 4, header.stride as usize);
    if source.is_null() || stride < row || header.cbSize < stride * header.height as usize {
        return false.into();
    }
    TAKEN.with_borrow_mut(|taken| {
        taken.clear();
        let start = unsafe { source.cast::<u8>().add(header.offset as usize) };
        for line in 0..header.height as usize {
            let line = unsafe { std::slice::from_raw_parts(start.add(line * stride), row) };
            taken.extend_from_slice(line);
        }
    });
    true.into()
}

extern "system" fn window_proc(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe { DefWindowProcW(window, message, wparam, lparam) }
}

#[cfg(test)]
mod tests {
    use super::super::canvas::rect;
    use super::super::theme::Theme;
    use super::*;
    use crate::settings::{Material, Settings, Theme as Choice};
    use crate::win::with_private_clipboard;

    const SIZE: (u32, u32) = (120, 90);
    const MARGIN: u32 = 64;

    fn glass() -> Lens {
        let settings = Settings {
            material: Material::Glass,
            theme: Choice::Light,
            ..Default::default()
        };
        let whole = rect(0.0, 0.0, SIZE.0 as f32, SIZE.1 as f32);
        Theme::new(&settings).panel(whole, 0.6)
    }

    fn gray(shade: u8) -> Desktop {
        let (width, height) = (SIZE.0 + 2 * MARGIN, SIZE.1 + 2 * MARGIN);
        Desktop {
            pixels: Pixels {
                width,
                height,
                data: [shade, shade, shade, 255].repeat((width * height) as usize),
            },
            margin: MARGIN,
        }
    }

    #[test]
    fn only_changes_that_can_be_seen_are_painted() {
        let mut painter = Painter::new(&glass(), 1.0, SIZE, MARGIN);
        assert!(painter.look(&gray(100)));
        painter.paint();
        assert!(!painter.look(&gray(100)));
        // A step of gray is less than one behind the color of the glass.
        assert!(!painter.look(&gray(101)));
        // Slow changes add up, because they are compared with what was painted.
        assert!(!painter.look(&gray(102)) && painter.look(&gray(104)));
        painter.paint();
        // So does a small thing in strong colors, but not the caret of a text.
        let mut desktop = gray(104);
        let mut fill = |width: u32| {
            for y in 90..106 {
                for x in 100..100 + width {
                    let at = ((y * desktop.pixels.width + x) * 4) as usize;
                    desktop.pixels.data[at..at + 3].fill(0);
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
            let mut painter = Painter::new(&glass(), scale, SIZE, MARGIN);
            painter.look(&gray(255));
            let panel = painter.paint();
            let middle = (SIZE.1 / 2 * SIZE.0 + SIZE.0 / 2) as usize * 4;
            panel.data[middle]
        };
        for scale in [1.5, 4.0, 4.5, 6.0] {
            assert!(shade(scale).abs_diff(shade(1.0)) <= 1, "{scale}");
        }
    }

    /// It takes pictures of the real screen, but keeps none of them.
    #[test]
    #[ignore]
    fn the_desktop_is_followed_until_that_ends() {
        with_private_clipboard(|window| {
            let screen = unsafe {
                RECT {
                    right: GetSystemMetrics(SM_CXSCREEN),
                    bottom: GetSystemMetrics(SM_CYSCREEN),
                    ..Default::default()
                }
            };
            let watch = Watch::start();
            // At a corner less can be seen, which needs another magnifier.
            for (ticket, left, top) in [(1, 300, 200), (2, 700, 300), (3, 0, 0), (4, 301, 200)] {
                let area = RECT {
                    left,
                    top,
                    right: left + SIZE.0 as i32,
                    bottom: top + SIZE.1 as i32,
                };
                watch.follow(Some(Wish {
                    ticket,
                    panel: window,
                    shadow: None,
                    area,
                    screen,
                    lens: glass(),
                    scale: 1.0,
                }));
                let start = Instant::now();
                let picture = loop {
                    assert!(start.elapsed() < Duration::from_secs(5) && !watch.has_failed());
                    if let (Some(picture), _) = watch.next() {
                        break picture;
                    }
                    std::thread::sleep(Duration::from_millis(1));
                };
                println!("picture {ticket} after {:.1?}", start.elapsed());
                assert_eq!(picture.ticket, ticket);
                assert_eq!((picture.panel.width, picture.panel.height), SIZE);
                assert!(picture.screen.is_enough(area, screen));
            }
            watch.follow(None);
            std::thread::sleep(Duration::from_millis(50));
            assert!(watch.next().0.is_none());
            let start = Instant::now();
            drop(watch);
            assert!(start.elapsed() < Duration::from_millis(500));
        });
    }
}
