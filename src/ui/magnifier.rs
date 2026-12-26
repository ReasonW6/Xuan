//! Pictures of the screen without certain windows, which stay visible to everything else that takes
//! pictures.

use std::cell::RefCell;
use std::marker::PhantomData;
use std::sync::Arc;

use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::DwmFlush;
use windows::Win32::Graphics::Gdi::HRGN;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Magnification::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{BOOL, w};

use super::desktop::Screen;
use crate::image::Pixels;
use crate::win::Result;

thread_local! {
    /// What Windows passed on last.
    static TAKEN: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

/// Windows refuses to leave out more windows than this.
pub const MOST_HIDDEN: usize = 24;

/// What a thread needs before it can have a [`Magnifier`], once and until it ends.
pub struct Session(());

/// Takes pictures of the screen without certain windows, which stay visible to everything else that
/// takes pictures. The magnifier of Windows can do that, and this one is never shown.
pub struct Magnifier<'a> {
    host: HWND,
    window: HWND,
    /// It cannot get another one: Windows ends the process then.
    size: (i32, i32),
    area: RECT,
    hidden: Vec<HWND>,
    last: Option<Arc<Screen>>,
    session: PhantomData<&'a Session>,
}

impl Session {
    pub fn new() -> Result<Self> {
        unsafe { MagInitialize().ok()? };
        Ok(Self(()))
    }

    pub fn magnifier(&self, size: (i32, i32)) -> Result<Magnifier<'_>> {
        unsafe {
            let mut made = Magnifier {
                host: HWND::default(),
                window: HWND::default(),
                size,
                area: RECT::default(),
                hidden: Vec::new(),
                last: None,
                session: PhantomData,
            };
            let instance = GetModuleHandleW(None)?.into();
            let name = w!("XuanMagnifier");
            let class = WNDCLASSW {
                lpfnWndProc: Some(window_proc),
                hInstance: instance,
                lpszClassName: name,
                ..Default::default()
            };
            RegisterClassW(&class);
            let make = |style, class, parts, parent| {
                let (width, height) = size;
                CreateWindowExW(
                    style,
                    class,
                    None,
                    parts,
                    0,
                    0,
                    width,
                    height,
                    parent,
                    None,
                    Some(instance),
                    None,
                )
            };
            let style = WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT;
            made.host = make(style, name, WS_POPUP, None)?;
            let (style, parts) = (WINDOW_EX_STYLE(0), WS_CHILD | WS_VISIBLE);
            made.window = make(style, w!("Magnifier"), parts, Some(made.host))?;
            MagSetImageScalingCallback(made.window, Some(take)).ok()?;
            Ok(made)
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = unsafe { MagUninitialize() };
    }
}

impl Magnifier<'_> {
    pub fn size(&self) -> (i32, i32) {
        self.size
    }

    /// The next picture is a new one in any case.
    pub fn forget(&mut self) {
        self.last = None;
    }

    /// Uses the memory of a picture for the next one, if nobody else has it. New memory would have to be
    /// cleared by Windows each time.
    pub fn reuse(&self, picture: Arc<Screen>) {
        if let Some(picture) = Arc::into_inner(picture) {
            TAKEN.set(picture.into_data());
        }
    }

    /// Takes a picture of an area without the windows in `hidden`, of which there are at most
    /// [`MOST_HIDDEN`]. Returns nothing if it is the same as
    /// the last one.
    pub fn look(&mut self, area: RECT, hidden: &[HWND]) -> Result<Option<Arc<Screen>>> {
        let is_same = self.area == area && self.hidden == hidden;
        unsafe {
            if self.hidden != hidden {
                let mut windows = hidden.to_vec();
                let (count, list) = (windows.len() as i32, windows.as_mut_ptr());
                MagSetWindowFilterList(self.window, MW_FILTERMODE_EXCLUDE, count, list).ok()?;
                self.hidden = windows;
            }
            if !is_same {
                // The first picture may still show what was there before.
                MagSetWindowSource(self.window, area).ok()?;
                let _ = DwmFlush();
                self.area = area;
            }
            TAKEN.with_borrow_mut(Vec::clear);
            MagSetWindowSource(self.window, area).ok()?;
        }
        TAKEN.with_borrow_mut(|taken| {
            let (width, height) = (self.size.0 as u32, self.size.1 as u32);
            if taken.len() != width as usize * height as usize * 4 {
                return Err("无法截取屏幕".into());
            }
            let last = self.last.as_ref();
            if last.is_some_and(|last| last.has(area, taken)) {
                return Ok(None);
            }
            let pixels = Pixels {
                width,
                height,
                data: std::mem::take(taken),
            };
            let screen = Arc::new(Screen::new(area, pixels));
            self.last = Some(Arc::clone(&screen));
            Ok(Some(screen))
        })
    }
}

impl Drop for Magnifier<'_> {
    fn drop(&mut self) {
        if !self.host.is_invalid() {
            let _ = unsafe { DestroyWindow(self.host) };
        }
    }
}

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
