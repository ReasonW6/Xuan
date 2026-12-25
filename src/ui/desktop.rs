//! What is on the screen around the panel when it is made of glass: a picture of what lies below
//! it, and the shadow it throws.

use std::sync::mpsc::{Receiver, Sender, channel};

use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::DwmFlush;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::w;

use super::canvas::{Color, paint_shadow};
use super::glass::{Desktop, is_empty, overlap};
use super::{LOADED, screens_in};
use crate::image::Pixels;
use crate::win::Result;

/// How much around the panel can be seen in it, because it is blurred.
const AROUND: u32 = 64;

/// A picture of a screen, or of a part of it.
#[derive(Clone)]
pub struct Screen {
    /// Where it is on the desktop.
    area: RECT,
    pixels: Pixels,
}

/// Screens of different heights leave places in a picture of all of them that are on none. They are
/// black at first, and get the color of the nearest pixel that is on a screen.
fn fill_gaps(pixels: &mut Pixels, area: RECT, screens: &[RECT]) {
    let parts: Vec<RECT> = screens
        .iter()
        .map(|screen| overlap(*screen, area))
        .filter(|part| !is_empty(*part))
        .collect();
    if parts.is_empty() {
        return;
    }
    let nearest = |x: i32, y: i32| {
        let places = parts.iter().map(|part| {
            let place = (
                x.clamp(part.left, part.right - 1),
                y.clamp(part.top, part.bottom - 1),
            );
            ((place.0 - x).pow(2) + (place.1 - y).pow(2), place)
        });
        places.min().map_or((x, y), |(_, place)| place)
    };
    let columns = area.right - area.left;
    let at = |x: i32, y: i32| (((y - area.top) * columns + x - area.left) * 4) as usize;
    for y in area.top..area.bottom {
        let mut x = area.left;
        while x < area.right {
            let is_here = |part: &&RECT| y >= part.top && y < part.bottom && x < part.right;
            // On to the end of the screen that this is on, or through the gap before the next one.
            let on = parts.iter().filter(is_here).find(|part| x >= part.left);
            if let Some(part) = on {
                x = part.right;
                continue;
            }
            let next = parts.iter().filter(is_here).map(|part| part.left).min();
            for x in x..next.unwrap_or(area.right) {
                let from = nearest(x, y);
                let from = at(from.0, from.1);
                pixels.data.copy_within(from..from + 4, at(x, y));
            }
            x = next.unwrap_or(area.right);
        }
    }
}

impl Screen {
    pub fn new(area: RECT, pixels: Pixels) -> Self {
        Self { area, pixels }
    }

    /// What is seen in a panel at `panel`.
    pub fn seen_in(panel: RECT) -> RECT {
        let margin = AROUND as i32;
        RECT {
            left: panel.left - margin,
            top: panel.top - margin,
            right: panel.right + margin,
            bottom: panel.bottom + margin,
        }
    }

    /// Only what is needed for a panel at `panel`, which takes much less time than all of `screen`.
    pub fn capture_below(panel: RECT, screen: RECT, windows: &[HWND]) -> Result<Self> {
        Self::capture_without(overlap(Self::seen_in(panel), screen), windows)
    }

