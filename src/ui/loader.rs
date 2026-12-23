//! Slow lookups on a separate thread, so the panel never waits for a disk or network drive.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};

use windows::Win32::Foundation::{HWND, LPARAM, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::DeleteObject;
use windows::Win32::System::Com::IStream;
use windows::Win32::UI::Shell::{
    IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF, SIIGBF_ICONONLY,
    SIIGBF_RESIZETOFIT, SIIGBF_THUMBNAILONLY,
};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;
use windows::core::HSTRING;

use super::LOADED;
use crate::clipboard::{Content, Refusal, exists, is_on_network, is_too_large, read_picture};
use crate::image::{self, Pixels};
use crate::store::{Kind, Limit, NewEntry};
use crate::win::{Result, initialize_com};

const ICON_SIZE: i32 = 96;
/// Pictures are shown larger than icons.
const PICTURE_SIZE: i32 = 256;
/// As wide as the small versions in the history.
const THUMBNAIL_SIZE: i32 = 712;

/// Where a complete picture is.
pub enum Original {
    Data(Vec<u8>),
    File(PathBuf),
}

impl image::File for Original {
    fn stream(&self) -> Result<IStream> {
        match self {
            Self::Data(file) => file.stream(),
            Self::File(path) => path.as_path().stream(),
        }
    }
}

pub enum Request {
    /// Icon of the program with this source id.
    SourceIcon(i64, PathBuf),
    /// Icon or thumbnail of a file.
    FileIcon(PathBuf),
    /// Part of the picture of an entry: the size to scale it to and the area to keep.
    Picture(i64, Original, (u32, u32), (u32, u32, u32, u32)),
    /// The picture file that an entry consists of, which is not in the history yet.
    PictureFile(i64, PathBuf, Limit),
    /// The picture file of an entry in this size, for the preview.
    View(i64, PathBuf, (u32, u32)),
    /// The whole picture of an entry, to change it.
    Open(i64, Original),
    /// Which files of an entry no longer exist.
    MissingFiles(i64, Vec<PathBuf>),
    /// Anything else that takes long; the result is passed on.
    Task(Box<dyn FnOnce() -> Done + Send>),
}

pub enum Done {
    ExplorerRestarted(Result<()>),
    AdminMode(bool, Result<()>),
}

pub enum PictureFile {
    /// The whole picture for the history.
    Entry(NewEntry),
    /// Only size and small version of a picture that is too large.
    Thumbnail((u32, u32), Vec<u8>),
    Unreadable,
}

impl PictureFile {
    fn read(path: PathBuf, limit: Limit) -> Self {
        match read_picture(&path, limit) {
            Ok(file) => {
                let content = Content {
                    files: vec![path],
                    original: Some(file),
                    ..Default::default()
                };
                match content.into_entry() {
                    Ok(Some(entry)) if entry.kind == Kind::Image => Self::Entry(entry),
                    _ => Self::Unreadable,
                }
            }
            // Windows makes small versions without reading more than it needs, and keeps them.
            Err(Refusal::TooLarge | Refusal::OnNetwork) => {
                let flags = SIIGBF_RESIZETOFIT | SIIGBF_THUMBNAILONLY;
                match (
                    image::size_of(path.as_path()),
                    shell_image(&path, THUMBNAIL_SIZE, flags),
                ) {
                    (Ok(size), Ok((_, thumbnail))) => Self::Thumbnail(size, thumbnail),
                    _ => Self::Unreadable,
                }
            }
            Err(Refusal::InCloud | Refusal::Unreadable) => Self::Unreadable,
        }
    }
}

fn open(original: &Original) -> std::result::Result<Pixels, &'static str> {
    if let Original::File(path) = original
        && !exists(path)
    {
        return Err("原文件已移动或删除，无法修改");
    }
    match image::size_of(original) {
        Ok(size) if is_too_large(size) => Err("图片太大，不能在这里修改"),
        _ => image::decode(original).map_err(|_| "无法打开这张图片"),
    }
}

