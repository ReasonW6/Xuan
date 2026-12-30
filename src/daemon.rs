//! The background process: shortcuts, tray icon and starting the panel.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::*;
use windows::Win32::System::DataExchange::{
    AddClipboardFormatListener, GetClipboardOwner, RemoveClipboardFormatListener,
};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCSTR, PCWSTR, Result as WinResult, w};

use crate::arguments::Arguments;
use crate::clipboard::Origin;
use crate::hint::{self, Hint};
use crate::lend;
use crate::paste;
use crate::recorder::{Job, Program, Recorder, Source};
use crate::settings::{Settings, Shortcut};
use crate::store::Store;
use crate::system::*;
use crate::trail::{Marks, Place};
use crate::win::{self, Lock, Process, Result, is_same_path, process_id, process_path};

const TRAY: u32 = WM_APP + 20;
const TRAY_ID: u32 = 1;
const TIMER_LENT: usize = 1;
const TIMER_TRAY: usize = 2;
/// When to try again if the taskbar is there but too busy to take the icon, as after logging on. Each
/// time takes twice as long as the one before, because some taskbars never take any.
const TRAY_RETRY: Duration = Duration::from_secs(5);
const TRAY_RETRY_LAST: Duration = Duration::from_secs(60 * 60);
const ICON: u16 = 1;
const ICON_PAUSED: u16 = 2;

const KEY_PANEL: i32 = 1;
const KEY_WIN_V: i32 = 2;
const KEY_SEQUENCE: i32 = 4;

const MENU_OPEN: usize = 1;
const MENU_PAUSE: usize = 2;
const MENU_SETTINGS: usize = 3;
const MENU_QUIT: usize = 4;

struct Daemon {
    arguments: Arguments,
    window: HWND,
    settings: Settings,
    recorder: Recorder,
    taskbar_created: u32,
    tray_retry: Duration,
    restart: bool,
    /// Whether the copy for administrator mode has to be replaced, which the user has to permit.
    needs_permission: bool,
}

thread_local! {
    static DAEMON: RefCell<Option<Daemon>> = const { RefCell::new(None) };
}

fn with<T>(action: impl FnOnce(&mut Daemon) -> T) -> Option<T> {
    // A message can arrive while another one is being handled; such a nested one is skipped.
    DAEMON.with(|daemon| daemon.try_borrow_mut().ok()?.as_mut().map(action))
}

/// `starting` keeps a second start waiting until this process can be found. If it `needs_permission`
/// for administrator mode, it asks for that while it already works without.
pub fn run(
    arguments: Arguments,
    settings: Settings,
    starting: Option<Lock>,
    needs_permission: bool,
) -> Result<()> {
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let class = WNDCLASSW {
            lpfnWndProc: Some(window_proc),
            hInstance: instance.into(),
            lpszClassName: DAEMON_CLASS,
            ..Default::default()
        };
        RegisterClassW(&class);
        // Not a message-only window: those do not hear that the taskbar was created again.
        let window = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            DAEMON_CLASS,
            w!("Xuan"),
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
        drop(starting);
        let taskbar_created = open_to_messages(window);
        let first_run = !settings.welcomed;
        let recorder = Recorder::start(arguments.home(), settings.clone(), window);
        DAEMON.set(Some(Daemon {
            arguments,
            window,
            settings,
            recorder,
            taskbar_created,
            tray_retry: TRAY_RETRY,
            restart: false,
            needs_permission,
        }));
        allow_dark_menus();
        with(|daemon| {
            if daemon.settings.take_win_v {
                // Another program that is removed may have given it back to Explorer, which would then
                // be the first to have it after logging on.
                let _ = release_win_v(true);
            }
            daemon.register_shortcuts();
            daemon.update_tray();
        });
        AddClipboardFormatListener(window)?;
        with(|daemon| daemon.recorder.send(Job::Found(Origin::now())));
        if first_run {
            with(|daemon| daemon.show_panel(&[]));
        }
        clean_lent_files(window);
        win::trim_memory();
        with(Daemon::ask_for_permission);

        let mut message = MSG::default();
        while GetMessageW(&mut message, None, 0, 0).as_bool() {
            DispatchMessageW(&message);
        }
    }
    let Some(daemon) = DAEMON.take() else {
        return Ok(());
    };
    // Without its window, Xuan can already be started again.
    daemon.recorder.stop();
    if daemon.restart && !(daemon.settings.run_as_admin && run_admin_task()) {
        // Through Explorer, so administrator rights are not passed on.
        open(&daemon.arguments.install.join("xuan.exe").to_string_lossy());
    }
    Ok(())
}