    fn capture(area: RECT) -> Result<Self> {
        let (width, height) = (area.right - area.left, area.bottom - area.top);
        let header = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                // From top to bottom.
                biHeight: -height,
                biPlanes: 1,
                biBitCount: 32,
                ..Default::default()
            },
            ..Default::default()
        };
        unsafe {
            let screen = GetDC(None);
            let memory = CreateCompatibleDC(Some(screen));
            let mut bits = std::ptr::null_mut();
            let section = CreateDIBSection(None, &header, DIB_RGB_COLORS, &mut bits, None, 0);
            let copied = section.and_then(|section| {
                let before = SelectObject(memory, section.into());
                let result = BitBlt(
                    memory,
                    0,
                    0,
                    width,
                    height,
                    Some(screen),
                    area.left,
                    area.top,
                    SRCCOPY,
                );
                let _ = GdiFlush();
                let length = width as usize * height as usize * 4;
                let data =
                    result.map(|()| std::slice::from_raw_parts(bits.cast::<u8>(), length).to_vec());
                SelectObject(memory, before);
                let _ = DeleteObject(section.into());
                data
            });
            let _ = DeleteDC(memory);
            ReleaseDC(None, screen);
            let mut pixels = Pixels {
                width: width as u32,
                height: height as u32,
                data: copied?,
            };
            fill_gaps(&mut pixels, area, &screens_in(area));
            Ok(Self { area, pixels })
        }
    }

    /// The same without `windows`, which are on it but do not disappear from the screen.
    fn capture_without(area: RECT, windows: &[HWND]) -> Result<Self> {
        // A panel whose screen was turned off can be on none.
        if is_empty(area) {
            return Err("屏幕上没有面板的位置".into());
        }
        let show = |affinity| {
            for window in windows {
                let _ = unsafe { SetWindowDisplayAffinity(*window, affinity) };
            }
        };
        show(WDA_EXCLUDEFROMCAPTURE);
        if !windows.is_empty() {
            // It takes effect with the next picture that Windows puts together.
            let _ = unsafe { DwmFlush() };
        }
        let result = Self::capture(area);
        show(WDA_NONE);
        result
    }

    /// Nothing but a color, if there is no picture.
    pub fn plain(area: RECT, color: Color) -> Self {
        let channel = |value: f32| (value * 255.0) as u8;
        Self {
            area,
            pixels: Pixels {
                width: 1,
                height: 1,
                data: vec![channel(color.b), channel(color.g), channel(color.r), 255],
            },
        }
    }

    /// Whether this is enough for a panel at `panel`, which is on `screen`.
    pub fn is_enough(&self, panel: RECT, screen: RECT) -> bool {
        let seen = overlap(Self::seen_in(panel), screen);
        is_empty(seen) || overlap(seen, self.area) == seen
    }

    pub fn area(&self) -> RECT {
        self.area
    }

    /// The part below a panel at `area`. Beyond the edges of the screen they continue.
    pub fn below(&self, area: RECT) -> Desktop {
        let seen = Self::seen_in(area);
        let (width, height) = (
            (seen.right - seen.left) as usize,
            (seen.bottom - seen.top) as usize,
        );
        let (columns, rows) = (self.pixels.width as i32, self.pixels.height as i32);
        let left = seen.left - self.area.left;
        let top = seen.top - self.area.top;
        let mut data = Vec::with_capacity(width * height * 4);
        // How many pixels are before the picture, in it and behind it.
        let before = (-left).clamp(0, width as i32) as usize;
        let start = left.clamp(0, columns - 1) as usize;
        let inside = ((left + width as i32).clamp(0, columns) as usize)
            .saturating_sub(start)
            .min(width - before);
        for row in 0..height as i32 {
            let row = (top + row).clamp(0, rows - 1) as usize * columns as usize * 4;
            let line = &self.pixels.data[row..row + columns as usize * 4];
            let end = data.len() + width * 4;
            for _ in 0..before {
                data.extend_from_slice(&line[..4]);
            }
            data.extend_from_slice(&line[start * 4..(start + inside) * 4]);
            while data.len() < end {
                data.extend_from_slice(&line[line.len() - 4..]);
            }
        }
        Desktop {
            pixels: Pixels {
                width: width as u32,
                height: height as u32,
                data,
            },
            margin: AROUND,
        }
    }
}

/// Takes pictures of the screen while the panel goes on, because that takes longer than a frame.
pub struct Camera {
    sender: Sender<Result<Screen>>,
    pictures: Receiver<Result<Screen>>,
    is_busy: bool,
}

impl Camera {
    pub fn new() -> Self {
        let (sender, pictures) = channel();
        Self {
            sender,
            pictures,
            is_busy: false,
        }
    }

    pub fn is_busy(&self) -> bool {
        self.is_busy
    }

