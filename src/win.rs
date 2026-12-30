//! Small helpers shared by both processes.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use windows::Wdk::System::Threading::{NtQueryInformationProcess, ProcessBasicInformation};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, WAIT_ABANDONED, WAIT_OBJECT_0};
use windows::Win32::Globalization::{CP_UTF8, MultiByteToWideChar, WideCharToMultiByte};
use windows::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation};
use windows::Win32::Storage::FileSystem::{
    GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW,
};
use windows::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx,
};
use windows::Win32::System::Registry::*;
use windows::Win32::System::SystemInformation::GetTickCount;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
use windows::Win32::UI::Shell::ExtractIconExW;
use windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;
use windows::core::{HSTRING, PCWSTR, PWSTR};

pub type Error = Box<dyn std::error::Error + Send + Sync>;
pub type Result<T> = std::result::Result<T, Error>;

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |time| time.as_millis() as i64)
}

pub fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

/// Closes a kernel handle when it goes out of scope.
pub struct Handle(pub HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// Prepares the current thread for COM; calling it again is harmless.
pub fn initialize_com() {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
    }
}

pub fn process_id(window: HWND) -> u32 {
    let mut id = 0;
    unsafe { GetWindowThreadProcessId(window, Some(&mut id)) };
    id
}

/// A program that was running when this was made. It may have ended since.
pub struct Process {
    handle: Handle,
    pub path: PathBuf,
}

impl Process {
    pub fn open(id: u32) -> Option<Self> {
        unsafe {
            let handle = Handle(OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, id).ok()?);
            let mut buffer = [0u16; 1024];
            let mut length = buffer.len() as u32;
            let output = PWSTR(buffer.as_mut_ptr());
            QueryFullProcessImageNameW(handle.0, PROCESS_NAME_WIN32, output, &mut length).ok()?;
            let path = PathBuf::from(String::from_utf16_lossy(&buffer[..length as usize]));
            Some(Self { handle, path })
        }
    }

    /// The process that has started this one. It may have ended, too.
    fn parent_id(&self) -> Option<u32> {
        let mut facts = PROCESS_BASIC_INFORMATION::default();
        let size = size_of_val(&facts) as u32;
        let target = (&raw mut facts).cast();
        // A list of all processes would not have this one any more when it has ended.
        let result = unsafe {
            NtQueryInformationProcess(self.handle.0, ProcessBasicInformation, target, size, &mut 0)
        };
        result
            .is_ok()
            .then_some(facts.InheritedFromUniqueProcessId as u32)
    }

    /// The app that this is a part of, if it is another program. Such a part has no icon, is
    /// installed with the app and was started by it.
    pub fn app(&self) -> Option<PathBuf> {
        if has_icon(&self.path) {
            return None;
        }
        let app = process_path(self.parent_id()?)?;
        (is_part(&self.path, &app) && has_icon(&app)).then_some(app)
    }
}

pub fn process_path(id: u32) -> Option<PathBuf> {
    Some(Process::open(id)?.path)
}

/// Windows does not care about the case of a path, and may report either.
pub fn is_same_path(one: &Path, other: &Path) -> bool {
    lowercase(one) == lowercase(other)
}

fn lowercase(path: &Path) -> PathBuf {
    path.to_string_lossy().to_lowercase().into()
}

fn is_part(program: &Path, app: &Path) -> bool {
    let folder = app.parent().map(lowercase);
    folder.is_some_and(|folder| lowercase(program).starts_with(folder))
}

fn has_icon(program: &Path) -> bool {
    const COUNT: i32 = -1;
    unsafe { ExtractIconExW(&HSTRING::from(program.as_os_str()), COUNT, None, None, 0) > 0 }
}

unsafe fn token_is_elevated(process: HANDLE) -> Option<bool> {
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(process, TOKEN_QUERY, &mut token).ok()?;
        let token = Handle(token);
        let mut elevation = TOKEN_ELEVATION::default();
        let mut length = 0;
        GetTokenInformation(
            token.0,
            TokenElevation,
            Some((&raw mut elevation).cast()),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut length,
        )
        .ok()?;
        Some(elevation.TokenIsElevated != 0)
    }
}

