//! The panel process: its window, messages and frame loop.

mod app;
#[cfg(test)]
mod bench;
mod blur;
mod canvas;
mod desktop;
mod edit;
mod field;
mod figures;
mod flow;
mod fluent;
mod frame;
mod glass;
mod html;
mod icons;
mod liquid;
mod list;
mod live;
mod loader;
mod look;
mod magnifier;
mod motion;
mod optics;
mod options;
mod overlay;
mod pinyin;
mod preview;
mod recent;
mod record;
mod sample;
mod scene;
mod search;
mod several;
#[cfg(test)]
mod shades;
mod sites;
mod sketch;
mod table;
mod tags;
mod theme;
mod widgets;

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::path::Path;
use std::sync::mpsc;

use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITOR_DEFAULTTONEAREST, MONITORINFO,
    MonitorFromPoint, MonitorFromRect, ValidateRect,
};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::Controls::{MARGINS, WM_MOUSELEAVE};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::Ime::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::TextServices::{CLSID_TF_ThreadMgr, ITfThreadMgr};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{BOOL, PCWSTR, w};

use crate::arguments::Arguments;
use crate::settings::{Material, PanelSize, Settings};
use crate::store::{self, Store};
use crate::system::{OPEN_SETTINGS, PANEL_CLASS, READ_FORMATS, REFRESH, tell_daemon};
use crate::win::{Lock, Result, initialize_com};
use crate::{paste, recorder};
use app::App;
use canvas::{Canvas, Tools, rect};
use desktop::Screen;
use frame::MINIMUM;
use live::Painter;
use scene::Scene;

/// Posted by the loader when something it was asked for is ready.
pub const LOADED: u32 = WM_APP + 2;
/// Posted when the rim of a panel of glass was painted anew, or when what is drawn on the panel can be
/// told again, see `live`.
pub const BELOW: u32 = WM_APP + 4;
pub const TIMER_CARET: usize = 1;
pub const TIMER_TIP: usize = 2;
const CARET_BLINK: u32 = 530;

/// A pressed key with the state of the others at that moment. By the time the event is handled,
/// they may have been released.
#[derive(Clone, Copy, Debug)]
pub struct KeyPress {
    pub key: VIRTUAL_KEY,
    /// Held down and repeating.
    pub repeated: bool,
    pub shift: bool,
    pub control: bool,
    pub alt: bool,
}

#[derive(Debug)]
pub enum Event {
    MouseMove(f32, f32),
    MouseLeave,
    MouseDown(f32, f32),
    MouseUp(f32, f32),
    /// The mouse button may be released without a message from now on.
    CaptureLost,
    /// The panel is on a screen with this scale now and should cover this area.
    Rescaled(f32, RECT),
    RightClick(f32, f32),
    Wheel(f32),
    /// The same to the right.
    WheelAcross(f32),
    Key(KeyPress),
    KeyUp,
    Character(u16),
    Composition(String),
    Committed(String),
    /// The panel lost the focus.
    Deactivated,
    /// The user went on to a window of another program.
    WentTo(HWND),
    /// The panel got the focus, or the screens changed.
    Activated,
    /// There is another rim for a panel of glass.
    Below,
    /// The history or the pause changed in the background process.
    Refresh,
    /// The user asked for the settings outside of the panel.
    OpenSettings,
    Loaded,
    ThemeChanged,
    CaretBlink,
    /// The mouse rested on a button for a while.
    TipDue,
    Close,
}

thread_local! {
    /// Messages are only collected while Windows calls back and handled afterwards, so handling
    /// one can safely cause others.
    static EVENTS: RefCell<VecDeque<Event>> = const { RefCell::new(VecDeque::new()) };
    static SCALE: Cell<f32> = const { Cell::new(1.0) };
    static CURSOR: Cell<PCWSTR> = const { Cell::new(IDC_ARROW) };
    /// Where the input method was told that the caret is, in pixels. Telling it takes a while.
    static CARET: Cell<Option<RECT>> = const { Cell::new(None) };
}

pub fn run(arguments: Arguments) -> Result<()> {
    initialize_com();
    let result = show_panel(arguments);
    // Everything that was drawn with is gone by now.
    blur::end_queue();
    result
}

