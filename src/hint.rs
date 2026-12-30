//! A small label next to the caret, drawn with GDI so the background process stays light.

use std::cell::RefCell;

use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{Result, w};

use crate::paste;

const TIMER: usize = 1;
const FRAME: u32 = 15;
const FADE_IN: u32 = 90;
const VISIBLE: u32 = 1100;
const FADE_OUT: u32 = 180;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Hint {
    /// Position within the round of a sequential paste.
    Progress(usize, usize),
    /// The target runs as administrator, so the user has to paste.
    PasteManually,
    FilesMissing,
    /// Another program keeps the clipboard open, so nothing was pasted.
    Busy,
}

impl Hint {
    pub fn encode(self) -> (usize, isize) {
        match self {
            Self::Progress(position, length) => (position, length as isize),
            Self::PasteManually => (0, 1),
            Self::FilesMissing => (0, 2),
            Self::Busy => (0, 3),
        }
    }

    pub fn decode(wparam: usize, lparam: isize) -> Self {
        match (wparam, lparam) {
            (0, 2) => Self::FilesMissing,
            (0, 3) => Self::Busy,
            (0, _) => Self::PasteManually,
            (position, length) => Self::Progress(position, length as usize),
        }
    }

    fn text(self) -> String {
        match self {
            Self::Progress(position, length) => format!("{position} / {length}"),
            Self::PasteManually => "已复制好，按 Ctrl+V 粘贴".to_owned(),
            Self::FilesMissing => "原文件已移动或删除".to_owned(),
            Self::Busy => "剪贴板正被占用，请再按一次".to_owned(),
        }
    }
}

struct Shown {
    window: HWND,
    started: u32,
}

thread_local! {
    static SHOWN: RefCell<Option<Shown>> = const { RefCell::new(None) };
}

pub fn show(hint: Hint) {
    let _ = unsafe { create(hint) };
}

unsafe fn create(hint: Hint) -> Result<()> {
    unsafe {
        if let Some(previous) = SHOWN.take() {
            let _ = DestroyWindow(previous.window);
        }
        let class = WNDCLASSW {
            lpfnWndProc: Some(window_proc),
            lpszClassName: w!("XuanHint"),
            ..Default::default()
        };
        RegisterClassW(&class);

        let target = GetForegroundWindow();
        let anchor = match paste::caret(target) {
            Some(caret) => POINT {
                x: caret.right,
                y: caret.bottom,
            },
            None => {
                let mut mouse = POINT::default();
                GetCursorPos(&mut mouse)?;
                POINT {
                    x: mouse.x + 12,
                    y: mouse.y + 12,
                }
            }
        };
        let monitor = MonitorFromPoint(anchor, MONITOR_DEFAULTTONEAREST);
        let (mut dpi, mut dpi_y) = (96, 96);
        GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi, &mut dpi_y)?;
        let scale = dpi as f32 / 96.0;
        let picture = Picture::new(hint, scale)?;

        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let _ = GetMonitorInfoW(monitor, &mut info);
        // The picture includes the space for its shadow.
        let gap = ((6.0 - MARGIN) * scale) as i32;
        let work = info.rcWork;
        let position = POINT {
            x: (anchor.x + gap)
                .min(work.right - picture.size.cx - gap)
                .max(work.left),
            y: (anchor.y + gap)
                .min(work.bottom - picture.size.cy - gap)
                .max(work.top),
        };
        let window = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            w!("XuanHint"),
            None,
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            None,
            None,
        )?;
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            SourceConstantAlpha: 0,
            AlphaFormat: AC_SRC_ALPHA as u8,
            ..Default::default()
        };
        UpdateLayeredWindow(
            window,
            None,
            Some(&position),
            Some(&picture.size),
            Some(picture.context),
            Some(&POINT::default()),
            COLORREF(0),
            Some(&blend),
            ULW_ALPHA,
        )?;
        let _ = ShowWindow(window, SW_SHOWNOACTIVATE);
        SetTimer(Some(window), TIMER, FRAME, None);
        SHOWN.set(Some(Shown {
            window,
            started: now(),
        }));
        Ok(())
    }
}

