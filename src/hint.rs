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
}

impl Hint {
    pub fn encode(self) -> (usize, isize) {
        match self {
            Self::Progress(position, length) => (position, length as isize),
            Self::PasteManually => (0, 1),
            Self::FilesMissing => (0, 2),
        }
    }

    pub fn decode(wparam: usize, lparam: isize) -> Self {
        match (wparam, lparam) {
            (0, 2) => Self::FilesMissing,
            (0, _) => Self::PasteManually,
            (position, length) => Self::Progress(position, length as usize),
        }
    }

    fn text(self) -> String {
        match self {
            Self::Progress(position, length) => format!("{position}/{length}"),
            Self::PasteManually => "已放进剪贴板，请按 Ctrl+V 粘贴".to_owned(),
            Self::FilesMissing => "原文件已移动或删除".to_owned(),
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
    let _ = unsafe { create(&hint.text()) };
}

unsafe fn create(text: &str) -> Result<()> {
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
        let picture = Picture::new(text, scale)?;

        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let _ = GetMonitorInfoW(monitor, &mut info);
        let gap = (6.0 * scale) as i32;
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

/// The finished label in a memory device context.
struct Picture {
    context: HDC,
    bitmap: HBITMAP,
    size: SIZE,
}

impl Picture {
    unsafe fn new(text: &str, scale: f32) -> Result<Self> {
        unsafe {
            let context = CreateCompatibleDC(None);
            let font = CreateFontW(
                -(13.0 * scale).round() as i32,
                0,
                0,
                0,
                FW_SEMIBOLD.0 as i32,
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
            let mut text: Vec<u16> = text.encode_utf16().collect();
            let mut measured = SIZE::default();
            let _ = GetTextExtentPoint32W(context, &text, &mut measured);
            let padding = (10.0 * scale) as i32;
            let size = SIZE {
                cx: (measured.cx + 2 * padding).max((26.0 * scale) as i32),
                cy: (26.0 * scale) as i32,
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
                left: 0,
                top: 0,
                right: size.cx,
                bottom: size.cy,
            };
            DrawTextW(
                context,
                &mut text,
                &mut area,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE,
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
                *pixel = shade(pixel[1] as f32 / 255.0, x, y, size, scale);
            }
            Ok(Self {
                context,
                bitmap,
                size,
            })
        }
    }
}

/// One pixel of the pill: dark, slightly transparent, with a faint light edge.
fn shade(text: f32, x: f32, y: f32, size: SIZE, scale: f32) -> [u8; 4] {
    let (width, height) = (size.cx as f32, size.cy as f32);
    let radius = height / 2.0;
    let dx = (x - width / 2.0).abs() - (width / 2.0 - radius);
    let distance = dx.max(0.0).hypot(y - height / 2.0) - radius;
    let inside = (0.5 - distance).clamp(0.0, 1.0);
    let edge = (1.0 - (distance + scale / 2.0).abs() / scale).clamp(0.0, 1.0) * 0.16;
    let light = text.max(edge);
    let alpha = inside * (0.88 + 0.12 * text);
    let color = |base: f32| ((base + (1.0 - base) * light) * alpha * 255.0) as u8;
    [
        color(0.14),
        color(0.125),
        color(0.125),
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
        ] {
            let (wparam, lparam) = hint.encode();
            assert_eq!(Hint::decode(wparam, lparam), hint);
        }
    }
}