/// Lets programs without administrator rights talk to Xuan with them. Returns the message with which
/// one of them, Explorer, tells that the taskbar was created.
fn open_to_messages(window: HWND) -> u32 {
    let taskbar_created = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
    let messages = [
        SHOW_PANEL,
        RELOAD,
        QUIT,
        RESTART,
        HINT,
        SUSPEND,
        READ_FORMATS,
        WRITTEN,
        LENT,
        // Windows lets it through by itself, but only once there is a tray icon. After logging on,
        // Xuan is often faster than the taskbar and has to hear of it to add the icon at all.
        taskbar_created,
    ];
    for message in messages {
        unsafe {
            let _ = ChangeWindowMessageFilterEx(window, message, MSGFLT_ALLOW, None);
        }
    }
    taskbar_created
}

extern "system" fn window_proc(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        WM_HOTKEY => {
            with(|daemon| match wparam.0 as i32 {
                KEY_SEQUENCE => daemon.recorder.send(Job::PasteNext(Instant::now())),
                _ => daemon.toggle_panel(),
            });
        }
        WM_CLIPBOARDUPDATE => {
            let source = Source::find(source_program);
            with(|daemon| daemon.recorder.send(Job::Copied(source)));
        }
        SHOW_PANEL => {
            with(|daemon| daemon.show_panel(&["--at-cursor"]));
        }
        WRITTEN => {
            let marks = Marks::decode(wparam.0, lparam.0);
            with(|daemon| daemon.recorder.send(Job::Written(marks)));
        }
        RELOAD => {
            let chosen = [None, Some(false), Some(true)].get(wparam.0).copied();
            let working = with(|daemon| daemon.reload(chosen.flatten()));
            return LRESULT(working.unwrap_or_default() as isize);
        }
        READ_FORMATS => {
            let is_missing = with(|daemon| daemon.recorder.completes_last_copy());
            return LRESULT(is_missing.unwrap_or_default() as isize);
        }
        SUSPEND => {
            for id in [KEY_PANEL, KEY_WIN_V, KEY_SEQUENCE] {
                unsafe {
                    let _ = UnregisterHotKey(Some(window), id);
                }
            }
        }
        LENT => clean_lent_files(window),
        WM_TIMER if wparam.0 == TIMER_LENT => clean_lent_files(window),
        WM_TIMER if wparam.0 == TIMER_TRAY => {
            with(|daemon| daemon.update_tray());
        }
        HINT => hint::show(Hint::decode(wparam.0, lparam.0)),
        TRAY => match lparam.0 as u32 {
            WM_LBUTTONUP => {
                with(|daemon| daemon.show_panel(&["--at-cursor"]));
            }
            WM_RBUTTONUP => tray_menu(window),
            _ => {}
        },
        RESTART | QUIT => {
            with(|daemon| daemon.restart = message == RESTART);
            unsafe {
                let _ = DestroyWindow(window);
            }
        }
        // The user logs off or shuts down. All programs are still there when Windows asks whether
        // it may go on, but none is told to close its window.
        WM_QUERYENDSESSION => {
            with(|daemon| daemon.recorder.completes_last_copy());
            return LRESULT(1);
        }
        WM_ENDSESSION if wparam.0 != 0 => {
            with(|daemon| daemon.recorder.await_last_copy());
        }
        WM_DESTROY => {
            with(|daemon| daemon.change_tray(NIM_DELETE));
            // A pinned one would stay.
            close_panel();
            unsafe {
                let _ = RemoveClipboardFormatListener(window);
                PostQuitMessage(0);
            }
        }
        _ => {
            // Explorer started, maybe not for the first time: there is no tray icon yet, and Win+V may
            // have become available.
            if with(|daemon| daemon.taskbar_created) == Some(message) {
                with(|daemon| {
                    daemon.update_tray();
                    daemon.register_shortcuts();
                });
            }
            return unsafe { DefWindowProcW(window, message, wparam, lparam) };
        }
    }
    LRESULT(0)
}