fn show_panel(arguments: Arguments) -> Result<()> {
    // The slow parts of the start do not depend on each other.
    std::thread::spawn(Canvas::load_fonts);
    std::thread::spawn(load_input_method);
    let (tell_size, wanted_size) = mpsc::channel();
    let tools = std::thread::spawn(|| Tools::new(move || wanted_size.recv().ok()));
    let store = open_store(&arguments.home().data())?;
    let settings = Settings::load(&store)?;
    arguments.trace("history open");

    let centered = arguments.settings || !settings.welcomed;
    let size = if settings.welcomed {
        settings.panel_size
    } else {
        PanelSize::default()
    };
    let (area, scale) = placement(&arguments, size, centered, settings.at_caret);
    SCALE.set(scale);
    let whole = rect(
        0.0,
        0.0,
        (area.right - area.left) as f32 / scale,
        (area.bottom - area.top) as f32 / scale,
    );
    let size = (
        (area.right - area.left) as u32,
        (area.bottom - area.top) as u32,
    );
    let _ = tell_size.send(size);
    let look = theme::Theme::new(&settings);
    if look.fluent {
        std::thread::spawn(Canvas::load_fluent_fonts);
    }
    let begun = (look.glass && Scene::is_possible()).then(|| {
        let lens = look.panel(whole, settings.glass_tint);
        // Before the panel covers it.
        std::thread::spawn(move || Scene::begin(&lens, area, scale).ok())
    });
    let rim = (look.glass && begun.is_none()).then(|| {
        let lens = look.panel(whole, settings.glass_tint);
        std::thread::spawn(move || {
            // Before the panel covers it.
            let screen = Screen::capture_below(area, screen_around(area), &[]).ok()?;
            let mut painter = Painter::new(&lens, scale, size);
            painter.look(&screen.below(area));
            let rim = painter.paint();
            Some((painter, rim))
        })
    });
    let window = create_window(area)?;
    apply_material(window, &settings, look.dark);
    arguments.trace("window ready");
    let mut app = App::new(arguments, window, size, scale, store, settings)?;
    app.prepare_pictures();
    app.arguments.trace("pictures ready");
    let tools = tools.join().map_err(|_| "无法创建绘图设备")??;
    let mut canvas = Canvas::new(tools, window, scale)?;
    app.arguments.trace("canvas ready");
    // Without it, there is one soon after the panel has opened.
    let rim = rim.and_then(|rim| rim.join().ok()?);
    let rim = rim.map(|(painter, rim)| {
        app.begin_on(painter);
        rim
    });
    if let Some(begun) = begun.and_then(|begun| begun.join().ok()?) {
        app.begin_scene(begun);
    }
    app.draw(&mut canvas)?;
    if let Some(rim) = rim {
        canvas.show_rim(rim)?;
    }
    app.arguments.trace("first frame drawn");
    // The compositor holds back what is behind glass until the messages of this thread are processed.
    // After the panel has appeared, that would have to wait for the focus and the input method.
    if canvas.is_see_through() && !process_messages() {
        return Ok(());
    }

    unsafe {
        // Taking the focus loads the input method, so the panel appears before that.
        let _ = ShowWindow(window, SW_SHOWNOACTIVATE);
        let _ = DwmFlush();
        app.arguments.trace("first frame visible");
        let _ = SetForegroundWindow(window);
        let _ = SetFocus(Some(window));
        app.arguments.trace("accepts input");
        forget_activation();
        app.appear();
        // What is pasted takes the place of what is on the clipboard. The program that has copied
        // it may be busy with that for long, and could not tell where its caret is before.
        tell_daemon(READ_FORMATS, 0, 0);
        // Some pages stay open meanwhile, and so does a pinned panel.
        let _follower = Follower::new();

        loop {
            if !process_messages() {
                return Ok(());
            }
            while let Some(event) = EVENTS.with_borrow_mut(VecDeque::pop_front) {
                if app.needs_frame_for(&event) {
                    app.draw(&mut canvas)?;
                }
                app.handle(event);
            }
            app.take_pictures();
            app.show_rim(&mut canvas)?;
            if app.is_finished() {
                if !app.finish() {
                    // It is there again to tell something, and must not close because it was hidden.
                    if !process_messages() {
                        return Ok(());
                    }
                    forget_activation();
                    continue;
                }
                // The threads of the panel may take a moment to end. Until its window is gone, the
                // background process takes this one for the panel, and does not open another one.
                drop(canvas);
                let _ = DestroyWindow(window);
                return Ok(());
            }
            if CURSOR.replace(app.cursor()) != CURSOR.get() && app.mouse.is_some() {
                show_cursor();
            }
            if app.needs_frame() {
                app.draw(&mut canvas)?;
                // As with the first one, what is behind glass would be a frame late otherwise.
                if canvas.is_see_through() && !process_messages() {
                    return Ok(());
                }
                place_input_method(window, app.caret_area(), app.scale);
                let _ = DwmFlush();
            } else {
                app.show_page(&mut canvas);
                let _ = WaitMessage();
            }
        }
    }
}

