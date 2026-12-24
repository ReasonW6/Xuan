//! Finding the window to paste into and sending it Ctrl+V.

use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::Graphics::Gdi::ClientToScreen;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::BOOL;

use crate::win::process_id;

/// Presses Ctrl+V while hiding modifier keys the user is still holding from the target.
pub fn send_paste() {
    let held = |key: VIRTUAL_KEY| unsafe { GetAsyncKeyState(key.0 as i32) < 0 };
    let modifiers: Vec<VIRTUAL_KEY> = [VK_LMENU, VK_RMENU, VK_LSHIFT, VK_RSHIFT, VK_LWIN, VK_RWIN]
        .into_iter()
        .filter(|key| held(*key))
        .collect();
    let control = held(VK_CONTROL);

    // Ctrl goes down before and up after the other modifiers change, because a lone Alt or Win
    // press would open a menu.
    let mut inputs = Vec::new();
    if !control {
        inputs.push(key(VK_LCONTROL, true));
    }
    inputs.extend(modifiers.iter().map(|modifier| key(*modifier, false)));
    inputs.push(key(VK_V, true));
    inputs.push(key(VK_V, false));
    inputs.extend(modifiers.iter().map(|modifier| key(*modifier, true)));
    if !control {
        inputs.push(key(VK_LCONTROL, false));
    } else if !modifiers.is_empty() {
        // Ctrl stays down, so an unassigned key separates the modifier's press and release.
        inputs.extend([key(VIRTUAL_KEY(0xe8), true), key(VIRTUAL_KEY(0xe8), false)]);
    }
    unsafe { SendInput(&inputs, size_of::<INPUT>() as i32) };
}

fn key(key: VIRTUAL_KEY, down: bool) -> INPUT {
    let extended = matches!(key, VK_RMENU | VK_LWIN | VK_RWIN);
    let mut flags = KEYBD_EVENT_FLAGS(0);
    if extended {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    if !down {
        flags |= KEYEVENTF_KEYUP;
    }
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: key,
                wScan: unsafe { MapVirtualKeyW(key.0 as u32, MAPVK_VK_TO_VSC) } as u16,
                dwFlags: flags,
                ..Default::default()
            },
        },
    }
}