/// Deletes the files that were lent long ago, and does so again later if there are others.
fn clean_lent_files(window: HWND) {
    unsafe {
        if lend::clean() {
            // Each one that is lent begins the time anew, so it is long enough for all of them.
            let time = lend::END + Duration::from_secs(60);
            SetTimer(Some(window), TIMER_LENT, time.as_millis() as u32, None);
        } else {
            let _ = KillTimer(Some(window), TIMER_LENT);
        }
    }
}

/// A restart closes the panel, which must not happen while the user is busy with it.
fn await_no_panel() {
    while panel_window().is_some() {
        std::thread::sleep(Duration::from_millis(200));
    }
}

impl Daemon {
    /// After an update, the copy for administrator mode is replaced. Right after logging on, Windows
    /// asks for that with nothing but a button in the taskbar, which may stay unanswered for long.
    fn ask_for_permission(&mut self) {
        // The first page comes first. Its answer brings `RELOAD`.
        if !self.needs_permission || !self.settings.welcomed {
            return;
        }
        self.needs_permission = false;
        let (install, home) = (self.arguments.install.clone(), self.arguments.home());
        std::thread::spawn(move || {
            let replace_copy = || -> Result<()> {
                await_no_panel();
                // They may have changed until now.
                let settings = Settings::load(&Store::open(&home.data())?)?;
                if !settings.run_as_admin {
                    return Err("不再需要".into());
                }
                // The user may have permitted it in the settings since then.
                if !protected_program_is_current(&install) {
                    set_admin_mode(&install, true, settings.autostart)?;
                }
                // The task does it now.
                let _ = set_autostart(&install, false);
                await_no_panel();
                Ok(())
            };
            if replace_copy().is_ok() {
                tell_daemon(RESTART, 0, 0);
            } else {
                // Xuan still works, just not in windows of administrators.
                win::trim_memory();
            }
        });
    }

    fn register_shortcuts(&self) -> usize {
        let shortcuts = [
            (KEY_PANEL, self.settings.panel_shortcut),
            (KEY_SEQUENCE, self.settings.sequence_shortcut),
            (
                KEY_WIN_V,
                Shortcut {
                    modifiers: MOD_WIN.0,
                    key: VK_V.0 as u32,
                },
            ),
        ];
        let mut working = 0;
        for (id, shortcut) in shortcuts {
            unsafe {
                let _ = UnregisterHotKey(Some(self.window), id);
                if id == KEY_WIN_V && !self.settings.take_win_v {
                    continue;
                }
                // Holding the sequence shortcut must not paste everything at once.
                let modifiers = HOT_KEY_MODIFIERS(shortcut.modifiers) | MOD_NOREPEAT;
                if RegisterHotKey(Some(self.window), id, modifiers, shortcut.key).is_ok() {
                    working |= id as usize;
                }
            }
        }
        working
    }

    /// `chosen` if the user has just paused or continued recording in the settings.
    fn reload(&mut self, chosen: Option<bool>) -> usize {
        // Asked first: once it is stored, the settings that are read after that have it.
        let is_unsaved = self.recorder.has_unsaved_pause();
        let settings =
            Store::open(&self.arguments.home().data()).and_then(|store| Settings::load(&store));
        if let Ok(settings) = settings {
            let paused = self.settings.paused;
            self.settings = settings;
            if let Some(chosen) = chosen {
                self.settings.paused = chosen;
                // Again, because an earlier choice may have been stored since then or be stored later.
                self.recorder.pause(chosen);
            } else if is_unsaved {
                self.settings.paused = paused;
            }
            self.recorder.send(Job::Settings(self.settings.clone()));
            self.update_tray();
            self.ask_for_permission();
        }
        self.register_shortcuts()
    }

    fn toggle_panel(&self) {
        if panel_window().is_some() {
            close_panel();
        } else {
            self.show_panel(&[]);
        }
    }