pub fn is_elevated() -> bool {
    unsafe { token_is_elevated(GetCurrentProcess()).unwrap_or(false) }
}

/// Windows ignores simulated input for programs with more rights than ours.
pub fn accepts_input_from_us(window: HWND) -> bool {
    if is_elevated() {
        return true;
    }
    unsafe {
        let id = process_id(window);
        match OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, id) {
            // A process that hides its token from us runs with higher rights.
            Ok(process) => !token_is_elevated(Handle(process).0).unwrap_or(true),
            Err(_) => false,
        }
    }
}

/// Text from UTF-16, with a sign in place of what is no character. For long texts, Windows is ten
/// times as fast as the standard library.
pub fn from_wide(units: &[u16]) -> String {
    let convert = |text: Option<&mut [u8]>| unsafe {
        WideCharToMultiByte(CP_UTF8, 0, units, text, None, None) as usize
    };
    if i32::try_from(units.len()).is_ok() {
        let mut text = vec![0; convert(None)];
        if convert(Some(&mut text)) == text.len()
            && let Ok(text) = String::from_utf8(text)
        {
            return text;
        }
    }
    String::from_utf16_lossy(units)
}

/// How many units [`write_wide`] writes.
pub fn wide_length(text: &str) -> usize {
    match i32::try_from(text.len()) {
        Ok(_) => unsafe {
            MultiByteToWideChar(CP_UTF8, Default::default(), text.as_bytes(), None) as usize
        },
        Err(_) => text.encode_utf16().count(),
    }
}

/// Writes text as UTF-16, as fast as [`from_wide`] reads it.
pub fn write_wide(text: &str, units: &mut [u16]) {
    let written = match i32::try_from(text.len()) {
        Ok(_) => unsafe {
            MultiByteToWideChar(CP_UTF8, Default::default(), text.as_bytes(), Some(units)) as usize
        },
        Err(_) => 0,
    };
    if written != units.len() {
        let text = text.encode_utf16();
        units
            .iter_mut()
            .zip(text)
            .for_each(|(unit, value)| *unit = value);
    }
}

/// For how long the user has not touched mouse and keyboard.
pub fn time_since_input() -> Duration {
    let mut last = LASTINPUTINFO {
        cbSize: size_of::<LASTINPUTINFO>() as u32,
        ..Default::default()
    };
    unsafe {
        let _ = GetLastInputInfo(&mut last);
        // Both start again at zero after 49 days.
        Duration::from_millis(GetTickCount().wrapping_sub(last.dwTime).into())
    }
}

/// The product description embedded in a program, or its file name without extension.
pub fn program_name(path: &Path) -> String {
    let fallback = || {
        path.file_stem()
            .map_or_else(String::new, |name| name.to_string_lossy().into_owned())
    };
    unsafe {
        let file = HSTRING::from(path.as_os_str());
        let length = GetFileVersionInfoSizeW(&file, None);
        if length == 0 {
            return fallback();
        }
        let mut data = vec![0u8; length as usize];
        if GetFileVersionInfoW(&file, None, length, data.as_mut_ptr().cast()).is_err() {
            return fallback();
        }
        let query = |block: &str| -> Option<(*const u16, u32)> {
            let mut value = std::ptr::null_mut();
            let mut length = 0;
            let block = HSTRING::from(block);
            (VerQueryValueW(data.as_ptr().cast(), &block, &mut value, &mut length).as_bool()
                && length > 0)
                .then_some((value.cast_const().cast(), length))
        };
        let Some((language, _)) = query("\\VarFileInfo\\Translation") else {
            return fallback();
        };
        let (language, page) = (*language, *language.add(1));
        for field in ["FileDescription", "ProductName"] {
            let block = format!("\\StringFileInfo\\{language:04x}{page:04x}\\{field}");
            if let Some((text, length)) = query(&block) {
                let text =
                    String::from_utf16_lossy(std::slice::from_raw_parts(text, length as usize));
                let text = text.trim_end_matches('\0').trim();
                if !text.is_empty() {
                    return text.to_owned();
                }
            }
        }
        fallback()
    }
}

