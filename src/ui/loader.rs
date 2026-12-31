//! Slow lookups on separate threads, so the panel never waits for a disk or network drive.
//!
//! By the time an answer arrives, the entry may have changed. Answers about pictures, icons of
//! files and missing files carry the ticket of their request, so that late ones can be told from
//! those that still are awaited.

use std::fs::Metadata;
use std::path::{Path, PathBuf};
use std::slice;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, RwLock, RwLockWriteGuard};

use windows::Win32::Foundation::{HWND, LPARAM, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::DeleteObject;
use windows::Win32::Graphics::Imaging::IWICImagingFactory;
use windows::Win32::System::Com::IStream;
use windows::Win32::UI::Shell::{
    IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF, SIIGBF_ICONONLY,
    SIIGBF_RESIZETOFIT, SIIGBF_THUMBNAILONLY,
};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;
use windows::core::HSTRING;

use super::LOADED;
use super::figures::{Found, Search, Source};
use super::preview::Text;
use super::several::Gathered;
use super::sites::{self, Order};
use crate::clipboard::{
    Content, Refusal, exists, is_in_cloud, is_on_network, is_too_large, picture_from_pixels,
    read_picture,
};
use crate::crypt::Key;
use crate::image::{self, Pixels};
use crate::store::backup::Restored;
use crate::store::{Entry, Kind, Limit, NewEntry, Store};
use crate::win::{Result, initialize_com};

const ICON_SIZE: i32 = 96;
/// Pictures are shown larger than icons.
const PICTURE_SIZE: i32 = 256;
/// As wide as the small versions in the history.
const THUMBNAIL_SIZE: i32 = 712;

/// The history for other threads than that of the panel. Each of them opens it for itself, only for
/// as long as it needs it.
#[derive(Clone)]
pub struct Archive {
    directory: Arc<RwLock<PathBuf>>,
}

impl Archive {
    pub fn new(directory: &Path) -> Self {
        Self {
            directory: Arc::new(RwLock::new(directory.to_owned())),
        }
    }

    pub fn read<T>(&self, work: impl FnOnce(&Store) -> Result<T>) -> Result<T> {
        let directory = self.directory.read();
        let directory = directory.unwrap_or_else(|error| error.into_inner());
        work(&Store::open(&directory)?)
    }

    pub fn change<T>(&self, work: impl FnOnce(&mut Store) -> Result<T>) -> Result<T> {
        let directory = self.directory.read();
        let directory = directory.unwrap_or_else(|error| error.into_inner());
        work(&mut Store::open(&directory)?)
    }

    /// Waits until nobody reads the history, and keeps it like that while it moves.
    pub fn stop(&self) -> RwLockWriteGuard<'_, PathBuf> {
        let directory = self.directory.write();
        directory.unwrap_or_else(|error| error.into_inner())
    }
}

/// Where a complete picture is.
#[derive(Clone)]
pub enum Original {
    Data(Arc<Vec<u8>>),
    /// In the history, as this entry.
    Stored(i64),
    File(PathBuf),
}

impl Original {
    /// Reads what is in the history.
    fn read(self, archive: &Archive) -> Result<Self> {
        let Self::Stored(id) = self else {
            return Ok(self);
        };
        let file = archive.read(|store| store.picture(id))?;
        Ok(Self::Data(Arc::new(file.ok_or("这个条目已经不在了")?)))
    }
}

impl image::File for Original {
    unsafe fn stream(&self, factory: &IWICImagingFactory) -> Result<IStream> {
        unsafe {
            match self {
                Self::Data(file) => file.stream(factory),
                Self::Stored(_) => Err("图片还没有读取".into()),
                Self::File(path) => path.as_path().stream(factory),
            }
        }
    }
}