/// Messages about the activation that come from showing or hiding the window say nothing about the
/// user.
fn forget_activation() {
    EVENTS.with_borrow_mut(|events| {
        events.retain(|event| !matches!(event, Event::Deactivated | Event::Activated))
    });
}

/// Lets Windows call back with everything that is waiting for this thread. Returns whether the panel
/// goes on.
fn process_messages() -> bool {
    let mut message = MSG::default();
    unsafe {
        while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
            if message.message == WM_QUIT {
                return false;
            }
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
    true
}

fn open_store(data: &Path) -> Result<Store> {
    // While the background process writes something large, it holds the lock for long. A history
    // that is there can be read meanwhile, and only one process may make a new one.
    let lock = || Lock::acquire(recorder::STORE_LOCK);
    let _lock = (!store::is_ready(data)).then(lock).transpose()?;
    Store::open(data)
}

/// Loads the input method of the user into the process. Otherwise that happens when the panel
/// takes the focus, and holds up its first frames.
fn load_input_method() {
    initialize_com();
    unsafe {
        let manager: windows::core::Result<ITfThreadMgr> =
            CoCreateInstance(&CLSID_TF_ThreadMgr, None, CLSCTX_INPROC_SERVER);
        if let Ok(manager) = manager
            && manager.Activate().is_ok()
        {
            let _ = manager.Deactivate();
        }
    }
}

fn create_window(area: RECT) -> Result<HWND> {
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let class = WNDCLASSW {
            lpfnWndProc: Some(window_proc),
            hInstance: instance.into(),
            lpszClassName: PANEL_CLASS,
            ..Default::default()
        };
        RegisterClassW(&class);
        let window = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOREDIRECTIONBITMAP,
            PANEL_CLASS,
            w!("Xuan"),
            WS_POPUP | WS_CAPTION | WS_THICKFRAME,
            area.left,
            area.top,
            area.right - area.left,
            area.bottom - area.top,
            None,
            None,
            Some(instance.into()),
            None,
        )?;
        // Creation computes the frame before WM_NCCALCSIZE can remove it; ask for a second pass.
        let flags = SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE;
        SetWindowPos(window, None, 0, 0, 0, 0, flags)?;
        // From programs without administrator rights, if this one has them. The settings of Windows,
        // which tell of another theme, are one of these.
        for message in [REFRESH, OPEN_SETTINGS, WM_CLOSE, WM_SETTINGCHANGE] {
            let _ = ChangeWindowMessageFilterEx(window, message, MSGFLT_ALLOW, None);
        }
        Ok(window)
    }
}

fn show_cursor() {
    unsafe {
        if let Ok(cursor) = LoadCursorW(None, CURSOR.get()) {
            SetCursor(Some(cursor));
        }
    }
}