/// Brings `window` to the front and waits until it is there.
pub fn focus(window: HWND) -> bool {
    unsafe {
        let _ = SetForegroundWindow(window);
        let deadline = Instant::now() + Duration::from_millis(400);
        while GetForegroundWindow() != window {
            if Instant::now() > deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        true
    }
}

/// The window the user was working in: the foreground window, or the one behind the taskbar.
pub fn target_window() -> HWND {
    unsafe {
        let foreground = GetForegroundWindow();
        if !foreground.is_invalid() && !belongs_to_shell(foreground) {
            return foreground;
        }
        first_window()
    }
}

/// The window in front of all others in which the user can work.
fn first_window() -> HWND {
    let mut found = HWND::default();
    unsafe {
        let _ = EnumWindows(Some(find_window), LPARAM((&raw mut found) as isize));
    }
    found
}

/// The window itself, or another one if it has been closed or hidden since the user went there.
pub fn still_there(window: HWND) -> HWND {
    if is_shown(window) {
        window
    } else {
        first_window()
    }
}

/// Whether there is something to see of a window. Those of Store apps can be cloaked instead of
/// hidden.
fn is_shown(window: HWND) -> bool {
    unsafe {
        let mut cloaked = 0u32;
        let _ = DwmGetWindowAttribute(window, DWMWA_CLOAKED, (&raw mut cloaked).cast(), 4);
        IsWindowVisible(window).as_bool() && !IsIconic(window).as_bool() && cloaked == 0
    }
}

unsafe extern "system" fn find_window(window: HWND, found: LPARAM) -> BOOL {
    unsafe {
        let style = WINDOW_EX_STYLE(GetWindowLongPtrW(window, GWL_EXSTYLE) as u32);
        let usable = is_shown(window)
            && !style.contains(WS_EX_TOOLWINDOW)
            && !style.contains(WS_EX_NOACTIVATE)
            && process_id(window) != std::process::id()
            && !belongs_to_shell(window);
        if usable {
            *(found.0 as *mut HWND) = window;
        }
        BOOL::from(!usable)
    }
}

/// Whether the user can be working in this window, to which they are just going on, and it did not
/// only come up on the way to another one. It may still be minimized or cloaked at that moment.
pub fn is_target(window: HWND) -> bool {
    let is_visible = unsafe { IsWindowVisible(window) }.as_bool();
    is_visible && !belongs_to_shell(window) && !closes_by_itself(&class_name(window))
}

/// Start, search, notifications and similar parts of Windows, which are gone as soon as the user
/// clicks somewhere else. Store apps are in a frame with another class.
fn closes_by_itself(class: &str) -> bool {
    matches!(class, "Windows.UI.Core.CoreWindow" | "ControlCenterWindow")
}

pub fn class_name(window: HWND) -> String {
    let mut buffer = [0; 128];
    let length = unsafe { GetClassNameW(window, &mut buffer) };
    String::from_utf16_lossy(&buffer[..length as usize])
}

fn belongs_to_shell(window: HWND) -> bool {
    matches!(
        class_name(window).as_str(),
        "Shell_TrayWnd"
            | "Shell_SecondaryTrayWnd"
            | "NotifyIconOverflowWindow"
            | "TopLevelWindowForOverflowXamlIsland"
            | "XuanDaemon"
            // Switching between windows.
            | "XamlExplorerHostIslandWindow"
            | "MultitaskingViewFrame"
            | "ForegroundStaging"
    )
}

/// Screen rectangle of the text caret in `window`, if the program reveals it.
pub fn caret(window: HWND) -> Option<RECT> {
    unsafe {
        let thread = GetWindowThreadProcessId(window, None);
        let mut info = GUITHREADINFO {
            cbSize: size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        GetGUIThreadInfo(thread, &mut info).ok()?;
        if info.hwndCaret.is_invalid() || info.rcCaret.bottom <= info.rcCaret.top {
            return None;
        }
        let mut top = POINT {
            x: info.rcCaret.left,
            y: info.rcCaret.top,
        };
        let mut bottom = POINT {
            x: info.rcCaret.right,
            y: info.rcCaret.bottom,
        };
        (ClientToScreen(info.hwndCaret, &mut top).as_bool()
            && ClientToScreen(info.hwndCaret, &mut bottom).as_bool())
        .then_some(RECT {
            left: top.x,
            top: top.y,
            right: bottom.x,
            bottom: bottom.y,
        })
    }
}

/// Like [`caret`], but also asks accessibility, which browsers and similar programs answer.
pub fn accessible_caret(window: HWND) -> Option<RECT> {
    use windows::Win32::System::Variant::VARIANT;
    use windows::Win32::UI::Accessibility::{AccessibleObjectFromWindow, IAccessible};
    use windows::core::Interface;

    if let Some(caret) = caret(window) {
        return Some(caret);
    }
    unsafe {
        if IsHungAppWindow(window).as_bool() {
            return None;
        }
        let thread = GetWindowThreadProcessId(window, None);
        let mut info = GUITHREADINFO {
            cbSize: size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        GetGUIThreadInfo(thread, &mut info).ok()?;
        let focus = if info.hwndFocus.is_invalid() {
            window
        } else {
            info.hwndFocus
        };
        let mut object = std::ptr::null_mut();
        AccessibleObjectFromWindow(focus, OBJID_CARET.0 as u32, &IAccessible::IID, &mut object)
            .ok()?;
        let object = IAccessible::from_raw(object);
        let (mut left, mut top, mut width, mut height) = (0, 0, 0, 0);
        object
            .accLocation(
                &mut left,
                &mut top,
                &mut width,
                &mut height,
                &VARIANT::from(0),
            )
            .ok()?;
        (height > 0 && (left, top) != (0, 0)).then_some(RECT {
            left,
            top,
            right: left + width,
            bottom: top + height,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parts_of_windows_that_close_by_themselves_are_no_targets() {
        assert!(closes_by_itself("Windows.UI.Core.CoreWindow"));
        assert!(!closes_by_itself("ApplicationFrameWindow"));
        assert!(!closes_by_itself("Notepad"));
        assert!(!is_target(HWND::default()));
    }
}
