//! Integration with Windows: the Win+V key, starting with Windows and running as administrator.

use std::os::windows::io::IntoRawHandle;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{
    ERROR_SERVICE_DISABLED, HANDLE, HWND, LPARAM, WAIT_OBJECT_0, WPARAM,
};
use windows::Win32::Security::{
    DuplicateTokenEx, GetTokenInformation, SecurityImpersonation, TOKEN_ADJUST_DEFAULT,
    TOKEN_ADJUST_SESSIONID, TOKEN_ASSIGN_PRIMARY, TOKEN_DUPLICATE, TOKEN_ELEVATION_TYPE,
    TOKEN_QUERY, TokenElevationType, TokenElevationTypeFull, TokenPrimary,
};
use windows::Win32::System::Threading::{
    CREATE_PROCESS_LOGON_FLAGS, CreateProcessWithTokenW, GetExitCodeProcess, INFINITE, OpenProcess,
    OpenProcessToken, PROCESS_CREATION_FLAGS, PROCESS_INFORMATION,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE, STARTUPINFOW,
    TerminateProcess, WaitForSingleObject,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    MOD_NOREPEAT, MOD_WIN, RegisterHotKey, UnregisterHotKey, VK_V,
};
use windows::Win32::UI::Shell::{SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, PCWSTR, PWSTR, w};

use crate::win::*;

const ADVANCED: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\Advanced";
const DISABLED_KEYS: &str = "DisabledHotkeys";
const RUN: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
const NAME: &str = "Xuan";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Messages other Xuan processes send to the background window.
pub const SHOW_PANEL: u32 = WM_APP + 1;
/// Settings changed. The first parameter is 1 if the user has just chosen there to continue recording,
/// and 2 to pause it. The answer has bit 1 set if the panel shortcut works, bit 2 for Win+V and bit 4
/// for sequential paste.
pub const RELOAD: u32 = WM_APP + 2;
pub const QUIT: u32 = WM_APP + 3;
/// Start again, with or without administrator rights as the settings say.
pub const RESTART: u32 = WM_APP + 4;
/// Release all shortcuts until the next [`RELOAD`], while the user records a new one.
pub const SUSPEND: u32 = WM_APP + 6;
/// Show a hint next to the caret, see `hint::Hint`.
pub const HINT: u32 = WM_APP + 5;
/// Read what the last copy still has to get. The answer is 1 until the history has all of it.
pub const READ_FORMATS: u32 = WM_APP + 7;
/// The panel has written something to the clipboard, which the parameters tell as `trail::Marks`.
pub const WRITTEN: u32 = WM_APP + 8;
/// A picture was lent to another program as a file, which has to be deleted later.
pub const LENT: u32 = WM_APP + 9;
/// How long a program gets to make the formats of its copy when somebody waits for them.
const MAKING: Duration = Duration::from_secs(5);

pub const DAEMON_CLASS: PCWSTR = w!("XuanDaemon");
pub const PANEL_CLASS: PCWSTR = w!("XuanPanel");
/// Tells the panel that the history or the pause changed.
pub const REFRESH: u32 = WM_APP + 1;
/// Asks an open panel to show the settings. The number before belongs to the panel itself.
pub const OPEN_SETTINGS: u32 = WM_APP + 3;

/// Lets an open panel show what changed.
pub fn refresh_panel() {
    unsafe {
        if let Some(panel) = panel_window() {
            let _ = PostMessageW(Some(panel), REFRESH, WPARAM(0), LPARAM(0));
        }
    }
}

pub fn panel_window() -> Option<HWND> {
    unsafe { FindWindowW(PANEL_CLASS, None).ok() }
}