pub fn apply_material(window: HWND, settings: &Settings, dark: bool) {
    let dark = i32::from(dark);
    let backdrop = match settings.material {
        Material::Mica => DWMSBT_MAINWINDOW,
        Material::MicaAlt => DWMSBT_TABBEDWINDOW,
        Material::Acrylic | Material::Fluent => DWMSBT_TRANSIENTWINDOW,
        Material::Glass => DWMSBT_NONE,
    };
    // Glass has its own corners and its own shadow, for which it must not have a frame.
    let is_glass = settings.material == Material::Glass;
    let corner = if is_glass {
        DWMWCP_DONOTROUND
    } else {
        DWMWCP_ROUND
    };
    let width = if is_glass { 0 } else { -1 };
    let margins = MARGINS {
        cxLeftWidth: width,
        cxRightWidth: width,
        cyTopHeight: width,
        cyBottomHeight: width,
    };
    unsafe {
        let frame = (WS_CAPTION | WS_THICKFRAME).0 as isize;
        let before = GetWindowLongPtrW(window, GWL_STYLE);
        let style = if is_glass {
            before & !frame
        } else {
            before | frame
        };
        if style != before {
            SetWindowLongPtrW(window, GWL_STYLE, style);
            let flags = SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE;
            let _ = SetWindowPos(window, None, 0, 0, 0, 0, flags);
        }
        let set = |attribute, value: *const i32| {
            let _ = DwmSetWindowAttribute(window, attribute, value.cast(), 4);
        };
        set(DWMWA_USE_IMMERSIVE_DARK_MODE, &dark);
        set(DWMWA_SYSTEMBACKDROP_TYPE, &backdrop.0);
        set(DWMWA_WINDOW_CORNER_PREFERENCE, &corner.0);
        let _ = DwmExtendFrameIntoClientArea(window, &margins);
    }
}

/// Screen area for the panel: at the mouse, at the caret if that is wanted, or in the middle of the
/// screen.
fn placement(
    arguments: &Arguments,
    size: PanelSize,
    centered: bool,
    at_caret: bool,
) -> (RECT, f32) {
    unsafe {
        let mut mouse = POINT::default();
        let _ = GetCursorPos(&mut mouse);
        let caret = (at_caret && !arguments.at_cursor && !centered)
            .then(|| paste::accessible_caret(arguments.target()))
            .flatten();
        let anchor = caret.unwrap_or(RECT {
            left: mouse.x,
            top: mouse.y,
            right: mouse.x,
            bottom: mouse.y,
        });
        let monitor = MonitorFromPoint(
            POINT {
                x: anchor.left,
                y: anchor.bottom,
            },
            MONITOR_DEFAULTTONEAREST,
        );
        let (mut dpi, mut dpi_y) = (96, 96);
        let _ = GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi, &mut dpi_y);
        let scale = dpi as f32 / 96.0;
        let (work, gap) = (work_area(monitor), (8.0 * scale) as i32);
        // The size may come from a larger screen.
        let (width, height) = size.pixels(scale);
        let minimum = MINIMUM.pixels(scale);
        let size = (
            width.min(work.right - work.left - 2 * gap).max(minimum.0),
            height.min(work.bottom - work.top - 2 * gap).max(minimum.1),
        );
        (place(anchor, work, size, gap, centered), scale)
    }
}

/// The part of a screen that the taskbar leaves free.
fn work_area(monitor: HMONITOR) -> RECT {
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    unsafe {
        let _ = GetMonitorInfoW(monitor, &mut info);
    }
    info.rcWork
}

/// All of the screens that show a part of `area`, each as a whole.
fn screens_in(area: RECT) -> Vec<RECT> {
    // The area that comes with the screen is only the part of it in `area`.
    unsafe extern "system" fn add(
        monitor: HMONITOR,
        _: HDC,
        _: *mut RECT,
        screens: LPARAM,
    ) -> BOOL {
        unsafe { (*(screens.0 as *mut Vec<RECT>)).push(whole_screen(monitor)) };
        true.into()
    }
    let mut screens: Vec<RECT> = Vec::new();
    unsafe {
        let screens = LPARAM(&raw mut screens as isize);
        let _ = EnumDisplayMonitors(None, Some(&area), Some(add), screens);
    }
    screens
}

fn whole_screen(monitor: HMONITOR) -> RECT {
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    unsafe {
        let _ = GetMonitorInfoW(monitor, &mut info);
    }
    info.rcMonitor
}

/// All of the screens that a window is on, and what may be between them.
fn screen_around(area: RECT) -> RECT {
    around_all(&screens_in(area)).unwrap_or_else(|| {
        whole_screen(unsafe { MonitorFromRect(&area, MONITOR_DEFAULTTONEAREST) })
    })
}

/// The smallest area with all of these in it.
fn around_all(areas: &[RECT]) -> Option<RECT> {
    areas.iter().copied().reduce(|a, b| RECT {
        left: a.left.min(b.left),
        top: a.top.min(b.top),
        right: a.right.max(b.right),
        bottom: a.bottom.max(b.bottom),
    })
}

