//! What is on the screen around the panel when it is made of glass: a picture of what lies below
//! it, and the shadow it throws.

use std::sync::mpsc::{Receiver, Sender, channel};

use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::DwmFlush;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::w;

use super::LOADED;
use super::canvas::{Color, paint_shadow};
use super::glass::{Desktop, is_empty, overlap};
use crate::image::Pixels;
use crate::win::Result;

/// How much around the panel can be seen in it, because it is blurred.
const AROUND: u32 = 64;

/// A picture of a screen, or of a part of it.
pub struct Screen {
    /// Where it is on the desktop.
    area: RECT,
    pixels: Pixels,
}

/// What is seen in a panel at `panel`.
fn seen_in(panel: RECT) -> RECT {
    let margin = AROUND as i32;
    RECT {
        left: panel.left - margin,
        top: panel.top - margin,
        right: panel.right + margin,
        bottom: panel.bottom + margin,
    }
}

impl Screen {
    /// Only what is needed for a panel at `panel`, which takes much less time than all of `screen`.
    pub fn capture_below(panel: RECT, screen: RECT, windows: &[HWND]) -> Result<Self> {
        Self::capture_without(overlap(seen_in(panel), screen), windows)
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
            Ok(Self {
                area,
                pixels: Pixels {
                    width: width as u32,
                    height: height as u32,
                    data: copied?,
                },
            })
        }
    }

    /// The same without `windows`, which are on it but do not disappear from the screen.
    fn capture_without(area: RECT, windows: &[HWND]) -> Result<Self> {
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
        let seen = overlap(seen_in(panel), screen);
        is_empty(seen) || overlap(seen, self.area) == seen
    }

    pub fn area(&self) -> RECT {
        self.area
    }

    /// The part below a panel at `area`. Beyond the edges of the screen they continue.
    pub fn below(&self, area: RECT) -> Desktop {
        let seen = seen_in(area);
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

    #[cfg(test)]
    pub fn from_pixels(area: RECT, pixels: Pixels) -> Self {
        Self { area, pixels }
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

/// How far it reaches around the panel at a scale of 100 %.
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

/// Two shadows, a wide one and one close to the edge, and nothing below the panel itself.
fn paint(pixels: &mut [u8], look: Look, columns: usize, reach: i32) {
    let layers: &[(f32, f32, f32)] = if look.dark {
        &[(46.0, 16.0, 0.5), (8.0, 2.0, 0.26)]
    } else {
        &[(46.0, 16.0, 0.26), (9.0, 2.0, 0.12)]
    };
    let layers: Vec<_> = layers
        .iter()
        .map(|(blur, down, strength)| {
            let radius = look.radius / look.scale;
            let (corner, margin, _) = paint_shadow(radius, *blur, look.scale);
            let margin = (margin * look.scale).round() as i32;
            (corner, margin, (down * look.scale).round() as i32, strength)
        })
        .collect();
    let (width, height) = look.size;
    let half = (width as f32 / 2.0, height as f32 / 2.0);
    for (index, pixel) in pixels.chunks_exact_mut(4).enumerate() {
        let x = (index % columns) as i32 - reach;
        let y = (index / columns) as i32 - reach;
        let across = (x as f32 + 0.5 - half.0).abs() - half.0 + look.radius;
        let down = (y as f32 + 0.5 - half.1).abs() - half.1 + look.radius;
        let distance =
            across.max(0.0).hypot(down.max(0.0)) + across.max(down).min(0.0) - look.radius;
        let outside = (distance + 0.5).clamp(0.0, 1.0);
        if outside == 0.0 {
            continue;
        }
        let mut clear = 1.0;
        for (corner, margin, down, strength) in &layers {
            // The other corners are mirrored, and between them it does not change.
            let place = |at: i32, length: i32| {
                let at = at + margin;
                let whole = length + 2 * margin;
                (0..whole)
                    .contains(&at)
                    .then(|| at.min(whole - 1 - at).min(corner.width as i32 - 1) as usize)
            };
            if let (Some(x), Some(y)) = (place(x, width), place(y - down, height)) {
                let alpha = corner.data[(y * corner.width as usize + x) * 4 + 3];
                clear *= 1.0 - alpha as f32 / 255.0 * *strength;
            }
        }
        pixel[3] = ((1.0 - clear) * outside * 255.0).round() as u8;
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
        let screen = Screen::from_pixels(area(1000, 0, width, height), pixels);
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
    fn a_picture_is_enough_until_the_panel_moves_away_from_it() {
        let screen = area(0, 0, 1920, 1080);
        let panel = area(500, 300, 380, 560);
        let part = overlap(seen_in(panel), screen);
        let pixels = Pixels {
            width: 1,
            height: 1,
            data: vec![0; 4],
        };
        let picture = Screen::from_pixels(part, pixels);
        assert!(picture.is_enough(panel, screen));
        assert!(!picture.is_enough(area(501, 300, 380, 560), screen));
        assert!(!picture.is_enough(area(500, 300, 380, 561), screen));
        // Beyond the edges of the screen is nothing to see.
        let corner = area(-20, -30, 380, 560);
        let picture = Screen {
            area: overlap(seen_in(corner), screen),
            ..picture
        };
        assert!(picture.is_enough(corner, screen));
        // Another screen needs another picture.
        assert!(!picture.is_enough(corner, area(-1920, 0, 1920, 1080)));
    }

    #[test]
    fn the_shadow_leaves_the_panel_free_and_ends_before_its_window_does() {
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
            assert_eq!(alpha(150, 399), 0);
            assert!(alpha(150, 402) > 60, "{}", alpha(150, 402));
            assert!(alpha(1, 398) > 30);
            for x in 0..columns as i32 {
                assert!(alpha(x - reach, rows as i32 - reach - 1) <= 4);
                assert!(alpha(x - reach, -reach) <= 1);
            }
        }
    }
}