fn now() -> u32 {
    unsafe { windows::Win32::System::SystemInformation::GetTickCount() }
}

extern "system" fn window_proc(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if message != WM_TIMER {
        return unsafe { DefWindowProcW(window, message, wparam, lparam) };
    }
    let started = SHOWN.with_borrow(|shown| shown.as_ref().map(|shown| shown.started));
    let elapsed = now().wrapping_sub(started.unwrap_or_default());
    unsafe {
        if elapsed >= VISIBLE + FADE_OUT {
            SHOWN.take();
            let _ = DestroyWindow(window);
            return LRESULT(0);
        }
        let opacity = if elapsed < FADE_IN {
            elapsed as f32 / FADE_IN as f32
        } else if elapsed > VISIBLE {
            1.0 - (elapsed - VISIBLE) as f32 / FADE_OUT as f32
        } else {
            1.0
        };
        // Nothing moves while the label is fully visible, so the timer rests until the fade.
        let rest = if (FADE_IN..VISIBLE).contains(&elapsed) {
            VISIBLE - elapsed
        } else {
            FRAME
        };
        SetTimer(Some(window), TIMER, rest, None);
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            SourceConstantAlpha: (opacity * 255.0) as u8,
            AlphaFormat: AC_SRC_ALPHA as u8,
            ..Default::default()
        };
        let _ = UpdateLayeredWindow(
            window,
            None,
            None,
            None,
            None,
            None,
            COLORREF(0),
            Some(&blend),
            ULW_ALPHA,
        );
    }
    LRESULT(0)
}

/// Space around the label for its shadow.
const MARGIN: f32 = 14.0;
const HEIGHT: f32 = 32.0;
/// Where the text begins, to the right of the mark.
const TEXT: f32 = 34.0;

/// The finished label in a memory device context.
struct Picture {
    context: HDC,
    bitmap: HBITMAP,
    size: SIZE,
}

impl Picture {
    unsafe fn new(hint: Hint, scale: f32) -> Result<Self> {
        unsafe {
            let context = CreateCompatibleDC(None);
            let font = CreateFontW(
                -(13.0 * scale).round() as i32,
                0,
                0,
                0,
                FW_NORMAL.0 as i32,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                ANTIALIASED_QUALITY,
                0,
                w!("Microsoft YaHei UI"),
            );
            SelectObject(context, font.into());
            let mut text: Vec<u16> = hint.text().encode_utf16().collect();
            let mut measured = SIZE::default();
            let _ = GetTextExtentPoint32W(context, &text, &mut measured);
            let margin = (MARGIN * scale) as i32;
            let height = (HEIGHT * scale) as i32;
            let start = margin + (TEXT * scale) as i32;
            let end = start + measured.cx;
            let size = SIZE {
                cx: end + (14.0 * scale) as i32 + margin,
                cy: height + 2 * margin,
            };
            let info = BITMAPINFO {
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
            let bitmap = CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut bits, None, 0)?;
            SelectObject(context, bitmap.into());

            // White on black first: GDI knows no transparency, but the brightness is the coverage.
            SetBkMode(context, TRANSPARENT);
            SetTextColor(context, COLORREF(0x00ff_ffff));
            let mut area = RECT {
                left: start,
                top: margin,
                right: end,
                bottom: margin + height,
            };
            DrawTextW(
                context,
                &mut text,
                &mut area,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOCLIP,
            );
            let _ = GdiFlush();
            let _ = DeleteObject(font.into());

            let pixels = std::slice::from_raw_parts_mut(
                bits.cast::<[u8; 4]>(),
                size.cx as usize * size.cy as usize,
            );
            for (index, pixel) in pixels.iter_mut().enumerate() {
                let x = (index % size.cx as usize) as f32 + 0.5;
                let y = (index / size.cx as usize) as f32 + 0.5;
                let size = (size.cx as f32 / scale, size.cy as f32 / scale);
                let text = pixel[1] as f32 / 255.0;
                *pixel = shade(hint, text, (x / scale, y / scale), size, scale);
            }
            Ok(Self {
                context,
                bitmap,
                size,
            })
        }
    }
}

/// Color in the order blue, green, red.
type Color = [f32; 3];