/// Below the anchor if there is room, otherwise above or beside it, and always inside the work area.
fn place(anchor: RECT, work: RECT, (width, height): (i32, i32), gap: i32, centered: bool) -> RECT {
    let (left, top) = if centered {
        (
            (work.left + work.right - width) / 2,
            (work.top + work.bottom - height) / 2,
        )
    } else {
        let below = anchor.bottom + gap;
        let above = anchor.top - gap - height;
        let (after, before) = (anchor.right + gap, anchor.left - gap - width);
        if below + height + gap <= work.bottom {
            (anchor.left, below)
        } else if above >= work.top + gap {
            (anchor.left, above)
        } else if after + width + gap <= work.right || before < work.left + gap {
            (after, below)
        } else {
            (before, below)
        }
    };
    let left = left.min(work.right - width - gap).max(work.left + gap);
    let top = top.min(work.bottom - height - gap).max(work.top + gap);
    RECT {
        left,
        top,
        right: left + width,
        bottom: top + height,
    }
}

/// Keeps the candidate list of the input method next to the caret.
fn place_input_method(window: HWND, caret: Option<canvas::Rect>, scale: f32) {
    let Some(caret) = caret else { return };
    let point = |x: f32, y: f32| POINT {
        x: (x * scale) as i32,
        y: (y * scale) as i32,
    };
    let top = point(caret.x, caret.y);
    let bottom = point(caret.right(), caret.bottom());
    let area = RECT {
        left: top.x,
        top: top.y,
        right: bottom.x + 1,
        bottom: bottom.y,
    };
    if CARET.get() == Some(area) {
        return;
    }
    unsafe {
        let context = ImmGetContext(window);
        if context.is_invalid() {
            return;
        }
        CARET.set(Some(area));
        let candidates = CANDIDATEFORM {
            dwIndex: 0,
            dwStyle: CFS_EXCLUDE,
            ptCurrentPos: POINT {
                x: top.x,
                y: bottom.y,
            },
            rcArea: area,
        };
        let composition = COMPOSITIONFORM {
            dwStyle: CFS_POINT,
            ptCurrentPos: top,
            rcArea: area,
        };
        let _ = ImmSetCandidateWindow(context, &candidates);
        let _ = ImmSetCompositionWindow(context, &composition);
        let _ = ImmReleaseContext(window, context);
    }
}

/// Ends what the input method is working on, without taking its text.
fn cancel_composition(window: HWND) {
    unsafe {
        let context = ImmGetContext(window);
        if !context.is_invalid() {
            let _ = ImmNotifyIME(context, NI_COMPOSITIONSTR, CPS_CANCEL, 0);
            let _ = ImmReleaseContext(window, context);
        }
    }
}

fn composition_text(window: HWND, kind: IME_COMPOSITION_STRING) -> String {
    unsafe {
        let context = ImmGetContext(window);
        let length = ImmGetCompositionStringW(context, kind, None, 0).max(0);
        let mut units = vec![0u16; length as usize / 2];
        ImmGetCompositionStringW(
            context,
            kind,
            Some(units.as_mut_ptr().cast()),
            length as u32,
        );
        let _ = ImmReleaseContext(window, context);
        String::from_utf16_lossy(&units)
    }
}

/// Reports the windows of other programs that the user goes on to.
struct Follower(HWINEVENTHOOK);

impl Follower {
    fn new() -> Self {
        unsafe extern "system" fn report(
            _: HWINEVENTHOOK,
            _: u32,
            window: HWND,
            _: i32,
            _: i32,
            _: u32,
            _: u32,
        ) {
            push(Event::WentTo(window));
        }
        let event = EVENT_SYSTEM_FOREGROUND;
        let flags = WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS;
        Self(unsafe { SetWinEventHook(event, event, None, Some(report), 0, 0, flags) })
    }
}

impl Drop for Follower {
    fn drop(&mut self) {
        unsafe {
            let _ = UnhookWinEvent(self.0);
        }
    }
}

fn push(event: Event) -> LRESULT {
    EVENTS.with_borrow_mut(|events| events.push_back(event));
    LRESULT(0)
}