pub fn read_registry_string(key: &str, name: &str) -> Option<String> {
    unsafe {
        let (key, name) = (HSTRING::from(key), HSTRING::from(name));
        let mut length = 0;
        RegGetValueW(
            HKEY_CURRENT_USER,
            &key,
            &name,
            RRF_RT_REG_SZ,
            None,
            None,
            Some(&mut length),
        )
        .ok()
        .ok()?;
        let mut buffer = vec![0u16; length as usize / 2];
        RegGetValueW(
            HKEY_CURRENT_USER,
            &key,
            &name,
            RRF_RT_REG_SZ,
            None,
            Some(buffer.as_mut_ptr().cast()),
            Some(&mut length),
        )
        .ok()
        .ok()?;
        let end = buffer
            .iter()
            .position(|unit| *unit == 0)
            .unwrap_or(buffer.len());
        Some(String::from_utf16_lossy(&buffer[..end]))
    }
}

pub fn read_registry_bytes(key: &str, name: &str) -> Option<Vec<u8>> {
    unsafe {
        let (key, name) = (HSTRING::from(key), HSTRING::from(name));
        let flags = RRF_RT_REG_BINARY | RRF_RT_REG_DWORD;
        let mut length = 0;
        RegGetValueW(
            HKEY_CURRENT_USER,
            &key,
            &name,
            flags,
            None,
            None,
            Some(&mut length),
        )
        .ok()
        .ok()?;
        let mut buffer = vec![0u8; length as usize];
        let output = Some(buffer.as_mut_ptr().cast());
        RegGetValueW(
            HKEY_CURRENT_USER,
            &key,
            &name,
            flags,
            None,
            output,
            Some(&mut length),
        )
        .ok()
        .ok()?;
        Some(buffer)
    }
}

/// Writes a string value for the current user; `None` removes it.
pub fn write_registry_string(key: &str, name: &str, value: Option<&str>) -> Result<()> {
    unsafe {
        let mut handle = HKEY::default();
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            &HSTRING::from(key),
            None,
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            None,
            &mut handle,
            None,
        )
        .ok()?;
        let name = HSTRING::from(name);
        let result = match value {
            Some(value) => {
                let data: Vec<u8> = wide(value)
                    .iter()
                    .flat_map(|unit| unit.to_le_bytes())
                    .collect();
                RegSetValueExW(handle, &name, None, REG_SZ, Some(&data)).ok()
            }
            None => {
                let _ = RegDeleteValueW(handle, &name);
                Ok(())
            }
        };
        let _ = RegCloseKey(handle);
        Ok(result?)
    }
}

/// Tries again for a moment. Programs for backups or security can keep a file to themselves that long,
/// and Windows may not be ready right after logging on.
pub fn persist<T, E>(
    mut action: impl FnMut() -> std::result::Result<T, E>,
    may_pass: impl Fn(&E) -> bool,
) -> std::result::Result<T, E> {
    const TRIES: usize = 10;
    for _ in 1..TRIES {
        match action() {
            Err(error) if may_pass(&error) => std::thread::sleep(Duration::from_millis(100)),
            result => return result,
        }
    }
    action()
}

/// A named lock shared by the background process and the panel.
pub struct Lock(Handle);

impl Lock {
    /// Fails if another process keeps the lock for long, for somebody who waits for the result.
    pub fn acquire(name: &str) -> Result<Self> {
        Self::within(name, 10_000)
    }

    /// Does not wait at all.
    pub fn if_free(name: &str) -> Option<Self> {
        Self::within(name, 0).ok()
    }

    /// Waits as long as it takes, for what must not get lost.
    pub fn wait(name: &str) -> Result<Self> {
        Self::within(name, INFINITE)
    }

    fn within(name: &str, time: u32) -> Result<Self> {
        unsafe {
            let mutex = Handle(CreateMutexW(None, false, &HSTRING::from(name))?);
            // A process that has ended without giving it back does not need it any more.
            match WaitForSingleObject(mutex.0, time) {
                WAIT_OBJECT_0 | WAIT_ABANDONED => Ok(Self(mutex)),
                _ => Err("历史正忙，请稍后再试".into()),
            }
        }
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        unsafe {
            let _ = ReleaseMutex(self.0.0);
        }
    }
}