pub enum Request {
    /// Icon of the program with this source id.
    SourceIcon(i64, PathBuf),
    /// Icon or thumbnail of a file.
    FileIcon(u64, PathBuf),
    /// Icon of a site.
    SiteIcon {
        site: String,
        /// Leads there.
        link: String,
        /// How much space the icons of all sites may take in the history.
        most: i64,
        order: Order,
    },
    /// Part of a picture for the list.
    Picture {
        ticket: u64,
        original: Original,
        /// The size that the picture is thought to have.
        expected: (u32, u32),
        /// The size to scale it to if that is right, and the area to keep.
        size: (u32, u32),
        area: (u32, u32, u32, u32),
    },
    /// The picture file that an entry consists of, which is not in the history yet.
    PictureFile(u64, i64, PathBuf, Limit),
    /// A text for the preview.
    Text(u64, Entry),
    /// A picture in a text for the preview.
    Figure(u64, Box<Search>),
    /// A picture for the preview.
    View {
        ticket: u64,
        original: Original,
        /// The size that the picture is thought to have.
        expected: (u32, u32),
        /// The size to scale it to if that is right.
        size: (u32, u32),
    },
    /// A whole picture, to change it.
    Open(u64, Original),
    /// A picture that was changed, to put it into the history.
    Save(u64, Pixels),
    /// Whether files of an entry no longer exist.
    MissingFiles(u64, i64, Vec<PathBuf>),
    /// What the preview tells about each of several files.
    Files(u64, Vec<PathBuf>),
    /// Anything else that takes long; the result is passed on.
    Task(Box<dyn FnOnce() -> Done + Send>),
}

pub enum Done {
    ExplorerRestarted(Result<()>),
    AdminMode(bool, Result<()>),
    BackedUp(PathBuf, Result<()>),
    /// What is in there can be restored now.
    BackupOpened(PathBuf, Result<Store>),
    Restored(Result<Restored>),
    /// What is dragged is ready, with the number of that request.
    Gathered(u64, Result<Gathered>),
}

pub enum PictureFile {
    /// The whole picture for the history.
    Entry(NewEntry),
    /// Only size and small version of a picture that is too large.
    Thumbnail((u32, u32), Vec<u8>),
    Unreadable,
}