extern "system" fn window_proc(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let x = (lparam.0 & 0xffff) as i16 as f32 / SCALE.get();
    let y = (lparam.0 >> 16 & 0xffff) as i16 as f32 / SCALE.get();
    // The input method is told again with the next frame, as it may have to look for the caret anew.
    if let WM_MOVE
    | WM_ACTIVATE
    | WM_INPUTLANGCHANGE
    | WM_IME_SETCONTEXT
    | WM_IME_STARTCOMPOSITION = message
    {
        CARET.set(None);
    }
    unsafe {
        match message {
            // Keep the native frame for shadow and corners, but let the content cover it.
            WM_NCCALCSIZE if wparam.0 != 0 => LRESULT(0),
            // Windows would stop the frame loop while it moves the window, so the panel does that.
            WM_NCHITTEST => LRESULT(HTCLIENT as isize),
            WM_DPICHANGED => {
                let scale = (wparam.0 & 0xffff) as f32 / 96.0;
                SCALE.set(scale);
                push(Event::Rescaled(scale, *(lparam.0 as *const RECT)))
            }
            WM_PAINT => {
                let _ = ValidateRect(Some(window), None);
                LRESULT(0)
            }
            WM_SETCURSOR => {
                show_cursor();
                LRESULT(1)
            }
            WM_ACTIVATE if wparam.0 & 0xffff == WA_INACTIVE as usize => push(Event::Deactivated),
            WM_ACTIVATE | WM_DISPLAYCHANGE => {
                push(Event::Activated);
                DefWindowProcW(window, message, wparam, lparam)
            }
            WM_MOUSEMOVE => {
                let mut track = TRACKMOUSEEVENT {
                    cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: window,
                    ..Default::default()
                };
                let _ = TrackMouseEvent(&mut track);
                push(Event::MouseMove(x, y))
            }
            WM_MOUSELEAVE => push(Event::MouseLeave),
            WM_LBUTTONDOWN => {
                SetCapture(window);
                push(Event::MouseDown(x, y))
            }
            WM_LBUTTONUP => {
                // In this order, losing the capture without a click means that it was interrupted.
                let result = push(Event::MouseUp(x, y));
                let _ = ReleaseCapture();
                result
            }
            WM_CAPTURECHANGED => push(Event::CaptureLost),
            WM_RBUTTONUP => push(Event::RightClick(x, y)),
            WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
                const SHIFT: usize = 4;
                let notches = (wparam.0 >> 16) as i16 as f32 / WHEEL_DELTA as f32;
                push(match message {
                    WM_MOUSEHWHEEL => Event::WheelAcross(notches),
                    _ if wparam.0 & SHIFT != 0 => Event::WheelAcross(-notches),
                    _ => Event::Wheel(notches),
                })
            }
            WM_KEYDOWN | WM_SYSKEYDOWN => push(Event::Key(KeyPress {
                key: VIRTUAL_KEY(wparam.0 as u16),
                repeated: lparam.0 >> 30 & 1 == 1,
                shift: app::is_down(VK_SHIFT),
                control: app::is_down(VK_CONTROL),
                alt: app::is_down(VK_MENU),
            })),
            WM_KEYUP | WM_SYSKEYUP => push(Event::KeyUp),
            WM_CHAR => push(Event::Character(wparam.0 as u16)),
            // Without this, Alt combinations beep.
            WM_SYSCHAR => LRESULT(0),
            WM_IME_SETCONTEXT => {
                // The composition is drawn in the text field, not in a window of its own.
                let shown = LPARAM(lparam.0 & !(ISC_SHOWUICOMPOSITIONWINDOW as isize));
                DefWindowProcW(window, message, wparam, shown)
            }
            WM_IME_STARTCOMPOSITION => LRESULT(0),
            WM_IME_COMPOSITION => {
                let changed = IME_COMPOSITION_STRING(lparam.0 as u32);
                if changed.contains(GCS_RESULTSTR) {
                    push(Event::Committed(composition_text(window, GCS_RESULTSTR)));
                }
                if changed.contains(GCS_COMPSTR) || lparam.0 == 0 {
                    push(Event::Composition(composition_text(window, GCS_COMPSTR)));
                }
                LRESULT(0)
            }
            WM_IME_ENDCOMPOSITION => push(Event::Composition(String::new())),
            WM_SETTINGCHANGE => push(Event::ThemeChanged),
            WM_TIMER if wparam.0 == TIMER_TIP => push(Event::TipDue),
            WM_TIMER => push(Event::CaretBlink),
            WM_CLOSE => push(Event::Close),
            WM_DESTROY => {
                PostQuitMessage(0);
                LRESULT(0)
            }
            REFRESH => push(Event::Refresh),
            OPEN_SETTINGS => push(Event::OpenSettings),
            LOADED => push(Event::Loaded),
            BELOW => push(Event::Below),
            _ => DefWindowProcW(window, message, wparam, lparam),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::win::with_private_clipboard;

    #[test]
    fn a_panel_with_administrator_rights_hears_of_another_theme() {
        with_private_clipboard(|_| {
            let window = create_window(RECT::default()).unwrap();
            let mut before = CHANGEFILTERSTRUCT {
                cbSize: size_of::<CHANGEFILTERSTRUCT>() as u32,
                ..Default::default()
            };
            let (message, allow) = (WM_SETTINGCHANGE, MSGFLT_ALLOW);
            unsafe {
                ChangeWindowMessageFilterEx(window, message, allow, Some(&mut before)).unwrap();
                DestroyWindow(window).unwrap();
            }
            assert_eq!(before.ExtStatus, MSGFLTINFO_ALREADYALLOWED_FORWND);
        });
    }

    const WORK: RECT = RECT {
        left: 0,
        top: 0,
        right: 1920,
        bottom: 1040,
    };

    fn anchor(x: i32, top: i32, bottom: i32) -> RECT {
        RECT {
            left: x,
            top,
            right: x,
            bottom,
        }
    }

    #[test]
    fn events_keep_the_order_of_their_messages_until_the_panel_ends() {
        with_private_clipboard(|_| {
            let window = create_window(anchor(0, 0, 10)).unwrap();
            let post = |messages: &[u32]| {
                for message in messages {
                    let posted =
                        unsafe { PostMessageW(Some(window), *message, WPARAM(0), LPARAM(0)) };
                    posted.unwrap();
                }
            };
            post(&[LOADED, REFRESH]);
            assert!(process_messages());
            post(&[BELOW, OPEN_SETTINGS]);
            unsafe { PostQuitMessage(0) };
            assert!(!process_messages());
            let events = EVENTS.with_borrow(|events| format!("{events:?}"));
            assert_eq!(events, "[Loaded, Refresh, Below, OpenSettings]");
        });
    }

    #[test]
    fn a_small_area_is_on_all_of_its_screen() {
        let screen =
            whole_screen(unsafe { MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTONEAREST) });
        let area = RECT {
            left: screen.left + 40,
            top: screen.top + 30,
            right: screen.left + 60,
            bottom: screen.top + 50,
        };
        assert_eq!(screen_around(area), screen);
        assert!(screen.right - screen.left > 20);
    }

    #[test]
    fn screens_side_by_side_are_seen_as_one() {
        let right = RECT {
            left: 1920,
            top: -200,
            right: 4480,
            bottom: 1240,
        };
        let both = around_all(&[WORK, right]).unwrap();
        assert_eq!((both.left, both.top), (0, -200));
        assert_eq!((both.right, both.bottom), (4480, 1240));
        assert_eq!(around_all(&[WORK]), Some(WORK));
        assert_eq!(around_all(&[]), None);
    }

    #[test]
    fn panel_goes_below_the_caret_or_above_it() {
        let below = place(anchor(100, 200, 220), WORK, (380, 560), 8, false);
        assert_eq!((below.left, below.top), (100, 228));
        let above = place(anchor(100, 900, 920), WORK, (380, 560), 8, false);
        assert_eq!(above.bottom, 892);
    }

    #[test]
    fn high_panel_goes_beside_the_caret() {
        let after = place(anchor(100, 500, 520), WORK, (380, 900), 8, false);
        assert_eq!((after.left, after.bottom), (108, 1032));
        let before = place(anchor(1700, 500, 520), WORK, (380, 900), 8, false);
        assert_eq!(before.right, 1692);
    }

    #[test]
    fn panel_never_leaves_the_screen() {
        for point in [(-50, -50), (1919, 1039), (1919, 500), (0, 500)] {
            let area = place(
                anchor(point.0, point.1, point.1),
                WORK,
                (380, 560),
                8,
                false,
            );
            assert!(area.left >= 8 && area.top >= 8 && area.right <= 1912 && area.bottom <= 1032);
        }
    }
}
