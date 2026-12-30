#![windows_subsystem = "windows"]

mod arguments;
#[cfg(test)]
mod bench;
mod clipboard;
mod crypt;
mod daemon;
mod hint;
mod image;
mod lend;
mod paste;
mod recorder;
mod round;
mod settings;
mod store;
mod system;
mod trail;
mod ui;
mod win;

use std::path::Path;
use std::time::{Duration, Instant};

use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::WindowsAndMessaging::{
    IDYES, MB_ICONERROR, MB_ICONQUESTION, MB_SETFOREGROUND, MB_YESNO, MessageBoxW,
};
use windows::core::{HSTRING, w};

use crate::arguments::{Action, Arguments};
use crate::settings::Settings;
use crate::store::Store;
use crate::system::WinV;
use crate::win::{Lock, Result};

fn main() {
    let arguments = Arguments::parse(std::env::args().skip(1));
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    let quiet = !matches!(arguments.action, Action::Start | Action::Panel);
    if let Err(error) = run(arguments) {
        if !quiet {
            let text = HSTRING::from(format!("Xuan 无法启动：{error}"));
            unsafe { MessageBoxW(None, &text, w!("Xuan"), MB_ICONERROR) };
        }
        std::process::exit(1);
    }
}

fn run(arguments: Arguments) -> Result<()> {
    match arguments.action {
        Action::Start => start(arguments),
        Action::Panel => {
            let result = ui::run(arguments);
            lend::end();
            result
        }
        Action::InstallAdmin => {
            system::install_admin_mode(&arguments.install, &arguments.user, arguments.logon)
        }
        Action::RemoveAdmin => {
            system::remove_admin_mode(&arguments.install);
            Ok(())
        }
        Action::Quit => {
            system::stop();
            Ok(())
        }
        Action::Uninstall => uninstall(&arguments),
        Action::DeleteHistory => {
            arguments.home().delete_data();
            Ok(())
        }
        Action::ReturnWinV => return_win_v(),
    }
}

/// Explorer takes Win+V back only when it starts. Until then nothing at all would happen when the user
/// presses it after Xuan is gone.
fn return_win_v() -> Result<()> {
    let text = match system::win_v() {
        WinV::Works => return Ok(()),
        WinV::Waits => w!(
            "系统剪贴板的 Win+V 要重启资源管理器才能恢复。现在重启吗？\n\n\
             任务栏会闪一下，打开的文件夹窗口会关闭。选择“否”，就在下次登录后恢复。"
        ),
        // Nobody knows who has done that: a Xuan whose history is gone, or another program.
        WinV::IsLost => w!(
            "系统剪贴板的 Win+V 被关闭了，现在按下去没有反应。要恢复吗？\n\n\
             需要重启资源管理器：任务栏会闪一下，打开的文件夹窗口会关闭。选择“否”，就一直没有反应。"
        ),
    };
    let style = MB_YESNO | MB_ICONQUESTION | MB_SETFOREGROUND;
    if unsafe { MessageBoxW(None, text, w!("Xuan"), style) } == IDYES {
        system::release_win_v(false)?;
        system::restart_explorer()?;
    }
    Ok(())
}

/// Right after logging on, other drives than that of Windows may not be there yet.
fn await_drive(folder: &Path) -> Result<()> {
    const LONGEST: Duration = Duration::from_secs(60);
    let drive = folder.ancestors().last().unwrap_or(folder);
    let start = Instant::now();
    while !drive.exists() {
        // To ask for a computer in the network can take ten seconds each time.
        if start.elapsed() > LONGEST {
            return Err(format!("找不到 {}", drive.display()).into());
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    Ok(())
}

fn start(arguments: Arguments) -> Result<()> {
    if arguments.autostart {
        await_drive(&arguments.install)?;
        // Without permission to delete it, the task of administrator mode outlives Xuan.
        if arguments.from_task && !arguments.install.join("xuan.exe").exists() {
            return Ok(());
        }
        // After an update the task still starts the copy of the version before. Whether or not the user
        // lets the new one replace it, the new one is what runs, unless it cannot.
        if arguments.from_task
            && system::is_outdated_copy(&arguments.install)
            && system::start_installed(&arguments.install).is_ok()
        {
            return Ok(());
        }
        await_drive(&arguments.home().data())?;
    }
    let starting = Lock::acquire("Local\\XuanStart");
    if system::daemon_window().is_some() {
        if !arguments.autostart {
            system::ask_for_panel();
        }
        return Ok(());
    }
    let settings = Settings::load(&Store::open(&arguments.home().data())?)?;
    let mut needs_permission = false;
    if settings.run_as_admin && !arguments.from_task && !win::is_elevated() {
        if !system::protected_program_is_current(&arguments.install) {
            needs_permission = true;
        } else if system::run_admin_task() {
            return Ok(());
        }
    }
    daemon::run(arguments, settings, starting.ok(), needs_permission)
}

fn uninstall(arguments: &Arguments) -> Result<()> {
    system::stop();
    lend::delete_all();
    let (install, data) = (&arguments.install, arguments.home().data());
    let has_win_v = || -> Result<bool> {
        if !store::is_ready(&data) {
            return Err("无法读取历史".into());
        }
        let store = Store::open(&data)?;
        let settings = Settings::load(&store)?;
        // Also if it is to be deleted: the user may still decide to keep Xuan.
        settings.begin_anew(&store)?;
        Ok(settings.take_win_v)
    };
    // If there is a history that cannot be read, Win+V may well have been taken. Opening one that is
    // not there would create it.
    let has_win_v = if store::exists(&data) {
        has_win_v().unwrap_or(true)
    } else {
        arguments.home().is_out_of_reach()
    };
    // Each of them is done even if one before has failed.
    let undone = [
        if has_win_v {
            system::release_win_v(false)
        } else {
            Ok(())
        },
        system::set_autostart(install, false),
        if system::admin_task_exists() {
            system::set_admin_mode(install, false, false)
        } else {
            Ok(())
        },
    ];
    // Otherwise the installer asks whether to go on, and only then calls for `DeleteHistory`.
    undone.into_iter().collect::<Result<()>>()?;
    if arguments.delete_data {
        arguments.home().delete_data();
    }
    Ok(())
}