pub enum Loaded {
    /// The icon as pixels to draw and as a file to keep.
    SourceIcon(i64, Option<(Pixels, Vec<u8>)>),
    FileIcon(PathBuf, Option<Pixels>),
    Picture(i64, Option<Pixels>),
    PictureFile(i64, PictureFile),
    /// The pixels for the preview and the size of the file.
    View(i64, Option<(Pixels, u64)>),
    Open(i64, std::result::Result<Pixels, &'static str>),
    MissingFiles(i64, bool),
    Task(Done),
}

impl Request {
    /// Whether this may take so long that nothing else should wait for it.
    fn is_slow(&self) -> bool {
        match self {
            Self::View(..) | Self::Open(..) | Self::Picture(_, Original::File(_), ..) => true,
            Self::PictureFile(_, path, _) => is_on_network(path),
            _ => false,
        }
    }

    fn perform(self) -> Loaded {
        match self {
            Self::SourceIcon(id, path) => {
                Loaded::SourceIcon(id, shell_image(&path, ICON_SIZE, SIIGBF_ICONONLY).ok())
            }
            Self::FileIcon(path) => {
                let size = if image::is_picture(&path) {
                    PICTURE_SIZE
                } else {
                    ICON_SIZE
                };
                let icon = shell_image(&path, size, SIIGBF_RESIZETOFIT);
                Loaded::FileIcon(path, icon.ok().map(|(pixels, _)| pixels))
            }
            Self::Picture(id, original, size, area) => {
                // The list is no reason to load a whole file from a network drive.
                let is_far = matches!(&original, Original::File(path) if is_on_network(path));
                let picture = (!is_far).then(|| image::resize(&original, size, area).ok());
                Loaded::Picture(id, picture.flatten())
            }
            Self::PictureFile(id, path, limit) => {
                Loaded::PictureFile(id, PictureFile::read(path, limit))
            }
            Self::View(id, path, size) => {
                let picture = image::resize(path.as_path(), size, (0, 0, size.0, size.1)).ok();
                let length = std::fs::metadata(&path).map_or(0, |metadata| metadata.len());
                Loaded::View(id, picture.map(|pixels| (pixels, length)))
            }
            Self::Open(id, original) => Loaded::Open(id, open(&original)),
            Self::MissingFiles(id, files) => {
                Loaded::MissingFiles(id, !files.iter().all(|file| exists(file)))
            }
            Self::Task(task) => Loaded::Task(task()),
        }
    }
}

pub struct Loader {
    requests: Sender<Request>,
    results: Receiver<Loaded>,
}

impl Loader {
    pub fn start(window: HWND) -> Self {
        let (requests, queue) = channel::<Request>();
        let (sender, results) = channel();
        let window = window.0 as isize;
        std::thread::spawn(move || {
            initialize_com();
            for request in queue {
                let is_slow = request.is_slow();
                let sender = sender.clone();
                let perform = move || {
                    if sender.send(request.perform()).is_ok() {
                        let window = Some(HWND(window as *mut _));
                        unsafe {
                            let _ = PostMessageW(window, LOADED, WPARAM(0), LPARAM(0));
                        }
                    }
                };
                if is_slow {
                    std::thread::spawn(move || {
                        initialize_com();
                        perform();
                    });
                } else {
                    perform();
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

/// Icon or thumbnail of a file, as pixels and as a file.
fn shell_image(path: &Path, length: i32, flags: SIIGBF) -> Result<(Pixels, Vec<u8>)> {
    unsafe {
        let item: IShellItemImageFactory =
            SHCreateItemFromParsingName(&HSTRING::from(path.as_os_str()), None)?;
        let size = SIZE {
            cx: length,
            cy: length,
        };
        let bitmap = item.GetImage(size, flags)?;
        let result = image::from_shell_bitmap(bitmap);
        let _ = DeleteObject(bitmap.into());
        result
    }
}