/// Gives memory a finished job no longer needs back to Windows.
pub fn trim_memory() {
    use windows::Win32::System::Memory::{GetProcessHeap, HEAP_FLAGS, HeapCompact};
    unsafe {
        if let Ok(heap) = GetProcessHeap() {
            HeapCompact(heap, HEAP_FLAGS(0));
        }
        let _ = SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);
    }
}

/// An empty directory for one test, reused by the next run so that they do not pile up.
#[cfg(test)]
pub fn test_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join("xuan-test").join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Runs `test` on a thread whose clipboard is separate from the user's.
#[cfg(test)]
pub fn with_private_clipboard<T: Send + 'static>(
    test: impl FnOnce(HWND) -> T + Send + 'static,
) -> T {
    use windows::Win32::System::StationsAndDesktops::*;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, HWND_MESSAGE, WINDOW_EX_STYLE, WINDOW_STYLE,
    };
    use windows::core::w;
    // Windows names the window station after the session, so these tests run one at a time, also
    // those of other processes.
    static STATION: std::sync::Mutex<bool> = std::sync::Mutex::new(false);
    let mut created = STATION.lock().unwrap_or_else(|error| error.into_inner());
    let _lock = Lock::wait("Local\\XuanTestClipboard").unwrap();
    unsafe {
        if !*created {
            const ALL_ACCESS: u32 = 0x37f;
            let station = CreateWindowStationW(PCWSTR::null(), 0, ALL_ACCESS, None).unwrap();
            SetProcessWindowStation(station).unwrap();
            *created = true;
        }
    }
    std::thread::spawn(move || unsafe {
        const DESKTOP_ALL: u32 = 0x1ff;
        let desktop = CreateDesktopW(
            w!("test"),
            None,
            None,
            Default::default(),
            DESKTOP_ALL,
            None,
        )
        .unwrap();
        SetThreadDesktop(desktop).unwrap();
        let window = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("STATIC"),
            None,
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            None,
            None,
        )
        .unwrap();
        let result = test(window);
        let _ = DestroyWindow(window);
        result
    })
    .join()
    .unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_part_of_an_app_is_told_from_other_programs_that_it_starts() {
        let app = Path::new("D:\\Apps\\Typist\\typist.exe");
        for (program, expected) in [
            ("D:\\Apps\\Typist\\helper.exe", true),
            ("d:\\apps\\typist\\resources\\helper.exe", true),
            ("D:\\Apps\\Typist 2\\helper.exe", false),
            ("D:\\Apps\\helper.exe", false),
        ] {
            assert_eq!(is_part(Path::new(program), app), expected, "{program}");
        }
    }

    #[test]
    fn a_lock_that_somebody_has_is_not_given_out_again() {
        const NAME: &str = "Local\\XuanTestLock";
        let lock = Lock::wait(NAME).unwrap();
        // A thread can have the same lock twice.
        let other = || std::thread::spawn(|| Lock::within(NAME, 50).is_ok());
        assert!(!other().join().unwrap());
        drop(lock);
        assert!(other().join().unwrap());
    }

    #[test]
    fn programs_without_an_icon_are_recognized() {
        let windows = PathBuf::from(std::env::var("SystemRoot").unwrap());
        assert!(has_icon(&windows.join("explorer.exe")));
        assert!(!has_icon(&windows.join("System32\\clip.exe")));
        assert!(!has_icon(&windows.join("missing.exe")));
    }

    #[test]
    fn the_process_that_started_another_one_is_found_even_after_that_has_ended() {
        use std::process::{Command, Stdio};
        // It takes a minute, unless it is ended.
        let mut child = Command::new("ping.exe")
            .args(["-n", "60", "127.0.0.1"])
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let process = Process::open(child.id()).unwrap();
        let before = process.parent_id();
        child.kill().unwrap();
        child.wait().unwrap();
        let ours = Some(std::process::id());
        assert_eq!((before, process.parent_id()), (ours, ours));
    }
}