    fn show_panel(&self, arguments: &[&str]) {
        if let Some(panel) = panel_window() {
            unsafe {
                let _ = SetForegroundWindow(panel);
                if arguments.contains(&"--settings") {
                    let _ = PostMessageW(Some(panel), OPEN_SETTINGS, WPARAM(0), LPARAM(0));
                }
            }
            return;
        }
        let Ok(program) = std::env::current_exe() else {
            return;
        };
        let child = Command::new(program)
            .arg("--panel")
            .arg(format!("--install={}", self.arguments.install.display()))
            .arg(format!("--target={}", paste::target_window().0 as isize))
            .arg(format!("--start={}", crate::arguments::now()))
            .args(
                self.arguments
                    .trace
                    .as_ref()
                    .map(|path| format!("--trace={path}")),
            )
            .args(arguments)
            .spawn();
        if let Ok(child) = child {
            // The key press gave this process the right to take the focus; pass it on.
            unsafe {
                let _ = AllowSetForegroundWindow(child.id());
            }
        }
    }

    /// Shows the tray icon as the settings say, whether or not it is there already.
    fn update_tray(&mut self) {
        let is_done = if self.settings.hide_tray_icon {
            self.change_tray(NIM_DELETE);
            true
        } else {
            self.change_tray(NIM_MODIFY) || self.change_tray(NIM_ADD)
        };
        unsafe {
            // A taskbar that is not there yet tells when it is.
            if !is_done && FindWindowW(w!("Shell_TrayWnd"), None).is_ok() {
                let time = self.tray_retry.as_millis() as u32;
                SetTimer(Some(self.window), TIMER_TRAY, time, None);
                self.tray_retry = TRAY_RETRY_LAST.min(self.tray_retry * 2);
            } else {
                let _ = KillTimer(Some(self.window), TIMER_TRAY);
                self.tray_retry = TRAY_RETRY;
            }
        }
    }

    /// Returns whether it worked. Only an icon that is there can be modified.
    fn change_tray(&self, action: NOTIFY_ICON_MESSAGE) -> bool {
        let paused = self.settings.paused;
        let mut data = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.window,
            uID: TRAY_ID,
            uCallbackMessage: TRAY,
            ..Default::default()
        };
        if action != NIM_DELETE {
            // With an icon that has a message, Windows also takes back what `open_to_messages` allows.
            data.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
        }
        let tip = if paused {
            "Xuan（已暂停记录）"
        } else {
            "Xuan"
        };
        for (target, unit) in data.szTip.iter_mut().zip(tip.encode_utf16()) {
            *target = unit;
        }
        unsafe {
            let icon = if paused { ICON_PAUSED } else { ICON };
            if let Ok(instance) = GetModuleHandleW(None)
                && let Ok(icon) = LoadImageW(
                    Some(instance.into()),
                    PCWSTR(icon as usize as *const u16),
                    IMAGE_ICON,
                    GetSystemMetrics(SM_CXSMICON),
                    GetSystemMetrics(SM_CYSMICON),
                    LR_SHARED,
                )
            {
                data.hIcon = HICON(icon.0);
            }
            Shell_NotifyIconW(action, &data).as_bool()
        }
    }

    fn toggle_pause(&mut self) {
        self.settings.paused = !self.settings.paused;
        self.recorder.pause(self.settings.paused);
        self.update_tray();
    }
}

fn tray_menu(window: HWND) {
    let Some(paused) = with(|daemon| daemon.settings.paused) else {
        return;
    };
    let choice = unsafe { choose(window, paused) };
    match choice {
        Ok(MENU_OPEN) => {
            with(|daemon| daemon.show_panel(&["--at-cursor"]));
        }
        Ok(MENU_PAUSE) => {
            with(|daemon| daemon.toggle_pause());
        }
        Ok(MENU_SETTINGS) => {
            with(|daemon| daemon.show_panel(&["--settings"]));
        }
        Ok(MENU_QUIT) => unsafe {
            let _ = DestroyWindow(window);
        },
        _ => {}
    }
}