impl PictureFile {
    fn read(path: PathBuf, limit: Limit, key: &Key) -> Self {
        match read_picture(&path, limit) {
            Ok((file, stamp)) => {
                let content = Content {
                    files: vec![path],
                    original: Some(file),
                    stamp: Some(stamp),
                    ..Default::default()
                };
                match content.into_entry(key) {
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

/// A picture as it is now.
pub struct View {
    pub size: (u32, u32),
    /// Length of the file.
    pub length: u64,
    /// `None` if the picture has another size than was expected.
    pub pixels: Option<Pixels>,
}

impl View {
    /// `original` is not in the history.
    fn read(
        original: &Original,
        expected: (u32, u32),
        (width, height): (u32, u32),
    ) -> Result<Self> {
        let length = match original {
            Original::File(path) if is_in_cloud(path) => return Err("尚未下载".into()),
            Original::File(path) => std::fs::metadata(path)?.len(),
            Original::Data(file) => file.len() as u64,
            Original::Stored(_) => 0,
        };
        let size = image::size_of(original)?;
        let area = (0, 0, width, height);
        let pixels = (size == expected).then(|| image::resize(original, (width, height), area));
        Ok(Self {
            size,
            length,
            pixels: pixels.transpose()?,
        })
    }
}

fn open(original: Original, archive: &Archive) -> std::result::Result<Pixels, &'static str> {
    if let Original::File(path) = &original
        && !exists(path)
    {
        return Err("原文件已移动或删除，无法修改");
    }
    let original = original.read(archive).map_err(|_| "无法打开这张图片")?;
    match image::size_of(&original) {
        Ok(size) if is_too_large(size) => Err("图片太大，不能在这里修改"),
        _ => image::decode(&original).map_err(|_| "无法打开这张图片"),
    }
}

pub enum Loaded {
    /// The icon as pixels to draw and as a file to keep.
    SourceIcon(i64, Option<(Pixels, Vec<u8>)>),
    FileIcon(u64, PathBuf, Option<Pixels>),
    /// The icon as a file, `None` if there is no new one.
    SiteIcon(String, Option<Vec<u8>>),
    Picture(u64, Option<Pixels>),
    PictureFile(u64, i64, PictureFile),
    Text(u64, Result<Text>),
    Figure(u64, Option<Found>),
    View(u64, Option<View>),
    Open(u64, std::result::Result<Pixels, &'static str>),
    Saved(u64, Result<NewEntry>),
    MissingFiles(u64, i64, bool),
    /// `None` for those that do not exist.
    Files(u64, Vec<Option<Metadata>>),
    Task(Done),
}

/// More files than this take a while even on a fast drive.
const MANY: usize = 100;

/// Sites that are asked for their icons at the same time.
const SITES_AT_ONCE: usize = 6;

/// Requests that wait for each other.
#[derive(Debug, PartialEq)]
enum Lane {
    Quick,
    /// Icons of files. Making a small version of a film can take seconds.
    Icons,
    /// Icons and pictures on the web. Several sites are asked at the same time, because one may not
    /// answer for long.
    Sites,
    /// Whole texts and pictures. They need a lot of memory, so there is only one at a time.
    Large,
    /// Nothing waits here, so this is also for many files at once. A drive that is gone can take minutes to say so, which must not hold up
    /// anything else, and nothing may hold up what the user saves.
    Separate,
}

impl Request {
    fn lane(&self) -> Lane {
        let files = match self {
            Self::View { original, .. } | Self::Open(_, original) => match original {
                Original::File(path) => slice::from_ref(path),
                _ => &[],
            },
            Self::PictureFile(_, _, path, _)
            | Self::FileIcon(_, path)
            | Self::SourceIcon(_, path) => slice::from_ref(path),
            Self::MissingFiles(_, _, files) | Self::Files(_, files) => files,
            Self::Figure(_, search) => match &search.figure.source {
                Source::File(path) => slice::from_ref(path),
                _ => &[],
            },
            _ => &[],
        };
        match self {
            _ if files.len() > MANY => Lane::Separate,
            _ if files.iter().any(|file| is_on_network(file)) => Lane::Separate,
            // Others should not wait for a backup.
            Self::Save(..) | Self::Task(_) => Lane::Separate,
            Self::FileIcon(..) => Lane::Icons,
            Self::SiteIcon { .. } => Lane::Sites,
            Self::Figure(_, search) if matches!(search.figure.source, Source::Web { .. }) => {
                Lane::Sites
            }
            Self::Figure(..) => Lane::Large,
            Self::Text(..) | Self::View { .. } | Self::Open(..) | Self::Picture { .. } => {
                Lane::Large
            }
            _ => Lane::Quick,
        }
    }

    /// `key` is that of the history.
    fn perform(self, archive: &Archive, key: &Key) -> Loaded {
        match self {
            Self::SourceIcon(id, path) => {
                Loaded::SourceIcon(id, shell_image(&path, ICON_SIZE, SIIGBF_ICONONLY).ok())
            }
            Self::FileIcon(ticket, path) => {
                let size = if image::is_picture(&path) {
                    PICTURE_SIZE
                } else {
                    ICON_SIZE
                };
                let icon = shell_image(&path, size, SIIGBF_RESIZETOFIT);
                Loaded::FileIcon(ticket, path, icon.ok().map(|(pixels, _)| pixels))
            }
            Self::SiteIcon {
                site,
                link,
                most,
                order,
            } => {
                // Many can wait while the user switches icons off.
                if !order.is_wanted() {
                    return Loaded::SiteIcon(site, None);
                }
                let icon = sites::ask(&link, &order);
                // The panel shows it even if it cannot be kept.
                let _ = archive.read(|store| {
                    if order.is_wanted() {
                        store.set_site_icon(&site, &icon, most)?;
                    }
                    // All icons may have been deleted just before that.
                    if !order.is_wanted() {
                        store.delete_site_icon(&site)?;
                    }
                    Ok(())
                });
                Loaded::SiteIcon(site, icon.file.filter(|_| order.is_wanted()))
            }
            Self::Picture {
                ticket,
                original,
                expected,
                size,
                area,
            } => {
                let fits = match &original {
                    Original::Data(_) | Original::Stored(_) => true,
                    // The list is no reason to load a whole file from somewhere else, and one that
                    // was changed since does not belong to the entry any more.
                    Original::File(path) => {
                        !is_on_network(path)
                            && !is_in_cloud(path)
                            && image::size_of(&original).is_ok_and(|size| size == expected)
                    }
                };
                let original = fits.then(|| original.read(archive).ok()).flatten();
                let picture = original.and_then(|file| image::resize(&file, size, area).ok());
                Loaded::Picture(ticket, picture)
            }
            Self::Text(ticket, entry) => {
                Loaded::Text(ticket, archive.read(|store| Text::read(store, &entry)))
            }
            Self::Figure(ticket, search) => Loaded::Figure(ticket, search.perform(archive)),
            Self::PictureFile(ticket, id, path, limit) => {
                Loaded::PictureFile(ticket, id, PictureFile::read(path, limit, key))
            }
            Self::View {
                ticket,
                original,
                expected,
                size,
            } => {
                let view = original.read(archive);
                let view = view.and_then(|original| View::read(&original, expected, size));
                Loaded::View(ticket, view.ok())
            }
            Self::Open(ticket, original) => Loaded::Open(ticket, open(original, archive)),
            Self::Save(ticket, pixels) => Loaded::Saved(ticket, picture_from_pixels(pixels, key)),
            Self::MissingFiles(ticket, id, files) => {
                Loaded::MissingFiles(ticket, id, !files.iter().all(|file| exists(file)))
            }
            Self::Files(ticket, files) => {
                let look = |file: &PathBuf| std::fs::symlink_metadata(file).ok();
                Loaded::Files(ticket, files.iter().map(look).collect())
            }
            Self::Task(task) => Loaded::Task(task()),
        }
    }
}

/// Performs requests and tells the panel about it.
#[derive(Clone)]
struct Clerk {
    results: Sender<Loaded>,
    window: isize,
    archive: Archive,
    key: Key,
}

impl Clerk {
    fn work(self, requests: impl IntoIterator<Item = Request> + Send + 'static) {
        std::thread::spawn(move || {
            initialize_com();
            for request in requests {
                if self
                    .results
                    .send(request.perform(&self.archive, &self.key))
                    .is_err()
                {
                    return;
                }
                let window = Some(HWND(self.window as *mut _));
                unsafe {
                    let _ = PostMessageW(window, LOADED, WPARAM(0), LPARAM(0));
                }
            }
        });
    }

    /// Requests that are performed by so many threads.
    fn queue(&self, threads: usize) -> Sender<Request> {
        let (sender, requests) = channel();
        let requests = Arc::new(Mutex::new(requests));
        for _ in 0..threads {
            let requests = requests.clone();
            let next = move || requests.lock().ok()?.recv().ok();
            self.clone().work(std::iter::from_fn(next));
        }
        sender
    }
}

pub struct Loader {
    pub archive: Archive,
    requests: Sender<Request>,
    results: Receiver<Loaded>,
}

impl Loader {
    /// Reads from the history that `store` has open.
    pub fn start(window: HWND, store: &Store) -> Self {
        let archive = Archive::new(store.directory());
        let (sender, results) = channel();
        let clerk = Clerk {
            results: sender,
            window: window.0 as isize,
            archive: archive.clone(),
            key: store.key().clone(),
        };
        let (requests, queue) = channel::<Request>();
        // Even asking what kind of drive a file is on may take a moment.
        std::thread::spawn(move || {
            let [quick, icons, large] = std::array::from_fn(|_| clerk.queue(1));
            // Most panels are closed without a new link.
            let mut sites = None;
            for request in queue {
                let _ = match request.lane() {
                    Lane::Quick => quick.send(request),
                    Lane::Icons => icons.send(request),
                    Lane::Sites => {
                        let sites = sites.get_or_insert_with(|| clerk.queue(SITES_AT_ONCE));
                        sites.send(request)
                    }
                    Lane::Large => large.send(request),
                    Lane::Separate => {
                        clerk.clone().work([request]);
                        Ok(())
                    }
                };
            }
        });
        Self {
            archive,
            requests,
            results,
        }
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

#[cfg(test)]
mod tests {
    use super::super::figures::{Album, Figure};
    use super::*;
    use crate::win::test_dir;

    #[test]
    fn nothing_waits_for_the_network_or_holds_up_saving() {
        let share = || PathBuf::from("\\\\server\\share\\a.png");
        let local = || PathBuf::from("C:\\a.png");
        let open = |path| Request::Open(1, Original::File(path));
        assert_eq!(open(share()).lane(), Lane::Separate);
        assert_eq!(open(local()).lane(), Lane::Large);
        assert_eq!(
            Request::Open(1, Original::Data(Arc::default())).lane(),
            Lane::Large
        );
        let missing = |files| Request::MissingFiles(1, 1, files).lane();
        assert_eq!(missing(vec![local(), share()]), Lane::Separate);
        assert_eq!(missing(vec![local()]), Lane::Quick);
        assert_eq!(missing(vec![local(); MANY + 1]), Lane::Separate);
        // A film does not hold up what is asked about other files.
        assert_eq!(Request::FileIcon(1, local()).lane(), Lane::Icons);
        assert_eq!(Request::FileIcon(1, share()).lane(), Lane::Separate);
        // Programs can be there as well.
        assert_eq!(Request::SourceIcon(1, share()).lane(), Lane::Separate);
        assert_eq!(Request::SourceIcon(1, local()).lane(), Lane::Quick);
        let pixels = Pixels {
            width: 1,
            height: 1,
            data: vec![0; 4],
        };
        assert_eq!(Request::Save(1, pixels).lane(), Lane::Separate);
        // Pictures of a text.
        let figure = |source| {
            let figure = Figure::new(source, String::new());
            let search = Search {
                figure,
                entry: 1,
                time: 1,
                order: None,
                album: Album::default(),
            };
            Request::Figure(1, Box::new(search)).lane()
        };
        assert_eq!(figure(Source::File(share())), Lane::Separate);
        assert_eq!(figure(Source::File(local())), Lane::Large);
        let (address, page) = (String::new(), String::new());
        assert_eq!(figure(Source::Web { address, page }), Lane::Sites);
    }

    #[test]
    fn icons_that_nobody_wants_any_more_are_not_kept() {
        let directory = test_dir("loader-sites");
        let archive = Archive::new(&directory);
        let interest = sites::Interest::default();
        let ask = |site: &str, order: Order| {
            let request = Request::SiteIcon {
                site: site.to_owned(),
                link: format!("https://{site}/"),
                most: 1 << 20,
                order,
            };
            request.perform(&archive, &Key::for_tests());
            let store = Store::open(&directory).unwrap();
            store.site_icon(site).unwrap().is_some()
        };
        let order = interest.order();
        assert!(ask("a.example", order.clone()));
        interest.end();
        assert!(!ask("b.example", order) && ask("b.example", interest.order()));
    }

    #[test]
    fn a_view_tells_that_the_picture_has_another_size() {
        initialize_com();
        let file = test_dir("loader-view").join("a.png");
        let pixels = Pixels {
            width: 4,
            height: 2,
            data: vec![255; 32],
        };
        std::fs::write(&file, image::encode_png(&pixels).unwrap()).unwrap();
        let original = Original::File(file.clone());
        let view = View::read(&original, (4, 2), (2, 1)).unwrap();
        let pixels = view.pixels.unwrap();
        assert_eq!((view.size, pixels.width, pixels.height), ((4, 2), 2, 1));
        let view = View::read(&original, (40, 40), (20, 20)).unwrap();
        assert!(view.size == (4, 2) && view.pixels.is_none() && view.length > 0);
        // The list keeps the small version that it has.
        let archive = Archive::new(&test_dir("loader-history"));
        let key = Key::for_tests();
        let picture = |expected| {
            let request = Request::Picture {
                ticket: 1,
                original: Original::File(file.clone()),
                expected,
                size: (2, 1),
                area: (0, 0, 2, 1),
            };
            matches!(request.perform(&archive, &key), Loaded::Picture(1, Some(_)))
        };
        assert!(picture((4, 2)) && !picture((40, 40)));
    }
}