    /// Begins with a picture without `windows`, the first of which hears about it when it is done.
    pub fn take(&mut self, area: RECT, windows: &[HWND]) {
        self.is_busy = true;
        let sender = self.sender.clone();
        let windows: Vec<_> = windows.iter().map(|window| window.0 as isize).collect();
        std::thread::spawn(move || {
            let windows: Vec<_> = windows
                .iter()
                .map(|window| HWND(*window as *mut _))
                .collect();
            let _ = sender.send(Screen::capture_without(area, &windows));
            let _ = unsafe { PostMessageW(windows.first().copied(), LOADED, WPARAM(0), LPARAM(0)) };
        });
    }

    pub fn next(&mut self) -> Option<Result<Screen>> {
        let picture = self.pictures.try_recv().ok()?;
        self.is_busy = false;
        Some(picture)
    }
}

/// What a shadow looks like; if one of these changes it is painted anew.
#[derive(Clone, Copy, PartialEq)]
struct Look {
    size: (i32, i32),
    scale: f32,
    radius: f32,
    dark: bool,
}

/// How large the panel is when it begins to open, compared to its size.
pub const SMALLEST: f32 = 0.94;

/// How far the shadow reaches around the panel at a scale of 100 %.
const REACH: f32 = 72.0;

/// The shadow of the panel. Windows only draws one around windows with its own corners, and in the
/// window of the panel it would catch clicks, so it is in a window of its own.
pub struct Shadow {
    pub window: HWND,
    memory: HDC,
    section: HBITMAP,
    look: Option<Look>,
    /// Where it is and how opaque, as Windows knows it.
    shown: Option<(RECT, u8)>,
}

impl Shadow {
    pub fn new() -> Result<Self> {
        unsafe {
            let instance = GetModuleHandleW(None)?;
            let class = WNDCLASSW {
                lpfnWndProc: Some(window_proc),
                hInstance: instance.into(),
                lpszClassName: w!("XuanShadow"),
                ..Default::default()
            };
            RegisterClassW(&class);
            let window = CreateWindowExW(
                WS_EX_LAYERED
                    | WS_EX_TRANSPARENT
                    | WS_EX_TOPMOST
                    | WS_EX_TOOLWINDOW
                    | WS_EX_NOACTIVATE,
                w!("XuanShadow"),
                None,
                WS_POPUP,
                0,
                0,
                0,
                0,
                None,
                None,
                Some(instance.into()),
                None,
            )?;
            Ok(Self {
                window,
                memory: CreateCompatibleDC(None),
                section: HBITMAP::default(),
                look: None,
                shown: None,
            })
        }
    }

    /// Puts it below `panel`, which covers `area` and has corners with this radius in pixels.
    pub fn place(
        &mut self,
        panel: HWND,
        area: RECT,
        (radius, scale): (f32, f32),
        dark: bool,
        opacity: f32,
    ) -> Result<()> {
        let opacity = (opacity.clamp(0.0, 1.0) * 255.0) as u8;
        let look = Look {
            size: (area.right - area.left, area.bottom - area.top),
            scale,
            radius,
            dark,
        };
        let is_painted = self.look == Some(look);
        if is_painted && self.shown == Some((area, opacity)) {
            return Ok(());
        }
        let reach = (REACH * scale).ceil() as i32;
        let size = SIZE {
            cx: look.size.0 + 2 * reach,
            cy: look.size.1 + 2 * reach,
        };
        unsafe {
            if !is_painted {
                self.paint(look, size, reach)?;
            }
            let position = POINT {
                x: area.left - reach,
                y: area.top - reach,
            };
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                SourceConstantAlpha: opacity,
                AlphaFormat: AC_SRC_ALPHA as u8,
                ..Default::default()
            };
            UpdateLayeredWindow(
                self.window,
                None,
                Some(&position),
                Some(&size),
                Some(self.memory),
                Some(&POINT::default()),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            )?;
            if self.shown.is_none() {
                let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW;
                SetWindowPos(self.window, Some(panel), 0, 0, 0, 0, flags)?;
            }
        }
        self.shown = Some((area, opacity));
        Ok(())
    }

    /// Puts it below the panel again when something has come between them.
    pub fn follow(&mut self) {
        self.shown = None;
    }

    unsafe fn paint(&mut self, look: Look, size: SIZE, reach: i32) -> Result<()> {
        unsafe {
            let header = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: size.cx,
                    biHeight: -size.cy,
                    biPlanes: 1,
                    biBitCount: 32,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits = std::ptr::null_mut();
            let section = CreateDIBSection(None, &header, DIB_RGB_COLORS, &mut bits, None, 0)?;
            SelectObject(self.memory, section.into());
            let _ = DeleteObject(self.section.into());
            self.section = section;
            let length = size.cx as usize * size.cy as usize * 4;
            let pixels = std::slice::from_raw_parts_mut(bits.cast::<u8>(), length);
            paint(pixels, look, size.cx as usize, reach);
            self.look = Some(look);
            Ok(())
        }
    }
}

