//! Command line of the different processes Xuan consists of.

use std::path::PathBuf;

use windows::Win32::Foundation::HWND;
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};

use crate::settings::Home;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Action {
    /// Run in the background, or open the panel if that is already happening.
    #[default]
    Start,
    Panel,
    /// The next ones are used by Xuan itself and by the installer.
    InstallAdmin,
    RemoveAdmin,
    Quit,
    /// Undo all changes to Windows before the files are removed.
    Uninstall,
    /// The rest of that, if the user goes on although something could not be undone.
    DeleteHistory,
    /// Offer to restart Explorer if Win+V does nothing until then.
    ReturnWinV,
}

#[derive(Clone, Debug, Default)]
pub struct Arguments {
    pub action: Action,
    /// Folder the program was installed to; differs from the running program in administrator mode.
    pub install: PathBuf,
    /// Started by Windows and not by the user.
    pub autostart: bool,
    /// Started by the administrator task, so it must not be started again.
    pub from_task: bool,
    /// Part of uninstalling: the history goes as well.
    pub delete_data: bool,
    pub settings: bool,
    pub at_cursor: bool,
    /// Window to paste into.
    pub target: isize,
    pub user: String,
    pub logon: bool,
    /// Performance counter when the shortcut was pressed.
    pub start: i64,
    /// File that receives timing information.
    pub trace: Option<String>,
}

impl Arguments {
    pub fn parse(arguments: impl Iterator<Item = String>) -> Self {
        let install = std::env::current_exe()
            .ok()
            .and_then(|path| path.parent().map(PathBuf::from))
            .unwrap_or_default();
        let mut result = Self {
            install,
            start: now(),
            ..Default::default()
        };
        for argument in arguments {
            let (name, value) = argument.split_once('=').unwrap_or((&argument, ""));
            match name {
                "--panel" => result.action = Action::Panel,
                "--install-admin" => result.action = Action::InstallAdmin,
                "--remove-admin" => result.action = Action::RemoveAdmin,
                "--quit" => result.action = Action::Quit,
                "--uninstall" => result.action = Action::Uninstall,
                "--delete-history" => result.action = Action::DeleteHistory,
                "--return-win-v" => result.action = Action::ReturnWinV,
                "--install" => result.install = value.into(),
                "--autostart" => result.autostart = true,
                "--from-task" => result.from_task = true,
                "--delete-data" => result.delete_data = true,
                "--settings" => result.settings = true,
                "--at-cursor" => result.at_cursor = true,
                "--target" => result.target = value.parse().unwrap_or(0),
                "--user" => result.user = value.to_owned(),
                "--logon" => result.logon = true,
                "--start" => result.start = value.parse().unwrap_or(result.start),
                "--trace" => result.trace = Some(value.to_owned()),
                _ => {}
            }
        }
        result
    }

    pub fn home(&self) -> Home {
        Home::new(&self.install)
    }

    pub fn target(&self) -> HWND {
        HWND(self.target as *mut _)
    }

    /// Writes how long after the shortcut `event` happened, if tracing is on.
    pub fn trace(&self, event: &str) {
        use std::io::Write;
        let Some(path) = &self.trace else { return };
        let mut frequency = 0;
        unsafe {
            let _ = QueryPerformanceFrequency(&mut frequency);
        }
        let elapsed = (now() - self.start) as f64 * 1000.0 / frequency.max(1) as f64;
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
        {
            let _ = writeln!(file, "{elapsed:7.1} ms  {event}");
        }
    }
}

pub fn now() -> i64 {
    let mut value = 0;
    unsafe {
        let _ = QueryPerformanceCounter(&mut value);
    }
    value
}