/// Closes an open panel. It asks first if a change would be lost.
pub fn close_panel() {
    if let Some(panel) = panel_window() {
        unsafe {
            let _ = PostMessageW(Some(panel), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    }
}

pub fn daemon_window() -> Option<HWND> {
    unsafe { FindWindowW(DAEMON_CLASS, None).ok() }
}

/// Lets the background process open the panel. The user has just started this program, so it may
/// take the focus. The background process may not, unless it is given that right.
pub fn ask_for_panel() {
    if let Some(window) = daemon_window() {
        unsafe {
            let _ = AllowSetForegroundWindow(process_id(window));
        }
        tell_daemon(SHOW_PANEL, 0, 0);
    }
}

pub fn tell_daemon(message: u32, wparam: usize, lparam: isize) {
    if let Some(window) = daemon_window() {
        unsafe {
            let _ = PostMessageW(Some(window), message, WPARAM(wparam), LPARAM(lparam));
        }
    }
}

/// Waits until the last copy is in the history with all of its formats, which can take long to make.
/// Whatever is written to the clipboard takes their place, and could not even be written while the
/// background process reads them.
pub fn complete_last_copy() {
    let start = Instant::now();
    let is_missing = || {
        let window = daemon_window()?;
        let mut answer = 0;
        let (flags, time) = (SMTO_ABORTIFHUNG, 1000);
        let (none, answered) = (LPARAM(0), Some(&raw mut answer));
        unsafe {
            SendMessageTimeoutW(window, READ_FORMATS, WPARAM(0), none, flags, time, answered)
        };
        (answer != 0).then_some(())
    };
    while start.elapsed() < MAKING && is_missing().is_some() {
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Asks the background process to read the settings again and returns its answer.
pub fn reload_daemon() -> Option<usize> {
    send_reload(None)
}

/// The same after the user has chosen whether recording is paused.
pub fn reload_pause(paused: bool) -> Option<usize> {
    send_reload(Some(paused))
}

fn send_reload(paused: Option<bool>) -> Option<usize> {
    let window = daemon_window()?;
    let mut answer = 0;
    let result = unsafe {
        SendMessageTimeoutW(
            window,
            RELOAD,
            WPARAM(paused.map_or(0, |paused| 1 + usize::from(paused))),
            LPARAM(0),
            SMTO_ABORTIFHUNG,
            3000,
            Some(&mut answer),
        )
    };
    (result.0 != 0).then_some(answer)
}

/// Asks the background process and an open panel to end and waits until they have. Their files
/// can be replaced or deleted then.
pub fn stop() {
    let process = |window: Option<HWND>| unsafe {
        let process = OpenProcess(PROCESS_SYNCHRONIZE, false, process_id(window?));
        process.ok().map(Handle)
    };
    let (daemon, panel) = (process(daemon_window()), process(panel_window()));
    if daemon_window().is_none() {
        close_panel();
    }
    for _ in 0..50 {
        if daemon_window().is_some() {
            // It closes the panel as well.
            tell_daemon(QUIT, 0, 0);
        } else if panel_window().is_none() {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    // Their windows are gone earlier than their hold on the files. The background process may still
    // have to write a large copy to the history.
    let daemon = daemon.filter(|_| daemon_window().is_none());
    let panel = panel.filter(|_| panel_window().is_none());
    for (process, time) in [(daemon, 10_000), (panel, 2000)] {
        if let Some(process) = process {
            unsafe { WaitForSingleObject(process.0, time) };
        }
    }
    // A panel that was closed just before has no window any more to find it by, but its threads take
    // up to 0.3 s to end.
    std::thread::sleep(Duration::from_millis(500));
}

fn without_v(keys: &str) -> String {
    keys.chars()
        .filter(|key| !key.eq_ignore_ascii_case(&'v'))
        .collect()
}

/// Makes Explorer give up or take back Win+V the next time it starts. Other keys stay as they are.
pub fn release_win_v(release: bool) -> Result<()> {
    let current = read_registry_string(ADVANCED, DISABLED_KEYS).unwrap_or_default();
    let mut keys = without_v(&current);
    if release {
        keys.push('V');
    }
    write_registry_string(ADVANCED, DISABLED_KEYS, (!keys.is_empty()).then_some(&keys))
}

/// What happens to somebody who presses Win+V when Xuan does not have it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum WinV {
    /// Explorer or another program has it.
    Works,
    /// Nobody has it. Explorer will take it back the next time it starts.
    Waits,
    /// Nobody has it, and Explorer was told to leave it alone.
    IsLost,
}

pub fn win_v() -> WinV {
    const ANY: i32 = 1;
    let is_free = unsafe {
        let is_free = RegisterHotKey(None, ANY, MOD_WIN | MOD_NOREPEAT, VK_V.0.into()).is_ok();
        if is_free {
            let _ = UnregisterHotKey(None, ANY);
        }
        is_free
    };
    let keys = read_registry_string(ADVANCED, DISABLED_KEYS).unwrap_or_default();
    win_v_with(is_free, &keys)
}

fn win_v_with(is_free: bool, disabled: &str) -> WinV {
    match (is_free, without_v(disabled) == disabled) {
        (false, _) => WinV::Works,
        (true, true) => WinV::Waits,
        (true, false) => WinV::IsLost,
    }
}

/// Ends the desktop shell; Windows starts it again by itself.
pub fn restart_explorer() -> Result<()> {
    unsafe {
        let shell = || FindWindowW(w!("Shell_TrayWnd"), None).ok();
        let Some(window) = shell() else { return Ok(()) };
        let process = Handle(OpenProcess(PROCESS_TERMINATE, false, process_id(window))?);
        TerminateProcess(process.0, 1)?;
        std::thread::sleep(Duration::from_millis(500));
        for _ in 0..60 {
            if shell().is_some() {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        // Started from here it would inherit administrator rights, so that case is left alone.
        if !is_elevated() {
            Command::new("explorer.exe").spawn()?;
        }
        Ok(())
    }
}

fn program() -> Result<PathBuf> {
    Ok(std::env::current_exe()?)
}

/// Starts Xuan with Windows through the registry. In administrator mode the task does that.
pub fn set_autostart(install: &Path, enabled: bool) -> Result<()> {
    let command = format!("\"{}\" --autostart", install.join("xuan.exe").display());
    write_registry_string(RUN, NAME, enabled.then_some(&command))
}

/// Opens a file, folder or link without passing administrator rights on.
pub fn open(target: &str) {
    let _ = Command::new("explorer.exe")
        .raw_arg(format!("\"{}\"", target.replace('"', "%22")))
        .spawn();
}

pub fn show_in_folder(file: &Path) {
    let _ = Command::new("explorer.exe")
        .raw_arg(format!("/select,\"{}\"", file.display()))
        .spawn();
}

/// Where the program runs from in administrator mode: only administrators can change files there.
fn protected_program(install: &Path) -> PathBuf {
    let root =
        std::env::var_os("ProgramFiles").map_or_else(|| "C:\\Program Files".into(), PathBuf::from);
    if install.starts_with(&root) {
        install.join("xuan.exe")
    } else {
        root.join("Xuan Admin\\xuan.exe")
    }
}

/// Tells beside the protected program for which folder the task was made. The task itself cannot be
/// read reliably, because its description arrives in the code page of the console.
fn task_folder(program: &Path) -> PathBuf {
    program.with_file_name("task-folder.txt")
}

/// Whether the protected copy is the same program as this one, and was made for the same folder. The
/// task would look in vain for a folder that was moved.
pub fn protected_program_is_current(install: &Path) -> bool {
    let program = protected_program(install);
    let content = |path: &Path| std::fs::read(path).ok();
    let ours = content(&install.join("xuan.exe"));
    ours.is_some() && ours == content(&program) && is_task_for(&program, install)
}

/// Whether this program, which the task has started, was left behind by an update. To replace it takes
/// permission, for which the installed one asks.
pub fn is_outdated_copy(install: &Path) -> bool {
    program().is_ok_and(|program| differs(&program, &install.join("xuan.exe")))
}

fn differs(program: &Path, installed: &Path) -> bool {
    match (std::fs::read(program), std::fs::read(installed)) {
        (Ok(program), Ok(installed)) => program != installed,
        _ => false,
    }
}

/// Starts the installed program from the protected copy, but without its administrator rights:
/// everybody could have put another program in that place. Fails if it does not run then, because it
/// is damaged or not allowed to, so that this one can go on.
pub fn start_installed(install: &Path) -> Result<()> {
    // It may have to wait a minute for the drive with its data.
    const LONGEST: Duration = Duration::from_secs(90);
    let program = install.join("xuan.exe");
    let process = if is_elevated() {
        match start_with(&desktop_token()?, &program) {
            Ok(process) => Some(process),
            // Explorer does it without the service that this takes, but tells nothing about it.
            Err(error) if error.code() == ERROR_SERVICE_DISABLED.to_hresult() => {
                open(&program.to_string_lossy());
                None
            }
            Err(error) => return Err(error.into()),
        }
    } else {
        let process = Command::new(program).arg("--autostart").spawn()?;
        Some(Handle(HANDLE(process.into_raw_handle())))
    };
    let start = Instant::now();
    // Often, because the task cannot be started again before this process has ended.
    while daemon_window().is_none() {
        let has_ended = process
            .as_ref()
            .is_some_and(|process| unsafe { WaitForSingleObject(process.0, 0) } == WAIT_OBJECT_0);
        if has_ended || start.elapsed() > LONGEST {
            return Err("新版本没有启动".into());
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    Ok(())
}

/// The rights of the desktop, which are those of the user without the ones of an administrator.
fn desktop_token() -> Result<Handle> {
    // The task can be faster than the desktop.
    const LONGEST: Duration = Duration::from_secs(60);
    let start = Instant::now();
    let shell = loop {
        let shell = unsafe { GetShellWindow() };
        if !shell.is_invalid() {
            break shell;
        }
        if start.elapsed() > LONGEST {
            return Err("桌面没有启动".into());
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    unsafe {
        let access = PROCESS_QUERY_LIMITED_INFORMATION;
        let process = Handle(OpenProcess(access, false, process_id(shell))?);
        let mut token = HANDLE::default();
        OpenProcessToken(process.0, TOKEN_QUERY | TOKEN_DUPLICATE, &mut token)?;
        let token = Handle(token);
        let mut kind = TOKEN_ELEVATION_TYPE::default();
        let size = size_of::<TOKEN_ELEVATION_TYPE>() as u32;
        let (result, mut length) = (Some((&raw mut kind).cast()), 0);
        GetTokenInformation(token.0, TokenElevationType, result, size, &mut length)?;
        // Without User Account Control there is only one kind of rights, and it is not this one.
        if kind == TokenElevationTypeFull {
            return Err("桌面以管理员身份运行".into());
        }
        let access = TOKEN_QUERY
            | TOKEN_DUPLICATE
            | TOKEN_ASSIGN_PRIMARY
            | TOKEN_ADJUST_DEFAULT
            | TOKEN_ADJUST_SESSIONID;
        let (level, mut primary) = (SecurityImpersonation, HANDLE::default());
        DuplicateTokenEx(token.0, access, None, level, TokenPrimary, &mut primary)?;
        Ok(Handle(primary))
    }
}

fn start_with(token: &Handle, program: &Path) -> windows::core::Result<Handle> {
    let file = HSTRING::from(program.as_os_str());
    let folder = program.parent().unwrap_or(program);
    let folder = HSTRING::from(folder.as_os_str());
    let mut command = wide(&format!("\"{}\" --autostart", program.display()));
    let start = STARTUPINFOW {
        cb: size_of::<STARTUPINFOW>() as u32,
        ..Default::default()
    };
    let mut started = PROCESS_INFORMATION::default();
    unsafe {
        CreateProcessWithTokenW(
            token.0,
            CREATE_PROCESS_LOGON_FLAGS::default(),
            &file,
            Some(PWSTR(command.as_mut_ptr())),
            PROCESS_CREATION_FLAGS::default(),
            None,
            &folder,
            &start,
            &mut started,
        )?;
    }
    drop(Handle(started.hThread));
    Ok(Handle(started.hProcess))
}

fn is_task_for(program: &Path, install: &Path) -> bool {
    let folder = std::fs::read_to_string(task_folder(program));
    folder.is_ok_and(|folder| is_same_path(Path::new(&folder), install))
}

fn task_scheduler(arguments: &[&str]) -> bool {
    Command::new("schtasks.exe")
        .args(arguments)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .is_ok_and(|output| output.status.success())
}

pub fn admin_task_exists() -> bool {
    task_scheduler(&["/query", "/tn", NAME])
}

/// Starts Xuan with administrator rights without asking the user again.
pub fn run_admin_task() -> bool {
    task_scheduler(&["/run", "/tn", NAME])
}

/// Installs or updates administrator mode. Needs administrator rights.
pub fn install_admin_mode(install: &Path, user: &str, autostart: bool) -> Result<()> {
    let target = protected_program(install);
    let source = program()?;
    if source != target {
        std::fs::create_dir_all(target.parent().ok_or("路径无效")?)?;
        replace_program(&source, &target)?;
    }
    let description = task_description(&target, install, user, autostart);
    let file = target.with_file_name("task.xml");
    let data: Vec<u8> = [0xfeff]
        .into_iter()
        .chain(description.encode_utf16())
        .flat_map(u16::to_le_bytes)
        .collect();
    std::fs::write(&file, data)?;
    let created = task_scheduler(&[
        "/create",
        "/f",
        "/tn",
        NAME,
        "/xml",
        &file.to_string_lossy(),
    ]);
    let _ = std::fs::remove_file(&file);
    if created {
        std::fs::write(task_folder(&target), install.to_string_lossy().as_bytes())?;
        Ok(())
    } else {
        Err("无法创建计划任务".into())
    }
}

fn replace_program(source: &Path, target: &Path) -> Result<()> {
    // A running program cannot be overwritten, but it can be renamed.
    let old = target.with_extension("old");
    let _ = std::fs::remove_file(&old);
    let _ = std::fs::rename(target, &old);
    if let Err(error) = std::fs::copy(source, target) {
        // The task still starts this one.
        let _ = std::fs::remove_file(target);
        let _ = std::fs::rename(&old, target);
        return Err(error.into());
    }
    let _ = std::fs::remove_file(&old);
    Ok(())
}

/// Undoes [`install_admin_mode`]. Needs administrator rights.
pub fn remove_admin_mode(install: &Path) {
    task_scheduler(&["/delete", "/f", "/tn", NAME]);
    let program = protected_program(install);
    let _ = std::fs::remove_file(task_folder(&program));
    if program.parent() != Some(install) {
        delete_later(&program, 4);
    }
}

/// Deletes a program that may still be running, and its folder, after some seconds. By then there may
/// be a new one in its place, which has to stay.
fn delete_later(program: &Path, seconds: u32) {
    let removed = program.with_extension("removed");
    let (Some(folder), Ok(())) = (program.parent(), std::fs::rename(program, &removed)) else {
        return;
    };
    // `replace_program` leaves one that was still running then.
    let old = program.with_extension("old");
    let _ = Command::new("cmd.exe")
        .raw_arg(format!(
            "/c ping -n {} 127.0.0.1 >nul & del /f /q \"{}\" \"{}\" & rd \"{}\"",
            seconds + 1,
            removed.display(),
            old.display(),
            folder.display()
        ))
        .current_dir("C:\\")
        .creation_flags(CREATE_NO_WINDOW)
        .spawn();
}

fn task_description(program: &Path, install: &Path, user: &str, autostart: bool) -> String {
    let escape = |text: &str| {
        text.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
            .replace('"', "&quot;")
    };
    let user = escape(user);
    let program = escape(&program.to_string_lossy());
    let arguments = escape(&format!(
        "--autostart --from-task \"--install={}\"",
        install.display()
    ));
    let trigger = if autostart {
        format!("<LogonTrigger><Enabled>true</Enabled><UserId>{user}</UserId></LogonTrigger>")
    } else {
        String::new()
    };
    format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <Triggers>{trigger}</Triggers>
  <Principals><Principal id="Author">
    <UserId>{user}</UserId><LogonType>InteractiveToken</LogonType><RunLevel>HighestAvailable</RunLevel>
  </Principal></Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <Priority>5</Priority>
  </Settings>
  <Actions Context="Author"><Exec>
    <Command>{program}</Command><Arguments>{arguments}</Arguments>
  </Exec></Actions>
</Task>"#
    )
}

pub fn current_user() -> String {
    let variable = |name| std::env::var(name).unwrap_or_default();
    format!("{}\\{}", variable("USERDOMAIN"), variable("USERNAME"))
}

/// Runs this program with administrator rights and waits for it. `false` if the user declined.
pub fn run_elevated(arguments: &str) -> bool {
    unsafe {
        let Ok(program) = program() else { return false };
        let (file, arguments) = (HSTRING::from(program.as_os_str()), HSTRING::from(arguments));
        let mut info = SHELLEXECUTEINFOW {
            cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOCLOSEPROCESS,
            lpVerb: w!("runas"),
            lpFile: PCWSTR(file.as_ptr()),
            lpParameters: PCWSTR(arguments.as_ptr()),
            nShow: SW_HIDE.0,
            ..Default::default()
        };
        if ShellExecuteExW(&mut info).is_err() || info.hProcess.is_invalid() {
            return false;
        }
        let process = Handle(info.hProcess);
        WaitForSingleObject(process.0, INFINITE);
        let mut code = 1;
        GetExitCodeProcess(process.0, &mut code).is_ok() && code == 0
    }
}

/// Turns administrator mode on or off, asking for permission if necessary.
pub fn set_admin_mode(install: &Path, enabled: bool, autostart: bool) -> Result<()> {
    if is_elevated() {
        if enabled {
            return install_admin_mode(install, &current_user(), autostart);
        }
        remove_admin_mode(install);
        return Ok(());
    }
    // Windows may ask with nothing but a button in the taskbar. If it asked twice, the last answer
    // would decide, whatever the user has chosen last.
    let _asking = Lock::if_free("Local\\XuanPermission")
        .ok_or("Windows 还在等你答复上一个权限请求，请看看任务栏")?;
    let action = match (enabled, autostart) {
        (false, _) => "--remove-admin",
        (true, false) => "--install-admin",
        (true, true) => "--install-admin --logon",
    };
    let arguments = format!(
        "{action} \"--install={}\" \"--user={}\"",
        install.display(),
        current_user()
    );
    if run_elevated(&arguments) {
        Ok(())
    } else {
        Err("没有获得管理员权限".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_v_is_changed_in_the_disabled_keys() {
        assert_eq!(without_v("SVq"), "Sq");
        assert_eq!(without_v("v"), "");
    }

    #[test]
    fn win_v_waits_for_explorer_only_if_explorer_may_have_it() {
        assert_eq!(win_v_with(false, "V"), WinV::Works);
        assert_eq!(win_v_with(false, ""), WinV::Works);
        assert_eq!(win_v_with(true, "S"), WinV::Waits);
        assert_eq!(win_v_with(true, "SV"), WinV::IsLost);
    }

    #[test]
    fn a_copy_is_outdated_only_if_the_installed_program_is_another_one() {
        let folder = test_dir("system-outdated");
        let (copy, installed) = (folder.join("copy.exe"), folder.join("xuan.exe"));
        std::fs::write(&copy, "before").unwrap();
        // Without the installed one there is nothing to start in its place.
        assert!(!differs(&copy, &installed));
        std::fs::write(&installed, "before").unwrap();
        assert!(!differs(&copy, &installed));
        std::fs::write(&installed, "after!").unwrap();
        assert!(differs(&copy, &installed));
        assert!(!differs(&installed, &installed));
    }

    #[test]
    fn what_is_installed_again_stays_when_the_old_program_is_deleted() {
        let folder = test_dir("system-delete-later");
        let programs = ["gone", "again"].map(|name| folder.join(name).join("xuan.exe"));
        for program in &programs {
            std::fs::create_dir_all(program.parent().unwrap()).unwrap();
            std::fs::write(program, "before").unwrap();
            std::fs::write(program.with_extension("old"), "even before").unwrap();
            delete_later(program, 1);
            assert!(!program.exists());
        }
        let [gone, again] = &programs;
        std::fs::write(again, "after").unwrap();
        let start = Instant::now();
        while gone.parent().unwrap().exists() || again.with_extension("removed").exists() {
            assert!(start.elapsed() < Duration::from_secs(20));
            std::thread::sleep(Duration::from_millis(50));
        }
        assert_eq!(std::fs::read(again).unwrap(), b"after");
    }

    #[test]
    fn a_program_that_cannot_be_replaced_stays() {
        let folder = test_dir("system-replace");
        let (new, target) = (folder.join("new.exe"), folder.join("xuan.exe"));
        std::fs::write(&target, "before").unwrap();
        assert!(replace_program(&new, &target).is_err());
        assert_eq!(std::fs::read(&target).unwrap(), b"before");
        std::fs::write(&new, "after").unwrap();
        replace_program(&new, &target).unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"after");
        assert!(!target.with_extension("old").exists());
    }

    #[test]
    fn a_task_does_not_count_for_a_folder_that_was_moved() {
        let program = test_dir("system-task").join("xuan.exe");
        let install = Path::new("D:\\软件\\Xuan");
        assert!(!is_task_for(&program, install));
        std::fs::write(task_folder(&program), install.to_string_lossy().as_bytes()).unwrap();
        assert!(is_task_for(&program, install));
        assert!(is_task_for(&program, Path::new("d:\\软件\\xuan")));
        assert!(!is_task_for(&program, Path::new("E:\\Xuan")));
    }

    #[test]
    fn task_description_escapes_paths() {
        let text = task_description(
            Path::new("C:\\a&b\\xuan.exe"),
            Path::new("D:\\x"),
            "PC\\me",
            true,
        );
        assert!(text.contains("<Command>C:\\a&amp;b\\xuan.exe</Command>"));
        assert!(text.contains("&quot;--install=D:\\x&quot;"));
        assert!(text.contains("<LogonTrigger>"));
        assert!(
            !task_description(Path::new("a"), Path::new("b"), "c", false).contains("LogonTrigger")
        );
    }
}