const INK: Color = [0.263, 0.22, 0.184];
const WHITE: Color = [1.0; 3];
const ACCENT: Color = [0.953, 0.796, 0.663];
const WARNING: Color = [0.561, 0.576, 0.941];

/// Distance to the line between two points.
fn line((x, y): (f32, f32), from: (f32, f32), to: (f32, f32)) -> f32 {
    let (dx, dy) = (to.0 - from.0, to.1 - from.1);
    let along = ((x - from.0) * dx + (y - from.1) * dy) / (dx * dx + dy * dy).max(1e-6);
    let along = along.clamp(0.0, 1.0);
    (x - from.0 - along * dx).hypot(y - from.1 - along * dy)
}

/// One pixel of the label: a dark slip with a soft shadow, a mark at the left, and the text.
/// Lengths are independent of the scale, which only decides how sharp edges are.
fn shade(
    hint: Hint,
    text: f32,
    (x, y): (f32, f32),
    (width, height): (f32, f32),
    scale: f32,
) -> [u8; 4] {
    // How much of the pixel is inside of something, given the distance to its outline.
    let covered = |distance: f32| (0.5 - distance * scale).clamp(0.0, 1.0);
    let radius = 9.0;
    let outline = |y: f32| {
        let dx = (x - width / 2.0).abs() - (width / 2.0 - MARGIN - radius);
        let dy = (y - height / 2.0).abs() - (HEIGHT / 2.0 - radius);
        dx.max(0.0).hypot(dy.max(0.0)) + dx.max(dy).min(0.0) - radius
    };
    let inside = covered(outline(y));
    let shadow = (1.0 - (outline(y - 3.0) + 3.0) / (MARGIN - 1.0)).clamp(0.0, 1.0);
    let shadow = shadow * shadow * 0.3;

    let mut color = INK;
    let mut paint = |paint: Color, amount: f32| {
        for (channel, paint) in color.iter_mut().zip(paint) {
            *channel += (paint - *channel) * amount;
        }
    };
    let edge = (1.0 - (outline(y) + 0.5).abs() * scale).clamp(0.0, 1.0);
    paint(WHITE, edge * 0.14);

    let (x, y) = (x - MARGIN - 19.0, y - height / 2.0);
    let ring = covered((x.hypot(y) - 6.5).abs() - 1.1);
    match hint {
        Hint::Progress(position, length) => {
            // The ring fills clockwise from its top.
            let angle = x.atan2(-y).rem_euclid(std::f32::consts::TAU) / std::f32::consts::TAU;
            let done = position as f32 / length.max(1) as f32;
            paint(WHITE, ring * 0.22);
            if angle <= done {
                paint(ACCENT, ring);
            }
        }
        Hint::PasteManually => {
            let mark =
                line((x, y), (-3.0, 0.2), (-0.8, 2.4)).min(line((x, y), (-0.8, 2.4), (3.2, -2.2)));
            paint(ACCENT, covered(x.hypot(y) - 7.5));
            paint(INK, covered(mark - 0.85));
        }
        Hint::FilesMissing | Hint::Busy => {
            let mark = line((x, y), (0.0, -3.4), (0.0, 0.6)).min(x.hypot(y - 3.4) - 0.1);
            paint(WARNING, covered(x.hypot(y) - 7.5));
            paint(INK, covered(mark - 0.9));
        }
    }
    paint(WHITE, text);

    let alpha = inside * 0.96 + (1.0 - inside * 0.96) * shadow;
    let channel = |color: f32| (color * inside * 0.96 * 255.0) as u8;
    [
        channel(color[0]),
        channel(color[1]),
        channel(color[2]),
        (alpha * 255.0) as u8,
    ]
}

impl Drop for Picture {
    fn drop(&mut self) {
        unsafe {
            let _ = DeleteDC(self.context);
            let _ = DeleteObject(self.bitmap.into());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hints_survive_the_message() {
        for hint in [
            Hint::Progress(2, 3),
            Hint::PasteManually,
            Hint::FilesMissing,
            Hint::Busy,
        ] {
            let (wparam, lparam) = hint.encode();
            assert_eq!(Hint::decode(wparam, lparam), hint);
        }
    }
}