impl Drop for Shadow {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.window);
            let _ = DeleteDC(self.memory);
            let _ = DeleteObject(self.section.into());
        }
    }
}

/// The corner of one of the shadows, painted with only as many pixels as its blur needs.
struct Layer {
    corner: Pixels,
    margin: f32,
    fineness: f32,
    down: f32,
    strength: f32,
}

impl Layer {
    fn new(radius: f32, scale: f32, (blur, down, strength): (f32, f32, f32)) -> Self {
        let fineness = scale.min(5.0 / blur);
        let (corner, margin, _) = paint_shadow(radius, blur, fineness);
        Self {
            corner,
            margin,
            fineness,
            down,
            strength,
        }
    }

    /// How dark it is this far inside of the edges, at a scale of 100 %.
    fn at(&self, x: f32, y: f32) -> f32 {
        if x < -self.margin || y < -self.margin {
            return 0.0;
        }
        let last = self.corner.width as usize - 1;
        let place = |inside: f32| {
            let at = (inside + self.margin) * self.fineness - 0.5;
            let at = at.clamp(0.0, last as f32);
            (at as usize, at.fract())
        };
        let ((column, right), (row, below)) = (place(x), place(y));
        let alpha = |column: usize, row: usize| {
            let at = row.min(last) * (last + 1) + column.min(last);
            f32::from(self.corner.data[at * 4 + 3])
        };
        let across = |row: usize| {
            let (left, next) = (alpha(column, row), alpha(column + 1, row));
            left + (next - left) * right
        };
        let (above, next) = (across(row), across(row + 1));
        (above + (next - above) * below) / 255.0 * self.strength
    }
}

/// How far the shadow goes on below the edges of a panel of this size. The panel is a little smaller
/// while it opens and closes, and there must be no gap around it then.
fn below_edges((width, height): (i32, i32)) -> f32 {
    (width.max(height) as f32 * (1.0 - SMALLEST) / 2.0).ceil() + 2.0
}

