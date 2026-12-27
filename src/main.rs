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

use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MessageBoxW};
use windows::core::{HSTRING, w};

use crate::arguments::{Action, Arguments};
use crate::settings::Settings;
use crate::store::Store;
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
    }
}

fn start(arguments: Arguments) -> Result<()> {
    let starting = Lock::acquire("Local\\XuanStart");
    if system::daemon_window().is_some() {
        if !arguments.autostart {
            system::tell_daemon(system::SHOW_PANEL, 0, 0);
        }
        return Ok(());
    }
    let settings = Settings::load(&Store::open(&arguments.home().data())?)?;
    if settings.run_as_admin && !arguments.from_task && !win::is_elevated() {
        let install = &arguments.install;
        let ready = system::protected_program_is_current(install)
            || system::set_admin_mode(install, true, settings.autostart).is_ok();
        // Without permission Xuan still works, just not in windows of administrators.
        if ready && system::run_admin_task() {
            return Ok(());
        }
    }
    daemon::run(arguments, settings, starting.ok())
}

fn uninstall(arguments: &Arguments) -> Result<()> {
    system::stop();
    lend::delete_all();
    let data = arguments.home().data();
    // Opening the store would create one.
    let settings = if store::exists(&data) {
        Settings::load(&Store::open(&data)?)?
    } else {
        Settings::default()
    };
    if settings.take_win_v {
        system::release_win_v(false)?;
    }
    system::set_autostart(&arguments.install, false)?;
    if system::admin_task_exists() {
        system::set_admin_mode(&arguments.install, false, false)?;
    }
    if arguments.delete_data {
        arguments.home().delete_data();
    }
    Ok(())
}