unsafe fn choose(window: HWND, paused: bool) -> WinResult<usize> {
    unsafe {
        let menu = CreatePopupMenu()?;
        AppendMenuW(menu, MF_STRING, MENU_OPEN, w!("打开面板"))?;
        let pause = if paused {
            w!("继续记录")
        } else {
            w!("暂停记录")
        };
        AppendMenuW(menu, MF_STRING, MENU_PAUSE, pause)?;
        AppendMenuW(menu, MF_STRING, MENU_SETTINGS, w!("设置"))?;
        AppendMenuW(menu, MF_SEPARATOR, 0, None)?;
        AppendMenuW(menu, MF_STRING, MENU_QUIT, w!("退出"))?;
        SetMenuDefaultItem(menu, MENU_OPEN as u32, 0)?;
        let mut mouse = POINT::default();
        GetCursorPos(&mut mouse)?;
        // Without focus the menu would stay open when the user clicks elsewhere.
        let _ = SetForegroundWindow(window);
        let flags = TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON;
        let choice = TrackPopupMenu(menu, flags, mouse.x, mouse.y, None, window, None);
        let _ = DestroyMenu(menu);
        Ok(choice.0 as usize)
    }
}

/// Menus follow the system theme only after this call, which Windows does not document.
fn allow_dark_menus() {
    unsafe {
        const SET_PREFERRED_APP_MODE: usize = 135;
        const ALLOW_DARK: i32 = 1;
        if let Ok(library) = LoadLibraryW(w!("uxtheme.dll"))
            && let Some(function) =
                GetProcAddress(library, PCSTR(SET_PREFERRED_APP_MODE as *const u8))
        {
            let set_mode: extern "system" fn(i32) -> i32 = std::mem::transmute(function);
            set_mode(ALLOW_DARK);
        }
    }
}

/// The program that just wrote to the clipboard, as far as Windows can tell.
fn source_program() -> Option<Program> {
    // These write to the clipboard on behalf of the program the user sees.
    const HELPERS: [&str; 5] = [
        "msedgewebview2.exe",
        "runtimebroker.exe",
        "svchost.exe",
        "textinputhost.exe",
        "applicationframehost.exe",
    ];
    // This one does so for all programs on the other side of a remote desktop connection.
    const REMOTE: [&str; 1] = ["rdpclip.exe"];
    let is_one_of = |names: &[&str], path: &Path| {
        let name = path.file_name().unwrap_or_default();
        names.contains(&name.to_string_lossy().to_lowercase().as_str())
    };
    let owner = unsafe { GetClipboardOwner() }.ok();
    let owner = owner.filter(|window| !window.is_invalid()).map(process_id);
    // Some helpers end right after this, so it is held on to from here on.
    let writer = owner.and_then(Process::open);
    let writer = writer.filter(|writer| !is_one_of(&REMOTE, &writer.path));
    let is_known = writer.is_some();
    let foreground = foreground_program();
    let Some(writer) = writer.filter(|writer| !is_one_of(&HELPERS, &writer.path)) else {
        // Many programs that have no window for the clipboard are tools, but not all.
        let place = if is_known {
            Place::Front
        } else {
            Place::Unknown
        };
        return foreground.map(|path| Program {
            path,
            app: None,
            place,
        });
    };
    if foreground.is_some_and(|foreground| is_same_path(&foreground, &writer.path)) {
        return Some(Program {
            path: writer.path,
            app: None,
            place: Place::Front,
        });
    }
    Some(Program {
        app: writer.app(),
        path: writer.path,
        place: Place::Behind,
    })
}

/// The program that the user is in.
fn foreground_program() -> Option<PathBuf> {
    unsafe {
        let foreground = GetForegroundWindow();
        // Store apps are hosted in a frame that belongs to another process.
        let content = FindWindowExW(
            Some(foreground),
            None,
            w!("Windows.UI.Core.CoreWindow"),
            None,
        );
        process_path(process_id(content.unwrap_or(foreground)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_window_with_administrator_rights_hears_of_the_taskbar_before_it_has_an_icon() {
        win::with_private_clipboard(|window| {
            let taskbar_created = open_to_messages(window);
            for message in [taskbar_created, SHOW_PANEL, LENT] {
                let mut before = CHANGEFILTERSTRUCT {
                    cbSize: size_of::<CHANGEFILTERSTRUCT>() as u32,
                    ..Default::default()
                };
                unsafe {
                    ChangeWindowMessageFilterEx(window, message, MSGFLT_ALLOW, Some(&mut before))
                        .unwrap();
                }
                assert_eq!(before.ExtStatus, MSGFLTINFO_ALREADYALLOWED_FORWND);
            }
        });
    }
}