/// Two shadows, a wide one and one close to the edge, and nothing below the middle of the panel.
fn paint(pixels: &mut [u8], look: Look, columns: usize, reach: i32) {
    let layers = if look.dark {
        [(46.0, 16.0, 0.5), (8.0, 2.0, 0.26)]
    } else {
        [(46.0, 16.0, 0.26), (9.0, 2.0, 0.12)]
    };
    let round = look.radius / look.scale;
    let layers = layers.map(|layer| Layer::new(round, look.scale, layer));
    let (width, height) = look.size;
    let half = (width as f32 / 2.0, height as f32 / 2.0);
    let under = below_edges(look.size);
    let alpha = |x: i32, y: i32| {
        let across = (x as f32 + 0.5 - half.0).abs() - half.0 + look.radius;
        let down = (y as f32 + 0.5 - half.1).abs() - half.1 + look.radius;
        let distance =
            across.max(0.0).hypot(down.max(0.0)) + across.max(down).min(0.0) - look.radius;
        let shown = (distance + under + 0.5).clamp(0.0, 1.0);
        if shown == 0.0 {
            return 0;
        }
        // The other corners are mirrored.
        let inside = |at: f32, length: i32| (at + 0.5).min(length as f32 - at - 0.5) / look.scale;
        let clear: f32 = layers
            .iter()
            .map(|layer| {
                let y = y as f32 - (layer.down * look.scale).round();
                1.0 - layer.at(inside(x as f32, width), inside(y, height))
            })
            .product();
        ((1.0 - clear) * shown * 255.0).round() as u8
    };
    // This far inside, nothing changes any more along an edge.
    let flat = (46.0 * look.scale + look.radius)
        .max(look.radius + under)
        .ceil() as i32
        + 2;
    let lowest = (16.0 * look.scale).ceil() as i32;
    let (first, last) = (flat + lowest, height - flat);
    let ends = (reach + flat).min((columns as i32 + 1) / 2) as usize;
    let mut before: Option<usize> = None;
    for row in 0..pixels.len() / (columns * 4) {
        let start = row * columns * 4;
        let y = row as i32 - reach;
        let is_same = y > first && y < last;
        if let Some(before) = before.filter(|_| is_same) {
            pixels.copy_within(before..before + columns * 4, start);
            continue;
        }
        let line = &mut pixels[start..start + columns * 4];
        for column in 0..ends {
            let alpha = alpha(column as i32 - reach, y);
            line[column * 4 + 3] = alpha;
            line[(columns - 1 - column) * 4 + 3] = alpha;
        }
        if ends < columns - ends {
            let alpha = alpha(ends as i32 - reach, y);
            for column in ends..columns - ends {
                line[column * 4 + 3] = alpha;
            }
        }
        before = is_same.then_some(start);
    }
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
    use super::*;

    fn area(left: i32, top: i32, width: i32, height: i32) -> RECT {
        RECT {
            left,
            top,
            right: left + width,
            bottom: top + height,
        }
    }

    #[test]
    fn the_desktop_below_the_panel_continues_beyond_the_screen() {
        let (width, height) = (400, 300);
        let data = (0..height)
            .flat_map(|y| (0..width).flat_map(move |x| [(x / 2) as u8, (y / 2) as u8, 0, 255]))
            .collect();
        let pixels = Pixels {
            width: width as u32,
            height: height as u32,
            data,
        };
        let screen = Screen::new(area(1000, 0, width, height), pixels);
        let margin = AROUND as i32;
        for (left, top) in [(1100, 100), (1000, 0), (1350, 260), (900, -40), (3000, 900)] {
            let below = screen.below(area(left, top, 80, 60));
            let columns = 80 + 2 * margin;
            assert_eq!(below.pixels.width as i32, columns);
            assert_eq!(
                below.pixels.data.len() as i32,
                columns * (60 + 2 * margin) * 4
            );
            for (x, y) in [
                (0, 0),
                (40, 30),
                (margin + 79, margin + 59),
                (columns - 1, 10),
            ] {
                let at = ((y * columns + x) * 4) as usize;
                let expected = (
                    (left - margin + x - 1000).clamp(0, width - 1) / 2,
                    (top - margin + y).clamp(0, height - 1) / 2,
                );
                let found = (
                    below.pixels.data[at] as i32,
                    below.pixels.data[at + 1] as i32,
                );
                assert_eq!(found, expected, "{left} {top} {x} {y}");
            }
        }
    }

    #[test]
    fn there_is_no_picture_of_nothing() {
        for nothing in [
            area(436, 0, 508, -276),
            area(0, 0, 0, 10),
            area(9, 9, -4, -4),
        ] {
            assert!(Screen::capture_without(nothing, &[]).is_err());
        }
        // The panel is above its screen, which is gone.
        let (panel, screen) = (area(500, -900, 380, 560), area(0, 0, 2560, 1440));
        assert!(Screen::capture_below(panel, screen, &[]).is_err());
    }

    #[test]
    fn places_on_no_screen_look_like_the_nearest_one() {
        // A high screen, a low one beside it, and one to the right of a gap.
        let screens = [area(0, 0, 4, 6), area(4, 1, 3, 2), area(8, 0, 2, 6)];
        let whole = area(0, 0, 10, 6);
        let is_on = |x: i32, y: i32| {
            screens
                .iter()
                .any(|s| x >= s.left && x < s.right && y >= s.top && y < s.bottom)
        };
        let places = || (0..6).flat_map(|y| (0..10).map(move |x| (x, y)));
        let color = |x: i32, y: i32| [x as u8 + 1, y as u8 + 1, 7, 255];
        let data = places().flat_map(|(x, y)| if is_on(x, y) { color(x, y) } else { [0; 4] });
        let mut pixels = Pixels {
            width: 10,
            height: 6,
            data: data.collect(),
        };
        fill_gaps(&mut pixels, whole, &screens);
        let at = |x: i32, y: i32| {
            let at = ((y * 10 + x) * 4) as usize;
            [0, 1, 2, 3].map(|channel| pixels.data[at + channel])
        };
        for (x, y) in places() {
            if is_on(x, y) {
                assert_eq!(at(x, y), color(x, y));
            }
        }
        assert_eq!(at(5, 0), color(5, 1));
        assert_eq!(at(5, 3), color(5, 2));
        assert_eq!(at(4, 5), color(3, 5));
        assert_eq!(at(7, 5), color(8, 5));
    }

    #[test]
    fn a_picture_is_enough_until_the_panel_moves_away_from_it() {
        let screen = area(0, 0, 1920, 1080);
        let panel = area(500, 300, 380, 560);
        let part = overlap(Screen::seen_in(panel), screen);
        let pixels = Pixels {
            width: 1,
            height: 1,
            data: vec![0; 4],
        };
        let picture = Screen::new(part, pixels);
        assert!(picture.is_enough(panel, screen));
        assert!(!picture.is_enough(area(501, 300, 380, 560), screen));
        assert!(!picture.is_enough(area(500, 300, 380, 561), screen));
        // Beyond the edges of the screen is nothing to see.
        let corner = area(-20, -30, 380, 560);
        let picture = Screen {
            area: overlap(Screen::seen_in(corner), screen),
            ..picture
        };
        assert!(picture.is_enough(corner, screen));
        // Another screen needs another picture.
        assert!(!picture.is_enough(corner, area(-1920, 0, 1920, 1080)));
    }

    #[test]
    fn the_shadow_begins_below_the_edges_of_the_panel_and_ends_before_its_window_does() {
        for scale in [1.0, 1.5] {
            let look = Look {
                size: (300, 400),
                scale,
                radius: 26.0 * scale,
                dark: true,
            };
            let reach = (REACH * scale).ceil() as i32;
            let columns = 300 + 2 * reach as usize;
            let rows = 400 + 2 * reach as usize;
            let mut pixels = vec![0; columns * rows * 4];
            paint(&mut pixels, look, columns, reach);
            let alpha = |x: i32, y: i32| {
                let (x, y) = ((x + reach) as usize, (y + reach) as usize);
                pixels[(y * columns + x) * 4 + 3]
            };
            assert_eq!(alpha(150, 200), 0);
            // No gap shows around a panel that is still a little smaller.
            let gap = (400.0 * (1.0 - SMALLEST) / 2.0) as i32;
            for inside in 0..=gap {
                assert!(alpha(150, 399 - inside) > 40 && alpha(inside, 200) > 30);
            }
            assert_eq!((alpha(150, 380), alpha(20, 200)), (0, 0));
            assert!(alpha(150, 402) > 60, "{}", alpha(150, 402));
            assert!(alpha(1, 398) > 30);
            // Both sides are the same, and nothing changes along the edges.
            for y in [-10, 0, 200, 390, 410] {
                for x in -reach..150 {
                    assert_eq!(alpha(x, y), alpha(299 - x, y));
                }
            }
            for x in [-20, -3, 0, 5] {
                assert_eq!(alpha(x, 180), alpha(x, 220));
            }
            for x in 0..columns as i32 {
                assert!(alpha(x - reach, rows as i32 - reach - 1) <= 4);
                assert!(alpha(x - reach, -reach) <= 1);
            }
        }
    }
}
