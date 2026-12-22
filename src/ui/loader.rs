//! Slow lookups on a separate thread, so the panel never waits for a disk or network drive.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};

use windows::Win32::Foundation::{HWND, LPARAM, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::DeleteObject;
use windows::Win32::UI::Shell::{
    IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_ICONONLY, SIIGBF_RESIZETOFIT,
};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;
use windows::core::HSTRING;

use super::LOADED;
use crate::clipboard::exists;
use crate::image::{self, Pixels};
use crate::win::{Result, initialize_com};

const ICON_SIZE: i32 = 96;

pub enum Request {
    /// Icon of the program with this source id.
    SourceIcon(i64, PathBuf),
    /// Icon or thumbnail of a file.
    FileIcon(PathBuf),
    /// Part of the picture of an entry: its file, the size to scale it to and the area to keep.
    Picture(i64, Vec<u8>, (u32, u32), (u32, u32, u32, u32)),
    /// Which files of an entry no longer exist.
    MissingFiles(i64, Vec<PathBuf>),
    /// Anything else that takes long; the result is passed on.
    Task(Box<dyn FnOnce() -> Done + Send>),
}

pub enum Done {
    ExplorerRestarted(Result<()>),
    AdminMode(bool, Result<()>),
}

pub enum Loaded {
    /// The icon as pixels to draw and as a file to keep.
    SourceIcon(i64, Option<(Pixels, Vec<u8>)>),
    FileIcon(PathBuf, Option<Pixels>),
    Picture(i64, Option<Pixels>),
    MissingFiles(i64, bool),
    Task(Done),
}

pub struct Loader {
    requests: Sender<Request>,
    results: Receiver<Loaded>,
}

impl Loader {
    pub fn start(window: HWND) -> Self {
        let (requests, queue) = channel();
        let (sender, results) = channel();
        let window = window.0 as isize;
        std::thread::spawn(move || {
            initialize_com();
            for request in queue {
                let result = match request {
                    Request::SourceIcon(id, path) => Loaded::SourceIcon(id, icon(&path, true).ok()),
                    Request::FileIcon(path) => {
                        let pixels = icon(&path, false).ok().map(|(pixels, _)| pixels);
                        Loaded::FileIcon(path, pixels)
                    }
                    Request::Picture(id, file, size, area) => {
                        Loaded::Picture(id, image::resize(&file, size, area).ok())
                    }
                    Request::MissingFiles(id, files) => {
                        Loaded::MissingFiles(id, !files.iter().all(|file| exists(file)))
                    }
                    Request::Task(task) => Loaded::Task(task()),
                };
                if sender.send(result).is_err() {
                    return;
                }
                unsafe {
                    let window = Some(HWND(window as *mut _));
                    let _ = PostMessageW(window, LOADED, WPARAM(0), LPARAM(0));
                }
            }
        });
        Self { requests, results }
    }

    pub fn request(&self, request: Request) {
        let _ = self.requests.send(request);
    }

    pub fn next(&self) -> Option<Loaded> {
        self.results.try_recv().ok()
    }
}

fn icon(path: &Path, icon_only: bool) -> Result<(Pixels, Vec<u8>)> {
    unsafe {
        let item: IShellItemImageFactory =
            SHCreateItemFromParsingName(&HSTRING::from(path.as_os_str()), None)?;
        let flags = if icon_only {
            SIIGBF_ICONONLY
        } else {
            SIIGBF_RESIZETOFIT
        };
        let bitmap = item.GetImage(
            SIZE {
                cx: ICON_SIZE,
                cy: ICON_SIZE,
            },
            flags,
        )?;
        let result = image::from_shell_bitmap(bitmap);
        let _ = DeleteObject(bitmap.into());
        result
    }
}
