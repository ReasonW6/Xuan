//! Reading from and writing to the system clipboard.

use std::borrow::Cow;
use std::fs::OpenOptions;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use windows::Win32::Foundation::{
    ERROR_SHARING_VIOLATION, GlobalFree, HANDLE, HGLOBAL, HWND, LPARAM, WPARAM,
};
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS, FILE_ATTRIBUTE_RECALL_ON_OPEN,
    FILE_SHARE_DELETE, FILE_SHARE_READ, GetDriveTypeW,
};
use windows::Win32::System::DataExchange::*;
use windows::Win32::System::Memory::*;
use windows::Win32::System::Ole::{CF_DIB, CF_HDROP, CF_UNICODETEXT};
use windows::Win32::UI::Shell::{DragQueryFileW, HDROP};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, HWND_MESSAGE, SMTO_ABORTIFHUNG, SendMessageTimeoutW,
    WINDOW_EX_STYLE, WINDOW_STYLE, WM_NULL,
};
use windows::core::{HSTRING, w};

use crate::image::{self, Pixels};
use crate::store::{Format, Kind, Limit, NewEntry, PREVIEW_LENGTH, Store};
use crate::win::Result;

/// Picture files with more bytes or pixels are only remembered by their path.
const MAX_ORIGINAL: i64 = 32 << 20;
const MAX_PIXELS: u64 = 64 << 20;
/// Files whose path is kept with an entry for the list.
const LISTED_FILES: usize = 20;
/// Less than this is not worth keeping other programs from the clipboard for another moment.
const MUCH: usize = 1 << 20;
/// The formatting of a text with more units than this, or of one that took the program longer to
/// make, is read later. Programs make it when it is read, and can do nothing else meanwhile.
const LONG: usize = 200_000;
const SLOW: Duration = Duration::from_millis(100);
/// How long a program gets to finish what it does while it copies.
const FINISHING: Duration = Duration::from_millis(500);

/// Bytes this process has read from the clipboard since it last opened it. Windows keeps a copy of
/// them in the memory of this process until it opens the clipboard again.
static HELD: AtomicUsize = AtomicUsize::new(0);

struct Formats {
    html: u32,
    rtf: u32,
    png: u32,
    drop_effect: u32,
    /// Present on everything Xuan puts on the clipboard, so it is not recorded again.
    marker: u32,
}

fn formats() -> &'static Formats {
    static FORMATS: OnceLock<Formats> = OnceLock::new();
    FORMATS.get_or_init(|| unsafe {
        Formats {
            html: RegisterClipboardFormatW(w!("HTML Format")),
            rtf: RegisterClipboardFormatW(w!("Rich Text Format")),
            png: RegisterClipboardFormatW(w!("PNG")),
            drop_effect: RegisterClipboardFormatW(w!("Preferred DropEffect")),
            marker: RegisterClipboardFormatW(w!("Xuan Clipboard Entry")),
        }
    })
}

/// What a copy put on the clipboard, reduced to the formats Xuan understands.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Content {
    pub text: Option<String>,
    pub html: Option<Vec<u8>>,
    pub rtf: Option<Vec<u8>>,
    pub png: Option<Vec<u8>>,
    pub dib: Option<Vec<u8>>,
    /// Together with a picture, this is the file that contains it.
    pub files: Vec<PathBuf>,
    /// The files were cut, so pasting moves them.
    pub cut: bool,
    /// What is in the only file, if that is a picture.
    pub original: Option<Vec<u8>>,
    /// How that file was when it was copied.
    pub stamp: Option<Stamp>,
}

/// Size and time of a file, which differ after it was changed.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Stamp {
    length: u64,
    /// In units of 100 nanoseconds since 1601. Some programs leave this at zero.
    written: u64,
}

impl Stamp {
    fn of(file: &Path) -> Option<Self> {
        let metadata = std::fs::metadata(file).ok()?;
        Some(Self {
            length: metadata.len(),
            written: metadata.last_write_time(),
        })
    }

    /// Whether the file was written so long ago that nobody can be busy with it.
    fn is_old(self) -> bool {
        const SECOND: u64 = 10_000_000;
        const YEAR_1970: u64 = 11_644_473_600;
        let now = SystemTime::now().duration_since(UNIX_EPOCH);
        let now = now.map_or(0, |time| (time.as_secs() + YEAR_1970) * SECOND);
        self.written + 5 * SECOND < now
    }

    fn bytes(self) -> Vec<u8> {
        [self.length, self.written]
            .into_iter()
            .flat_map(u64::to_le_bytes)
            .collect()
    }
}

/// Why the content of a picture file is not kept.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Refusal {
    /// Too many bytes or pixels.
    TooLarge,
    OnNetwork,
    /// Reading the file would download it first.
    InCloud,
    /// Gone, not finished, or no picture that Windows knows.
    Unreadable,
}

/// A window that owns what Xuan puts on the clipboard, only while it does so. As long as the owner
/// exists, Windows keeps a copy of everything in the memory of its process.
struct Owner(HWND);

impl Owner {
    fn new() -> Result<Self> {
        let (style, more) = (WINDOW_STYLE(0), WINDOW_EX_STYLE(0));
        let (class, parent) = (w!("STATIC"), Some(HWND_MESSAGE));
        let window = unsafe {
            CreateWindowExW(
                more, class, None, style, 0, 0, 0, 0, parent, None, None, None,
            )?
        };
        Ok(Self(window))
    }
}

impl Drop for Owner {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.0);
        }
    }
}

/// These go in this order after the clipboard was closed.
struct OpenedClipboard {
    #[cfg(test)]
    since: Instant,
    _owner: Option<Owner>,
    _turn: MutexGuard<'static, ()>,
}

impl OpenedClipboard {
    fn to_read() -> Result<Self> {
        Self::new(false)
    }

    fn to_write() -> Result<Self> {
        Self::new(true)
    }

    /// Another program may hold the clipboard for a moment, so this retries for a while.
    fn new(writes: bool) -> Result<Self> {
        // Windows lets two threads of a process open it at the same time. One of them would free
        // what the other one is reading.
        static TURN: Mutex<()> = Mutex::new(());
        let turn = TURN.lock().unwrap_or_else(|error| error.into_inner());
        let owner = writes.then(Owner::new).transpose()?;
        let mut result = Ok(());
        for _ in 0..25 {
            result = unsafe { OpenClipboard(owner.as_ref().map(|owner| owner.0)) };
            if result.is_ok() {
                HELD.store(0, Ordering::Relaxed);
                return Ok(Self {
                    #[cfg(test)]
                    since: Instant::now(),
                    _owner: owner,
                    _turn: turn,
                });
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        Err(result.unwrap_err().into())
    }

    /// `T` is a number.
    fn data<T: Copy>(&self, format: u32) -> Option<Vec<T>> {
        unsafe {
            IsClipboardFormatAvailable(format).ok()?;
            let memory = HGLOBAL(GetClipboardData(format).ok()?.0);
            let start = GlobalLock(memory);
            if start.is_null() {
                return None;
            }
            let bytes = GlobalSize(memory);
            let mut data: Vec<T> = Vec::with_capacity(bytes / size_of::<T>());
            std::ptr::copy_nonoverlapping(start.cast(), data.as_mut_ptr(), data.capacity());
            data.set_len(bytes / size_of::<T>());
            let _ = GlobalUnlock(memory);
            HELD.fetch_add(bytes, Ordering::Relaxed);
            Some(data)
        }
    }

    fn set(&self, format: u32, data: &[u8]) -> Result<()> {
        unsafe {
            let memory = GlobalAlloc(GMEM_MOVEABLE, data.len().max(1))?;
            let start = GlobalLock(memory);
            if start.is_null() {
                let _ = GlobalFree(Some(memory));
                return Err("内存不足".into());
            }
            std::ptr::copy_nonoverlapping(data.as_ptr(), start.cast(), data.len());
            let _ = GlobalUnlock(memory);
            // On success the clipboard owns the memory.
            if let Err(error) = SetClipboardData(format, Some(HANDLE(memory.0))) {
                let _ = GlobalFree(Some(memory));
                return Err(error.into());
            }
            Ok(())
        }
    }
}

impl Drop for OpenedClipboard {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseClipboard();
        }
        #[cfg(test)]
        LONGEST.fetch_max(self.since.elapsed().as_micros() as u64, Ordering::Relaxed);
    }
}

/// For how many microseconds the clipboard was open at most.
#[cfg(test)]
pub static LONGEST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Whether Windows keeps much of what was read in the memory of this process.
pub fn holds_much() -> bool {
    HELD.load(Ordering::Relaxed) >= MUCH
}

/// Lets go of that memory, which otherwise stays until the next copy. What is on the clipboard and
/// its state do not change.
pub fn release_memory() {
    if holds_much() {
        let _ = OpenedClipboard::to_read();
    }
}

pub fn is_ours() -> bool {
    unsafe { IsClipboardFormatAvailable(formats().marker).is_ok() }
}

pub fn read() -> Result<Content> {
    let (raw, _) = raw_contents(&OpenedClipboard::to_read()?, false);
    Ok(raw.into())
}

/// What another program has copied.
pub struct Copied {
    pub content: Content,
    /// The state of the clipboard.
    pub state: u32,
    /// Formats that [`read_later`] has to read.
    pub later: Vec<Format>,
}

/// What another program has copied. `None` for what Xuan wrote, perhaps while this waited for the
/// clipboard.
pub fn read_copy() -> Result<Option<Copied>> {
    let (raw, state, later) = {
        let clipboard = OpenedClipboard::to_read()?;
        if is_ours() {
            return Ok(None);
        }
        let (raw, later) = raw_contents(&clipboard, true);
        // Some programs provide a format only when it is read, which can change the state.
        (raw, state(), later)
    };
    // Together with what follows, the copy that Windows keeps would be too much.
    release_memory();
    Ok(Some(Copied {
        content: raw.into(),
        state,
        later,
    }))
}

/// A format that [`read_copy`] has left out, with the state of the clipboard after that. `None` if
/// it is not in the state `expected` any more.
pub fn read_later(format: Format, expected: u32) -> Result<Option<(Vec<u8>, u32)>> {
    let read = {
        let clipboard = OpenedClipboard::to_read()?;
        if state() != expected {
            return Ok(None);
        }
        let id = match format {
            Format::Html => formats().html,
            _ => formats().rtf,
        };
        (clipboard.data(id).unwrap_or_default(), state())
    };
    release_memory();
    Ok(Some((until_zero(read.0), read.1)))
}

/// Waits until the program that owns the clipboard handles messages again. Some put their data
/// there in several steps without doing that, and fail if the clipboard is open in between. They
/// would be asked for the data meanwhile, too, and everybody would wait for everybody.
pub fn wait_for_owner() {
    unsafe {
        if let Ok(owner) = GetClipboardOwner() {
            let (time, flags) = (FINISHING.as_millis() as u32, SMTO_ABORTIFHUNG);
            SendMessageTimeoutW(owner, WM_NULL, WPARAM(0), LPARAM(0), flags, time, None);
        }
    }
}

/// What was read from the clipboard. The rest of the work can wait until it is closed.
struct Raw {
    text: Option<Vec<u16>>,
    /// Everything else.
    others: Content,
}

impl From<Raw> for Content {
    fn from(raw: Raw) -> Self {
        Self {
            text: raw.text.map(|units| text_of(&units)),
            html: raw.others.html.map(until_zero),
            rtf: raw.others.rtf.map(until_zero),
            ..raw.others
        }
    }
}

fn is_blank(units: &[u16]) -> bool {
    let units = units.iter().copied().take_while(|unit| *unit != 0);
    let mut characters = char::decode_utf16(units);
    characters.all(|character| character.is_ok_and(char::is_whitespace))
}

/// The text before the first zero.
fn text_of(units: &[u16]) -> String {
    let end = units.iter().position(|unit| *unit == 0);
    let units = &units[..end.unwrap_or(units.len())];
    // Without its length, the text would be moved several times while it grows.
    let length = units.iter().map(|unit| match unit {
        ..0x80 => 1,
        ..0x800 | 0xd800..0xe000 => 2,
        _ => 3,
    });
    let mut text = String::with_capacity(length.sum());
    let characters = char::decode_utf16(units.iter().copied());
    text.extend(characters.map(|character| character.unwrap_or(char::REPLACEMENT_CHARACTER)));
    text
}

/// Everything on the clipboard. If it `may_wait`, formatting that takes long is left out, and
/// returned is what that was.
fn raw_contents(clipboard: &OpenedClipboard, may_wait: bool) -> (Raw, Vec<Format>) {
    let formats = formats();
    let mut content = Content::default();
    unsafe {
        if IsClipboardFormatAvailable(CF_HDROP.0 as u32).is_ok()
            && let Ok(handle) = GetClipboardData(CF_HDROP.0 as u32)
        {
            let drop = HDROP(handle.0);
            for index in 0..DragQueryFileW(drop, u32::MAX, None) {
                let mut path = vec![0; DragQueryFileW(drop, index, None) as usize + 1];
                let length = DragQueryFileW(drop, index, Some(&mut path)) as usize;
                content
                    .files
                    .push(String::from_utf16_lossy(&path[..length]).into());
            }
            const DROPEFFECT_MOVE: u8 = 2;
            let effect = clipboard.data::<u8>(formats.drop_effect);
            content.cut = effect.is_some_and(|effect| {
                effect
                    .first()
                    .is_some_and(|bits| bits & DROPEFFECT_MOVE != 0)
            });
        }
    }
    let mut later = Vec::new();
    if !content.files.is_empty() {
        // Some programs provide the picture together with its file.
        if content.picture_file().is_some() {
            (content.png, content.dib) = picture(clipboard);
        }
        let others = content;
        return (Raw { text: None, others }, later);
    }
    let start = Instant::now();
    let text = clipboard.data::<u16>(CF_UNICODETEXT.0 as u32);
    if text.as_ref().is_some_and(|text| !is_blank(text)) {
        let is_long = text.as_ref().is_some_and(|text| text.len() > LONG);
        if may_wait && (is_long || start.elapsed() > SLOW) {
            let is_there = |id| unsafe { IsClipboardFormatAvailable(id) }.is_ok();
            later.extend(is_there(formats.html).then_some(Format::Html));
            later.extend(is_there(formats.rtf).then_some(Format::Rtf));
        } else {
            content.html = clipboard.data(formats.html);
            content.rtf = clipboard.data(formats.rtf);
        }
    } else {
        (content.png, content.dib) = picture(clipboard);
    }
    let others = content;
    (Raw { text, others }, later)
}

/// A picture as PNG or, if there is none, as a bitmap.
fn picture(clipboard: &OpenedClipboard) -> (Option<Vec<u8>>, Option<Vec<u8>>) {
    match clipboard.data(formats().png) {
        None => (None, clipboard.data(CF_DIB.0 as u32)),
        png => (png, None),
    }
}

fn until_zero(mut data: Vec<u8>) -> Vec<u8> {
    if let Some(end) = data.iter().position(|byte| *byte == 0) {
        data.truncate(end);
    }
    data
}

/// Changes whenever something is copied. After writing, it is only final when the clipboard was
/// closed, because Windows then adds formats of its own.
pub fn state() -> u32 {
    unsafe { GetClipboardSequenceNumber() }
}

/// The state, if what Xuan wrote still is there.
pub fn state_if_ours() -> Option<u32> {
    // In this order, the state of a copy that comes now is never taken for ours.
    let state = state();
    is_ours().then_some(state)
}

/// Replaces the clipboard content.
pub fn write(content: &Content) -> Result<()> {
    let dib = bitmap(content)?;
    fill(&OpenedClipboard::to_write()?, content, dib)
}

/// Writes `content` only if the clipboard still is in this state.
pub fn write_over(content: &Content, expected: u32) -> Result<()> {
    let dib = bitmap(content)?;
    let clipboard = OpenedClipboard::to_write()?;
    if state() == expected {
        fill(&clipboard, content, dib)?;
    }
    Ok(())
}

/// Writes `content` and returns what was there before. Nothing can be copied in between. In the
/// state `known`, what was there is known and not returned. A copy that was not `seen` yet stays
/// there for a moment.
pub fn exchange(
    content: &Content,
    known: Option<u32>,
    seen: impl Fn(u32) -> bool,
) -> Result<Option<Content>> {
    let dib = bitmap(content)?;
    let mut clipboard = OpenedClipboard::to_write()?;
    for _ in 0..5 {
        if is_ours() || seen(state()) {
            break;
        }
        drop(clipboard);
        std::thread::sleep(Duration::from_millis(20));
        clipboard = OpenedClipboard::to_write()?;
    }
    let before = (known != Some(state())).then(|| raw_contents(&clipboard, false).0);
    fill(&clipboard, content, dib)?;
    drop(clipboard);
    Ok(before.map(Content::from))
}

/// The bitmap that belongs to a picture. Decoding takes a while, so this comes before the
/// clipboard is opened, which keeps other programs from using it.
fn bitmap(content: &Content) -> Result<Option<Cow<'_, [u8]>>> {
    Ok(match (&content.dib, &content.png) {
        (Some(dib), _) => Some(dib.into()),
        (None, Some(png)) => Some(image::dib_from_pixels(&image::decode(png)?).into()),
        (None, None) => None,
    })
}

fn fill(clipboard: &OpenedClipboard, content: &Content, dib: Option<Cow<[u8]>>) -> Result<()> {
    let formats = formats();
    unsafe { EmptyClipboard()? };
    clipboard.set(formats.marker, &[1])?;
    if !content.files.is_empty() {
        clipboard.set(CF_HDROP.0 as u32, &drop_files(&content.files))?;
        let effect: u32 = if content.cut { 2 } else { 5 };
        clipboard.set(formats.drop_effect, &effect.to_le_bytes())?;
    }
    if let Some(text) = &content.text {
        let data: Vec<u8> = text
            .encode_utf16()
            .chain([0])
            .flat_map(u16::to_le_bytes)
            .collect();
        clipboard.set(CF_UNICODETEXT.0 as u32, &data)?;
    }
    for (format, data) in [(formats.html, &content.html), (formats.rtf, &content.rtf)] {
        if let Some(data) = data {
            clipboard.set(format, &[data, [0].as_slice()].concat())?;
        }
    }
    if let Some(png) = &content.png {
        clipboard.set(formats.png, png)?;
    }
    if let Some(dib) = &dib {
        clipboard.set(CF_DIB.0 as u32, dib)?;
    }
    Ok(())
}

fn drop_files(files: &[PathBuf]) -> Vec<u8> {
    // DROPFILES: offset of the list, drop point, non-client flag, wide character flag.
    let mut data = Vec::new();
    data.extend(20u32.to_le_bytes());
    data.extend([0; 12]);
    data.extend(1u32.to_le_bytes());
    for file in files {
        data.extend(
            HSTRING::from(file.as_os_str())
                .iter()
                .flat_map(|unit| unit.to_le_bytes()),
        );
        data.extend([0, 0]);
    }
    data.extend([0, 0]);
    data
}

impl Content {
    fn picture_file(&self) -> Option<&Path> {
        match &self.files[..] {
            [file] if image::is_picture(file) => Some(file),
            _ => None,
        }
    }

    /// Looks at a copied picture file. Many of them are temporary and would soon be missing, so
    /// their content is read unless the program provided the picture as well.
    pub fn read_picture_file(&mut self, limit: Limit) {
        let Some(file) = self.picture_file() else {
            return;
        };
        if self.png.is_some() || self.dib.is_some() {
            let finished = (!is_in_cloud(file)).then(|| finished(file)).flatten();
            let is_near = finished.is_some() && !is_on_network(file);
            if !(is_near && image::has_more_frames(file)) {
                self.stamp = finished.or_else(|| Stamp::of(file));
                return;
            }
        }
        if let Ok((file, stamp)) = read_picture(file, limit) {
            (self.original, self.stamp) = (Some(file), Some(stamp));
        }
        // What a program provides with an animation is only a part of it.
        (self.png, self.dib) = (None, None);
    }

    /// Prepares the content for the history. `None` if there is nothing worth recording.
    pub fn into_entry(self) -> Result<Option<NewEntry>> {
        if !self.files.is_empty() {
            let lines: Vec<_> = self
                .files
                .iter()
                .map(|path| path.to_string_lossy())
                .collect();
            let list = lines.join("\n");
            let preview = listed(&lines).join("\n");
            let picture = match self.original {
                Some(file) => original_entry(file).map(Some),
                None => picture_entry(self.png, self.dib),
            };
            // If the picture is not readable, the file still is worth recording.
            if let Ok(Some(mut entry)) = picture {
                entry.preview = preview;
                entry.payloads.push((Format::Files, list.into_bytes()));
                let stamp = self.stamp.map(|stamp| (Format::Stamp, stamp.bytes()));
                entry.payloads.extend(stamp);
                return Ok(Some(entry));
            }
            return Ok(Some(NewEntry {
                kind: Kind::Files,
                identity: identity("files", list.to_lowercase().into_bytes()),
                preview,
                length: self.files.len(),
                width: 0,
                height: 0,
                payloads: vec![(Format::Files, list.into_bytes())],
                later: Vec::new(),
            }));
        }
        if let Some(text) = self.text.filter(|text| !text.trim().is_empty()) {
            let mut payloads = Vec::new();
            payloads.extend(self.html.map(|html| (Format::Html, html)));
            payloads.extend(self.rtf.map(|rtf| (Format::Rtf, rtf)));
            payloads.push((Format::Text, text.clone().into_bytes()));
            return Ok(Some(NewEntry {
                kind: if is_link(&text) {
                    Kind::Link
                } else {
                    Kind::Text
                },
                preview: text.trim_start().chars().take(PREVIEW_LENGTH).collect(),
                length: text.chars().count(),
                identity: identity("text", text.into_bytes()),
                width: 0,
                height: 0,
                payloads,
                later: Vec::new(),
            }));
        }
        picture_entry(self.png, self.dib)
    }

    /// Loads an entry for pasting. `None` if the entry no longer exists.
    pub fn load(store: &Store, entry: i64, plain: bool) -> Result<Option<Self>> {
        let text = |data: Vec<u8>| String::from_utf8_lossy(&data).into_owned();
        let mut content = Self {
            text: store.payload(entry, Format::Text)?.map(text),
            files: store
                .payload(entry, Format::Files)?
                .map(|data| text(data).lines().map(PathBuf::from).collect())
                .unwrap_or_default(),
            ..Default::default()
        };
        if plain && content.text.is_none() && !content.files.is_empty() {
            let lines: Vec<_> = content
                .files
                .iter()
                .map(|path| path.to_string_lossy())
                .collect();
            return Ok(Some(Self {
                text: Some(lines.join("\r\n")),
                ..Default::default()
            }));
        }
        if !plain {
            content.html = store.payload(entry, Format::Html)?;
            content.rtf = store.payload(entry, Format::Rtf)?;
        }
        content.png = store.payload(entry, Format::Png)?;
        let original = store.payload(entry, Format::Original)?;
        if content.png.is_some() || original.is_some() {
            // Programs may have used the same name for another picture meanwhile.
            let stamp = store.payload(entry, Format::Stamp)?;
            let is_same =
                |file: &PathBuf| is_unchanged(file, stamp.as_deref(), original.as_deref());
            if !content.files.iter().all(is_same) {
                content.files.clear();
            }
        }
        if let Some(original) = original.filter(|_| content.files.is_empty()) {
            content.png = Some(image::to_png(original)?);
        }
        let empty = content.text.is_none() && content.files.is_empty() && content.png.is_none();
        Ok((!empty).then_some(content))
    }

    /// Files that were moved or deleted since they were copied.
    pub fn has_missing_files(&self) -> bool {
        self.files.iter().any(|file| !exists(file))
    }
}

/// The first files of a copy. How an entry looks depends on whether all of them are pictures, so
/// one that is not has to be there.
fn listed<'a>(files: &[Cow<'a, str>]) -> Vec<Cow<'a, str>> {
    let is_picture = |file: &Cow<str>| image::is_picture(Path::new(&**file));
    let (first, rest) = files.split_at(files.len().min(LISTED_FILES));
    let mut listed = first.to_vec();
    if first.iter().all(is_picture)
        && let Some(other) = rest.iter().find(|file| !is_picture(file))
        && let Some(last) = listed.last_mut()
    {
        *last = other.clone();
    }
    listed
}

/// Whether a file still is as it was when it was copied. Without a stamp and the content, all
/// that can be told is whether it is there.
fn is_unchanged(file: &Path, stamp: Option<&[u8]>, original: Option<&[u8]>) -> bool {
    let Some(now) = Stamp::of(file) else {
        return false;
    };
    if stamp.is_some_and(|stamp| stamp == now.bytes()) {
        return true;
    }
    match original {
        // The same picture may have another time, for example after it was restored.
        Some(original) => {
            now.length == original.len() as u64
                && !is_in_cloud(file)
                && !is_on_network(file)
                && std::fs::read(file).is_ok_and(|data| data == original)
        }
        None => stamp.is_none(),
    }
}

fn picture_entry(png: Option<Vec<u8>>, dib: Option<Vec<u8>>) -> Result<Option<NewEntry>> {
    let file = match (&png, &dib) {
        (Some(png), _) => png.clone(),
        (None, Some(dib)) => image::bmp_from_dib(dib).ok_or("无法识别的图片")?,
        (None, None) => return Ok(None),
    };
    let pixels = image::decode(&file)?;
    let png = match png {
        Some(png) => png,
        None => image::encode_png(&pixels)?,
    };
    entry_of_pixels(pixels, (Format::Png, png)).map(Some)
}

fn original_entry(file: Vec<u8>) -> Result<NewEntry> {
    let pixels = image::decode(&file)?;
    // Animations may begin with the same picture and still be different.
    let whole = image::has_more_frames(&file).then(|| identity("animation", file.clone()));
    let mut entry = entry_of_pixels(pixels, (Format::Original, file))?;
    if let Some(whole) = whole {
        entry.identity = whole;
    }
    Ok(entry)
}

/// A picture that was made in the panel, for the history.
pub fn picture_from_pixels(pixels: Pixels) -> Result<NewEntry> {
    let png = image::encode_png(&pixels)?;
    entry_of_pixels(pixels, (Format::Png, png))
}

fn entry_of_pixels(pixels: Pixels, file: (Format, Vec<u8>)) -> Result<NewEntry> {
    let thumbnail = image::thumbnail(&pixels)?;
    let (width, height) = (pixels.width, pixels.height);
    Ok(NewEntry {
        kind: Kind::Image,
        identity: identity(&format!("image {width}x{height}"), pixels.data),
        preview: String::new(),
        length: 0,
        width,
        height,
        payloads: vec![file, (Format::Thumbnail, thumbnail)],
        later: Vec::new(),
    })
}

/// The content of a picture file for the history, and how the file was then.
pub fn read_picture(path: &Path, limit: Limit) -> std::result::Result<(Vec<u8>, Stamp), Refusal> {
    // One picture must not push everything else out of the history.
    let most = MAX_ORIGINAL.min(limit.bytes / 8) as u64;
    if is_on_network(path) {
        return Err(Refusal::OnNetwork);
    }
    if is_in_cloud(path) {
        return Err(Refusal::InCloud);
    }
    let is_large = |stamp: Stamp| stamp.length > most;
    if Stamp::of(path).is_some_and(is_large) {
        return Err(Refusal::TooLarge);
    }
    let stamp = finished(path).ok_or(Refusal::Unreadable)?;
    if is_large(stamp) {
        return Err(Refusal::TooLarge);
    }
    let file = std::fs::read(path).map_err(|_| Refusal::Unreadable)?;
    if Stamp::of(path) != Some(stamp) {
        return Err(Refusal::Unreadable);
    }
    let size = image::size_of(&file).map_err(|_| Refusal::Unreadable)?;
    if is_too_large(size) {
        return Err(Refusal::TooLarge);
    }
    Ok((file, stamp))
}

/// Whether a picture has too many pixels to have all of them in memory.
pub fn is_too_large((width, height): (u32, u32)) -> bool {
    width as u64 * height as u64 > MAX_PIXELS
}

pub fn is_on_network(path: &Path) -> bool {
    const DRIVE_REMOTE: u32 = 4;
    let root = path.ancestors().last().unwrap_or(path);
    let root = HSTRING::from(root.as_os_str());
    root.starts_with(&[b'\\' as u16; 2]) || unsafe { GetDriveTypeW(&root) } == DRIVE_REMOTE
}

/// Whether reading a file would download it first.
pub fn is_in_cloud(path: &Path) -> bool {
    let absent = FILE_ATTRIBUTE_OFFLINE
        | FILE_ATTRIBUTE_RECALL_ON_OPEN
        | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS;
    std::fs::metadata(path).is_ok_and(|metadata| metadata.file_attributes() & absent.0 != 0)
}

/// Waits a little for the program that copied a file to finish it. A picture of which only the
/// beginning was written looks complete, so its content does not tell.
fn finished(path: &Path) -> Option<Stamp> {
    let is_written = || {
        let others = FILE_SHARE_READ | FILE_SHARE_DELETE;
        let file = OpenOptions::new()
            .read(true)
            .share_mode(others.0)
            .open(path);
        file.is_err_and(|error| error.raw_os_error() == Some(ERROR_SHARING_VIOLATION.0 as i32))
    };
    let mut before = None;
    for _ in 0..20 {
        let stamp = Stamp::of(path)?;
        let rests = stamp.is_old() || before == Some(stamp);
        if rests && !is_written() {
            return Some(stamp);
        }
        before = Some(stamp);
        std::thread::sleep(Duration::from_millis(100));
    }
    None
}

pub fn exists(file: &Path) -> bool {
    std::fs::symlink_metadata(file).is_ok()
}

/// The kind goes last, so large image data does not have to be moved.
fn identity(kind: &str, mut data: Vec<u8>) -> Vec<u8> {
    data.extend(kind.as_bytes());
    data
}

fn is_link(text: &str) -> bool {
    let text = text.trim();
    if text.len() > 4096 || text.contains(char::is_whitespace) {
        return false;
    }
    let lower = text.to_ascii_lowercase();
    ["http://", "https://", "ftp://"]
        .iter()
        .find_map(|scheme| lower.strip_prefix(scheme))
        .or_else(|| lower.strip_prefix("www."))
        .is_some_and(|rest| rest.starts_with(|first: char| first.is_alphanumeric() || first == '['))
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::win::{initialize_com, test_dir, with_private_clipboard};
    use windows::Win32::Graphics::Imaging::GUID_ContainerFormatGif;

    const LIMIT: Limit = Limit {
        count: 500,
        bytes: 1 << 30,
    };

    fn round_trip(content: Content) -> Content {
        with_private_clipboard(move |_| {
            write(&content).unwrap();
            assert!(is_ours());
            read().unwrap()
        })
    }

    #[test]
    fn text_with_formatting_round_trips() {
        let content = Content {
            text: Some("你好 🎉\r\nline".to_owned()),
            html: Some("Version:0.9\r\n<b>你好</b>".into()),
            rtf: Some(b"{\\rtf1 hi}".to_vec()),
            ..Default::default()
        };
        assert_eq!(round_trip(content.clone()), content);
    }

    #[test]
    fn files_round_trip_and_keep_cut() {
        for cut in [false, true] {
            let files = vec!["C:\\中文 文件.txt".into(), "D:\\folder".into()];
            let content = Content {
                files,
                cut,
                ..Default::default()
            };
            assert_eq!(round_trip(content.clone()), content);
        }
    }

    #[test]
    fn images_survive_the_history() {
        let pixels = Pixels {
            width: 2,
            height: 2,
            data: (0..4).flat_map(|i| [i, 9, 99, 255]).collect(),
        };
        let result = with_private_clipboard(move |_| {
            initialize_com();
            // As a screenshot tool would provide it: only a bitmap.
            let dib = Some(image::dib_from_pixels(&pixels));
            write(&Content {
                dib,
                ..Default::default()
            })
            .unwrap();
            let entry = read().unwrap().into_entry().unwrap().unwrap();
            assert_eq!((entry.kind, entry.width, entry.height), (Kind::Image, 2, 2));

            let mut store = Store::open(&test_dir("clipboard-image")).unwrap();
            let id = store.add(&entry, None, 1, LIMIT).unwrap().unwrap();
            write(&Content::load(&store, id, false).unwrap().unwrap()).unwrap();
            // The same picture as PNG counts as the same content.
            let again = read().unwrap();
            assert!(again.png.is_some());
            let same = store
                .add(&again.into_entry().unwrap().unwrap(), None, 2, LIMIT)
                .unwrap();
            assert_eq!(same, Some(id));
            pixels.data
        });
        assert_eq!(result.len(), 16);
    }

    #[test]
    fn pictures_copied_with_their_file_outlive_it() {
        let directory = test_dir("clipboard-picture-file");
        let file = directory.join("shot.png");
        with_private_clipboard(move |_| {
            initialize_com();
            let pixels = Pixels {
                width: 2,
                height: 1,
                data: vec![1, 2, 3, 255, 4, 5, 6, 255],
            };
            let png = image::encode_png(&pixels).unwrap();
            std::fs::write(&file, &png).unwrap();
            let copied = Content {
                png: Some(png),
                files: vec![file.clone()],
                ..Default::default()
            };
            write(&copied).unwrap();
            let entry = read().unwrap().into_entry().unwrap().unwrap();
            assert_eq!((entry.kind, entry.width), (Kind::Image, 2));
            assert_eq!(entry.preview, file.to_string_lossy());

            let mut store = Store::open(&directory.join("data")).unwrap();
            let id = store.add(&entry, None, 1, LIMIT).unwrap().unwrap();
            let loaded = Content::load(&store, id, false).unwrap().unwrap();
            assert_eq!(loaded, copied);
            std::fs::remove_file(&file).unwrap();
            let loaded = Content::load(&store, id, false).unwrap().unwrap();
            assert!(loaded.files.is_empty() && loaded.png == copied.png);

            // Screenshot tools use the same name again and again.
            std::fs::write(&file, b"first").unwrap();
            let mut content = copied.clone();
            content.read_picture_file(LIMIT);
            let entry = content.into_entry().unwrap().unwrap();
            assert_eq!(store.add(&entry, None, 2, LIMIT).unwrap(), Some(id));
            let files = || Content::load(&store, id, false).unwrap().unwrap().files;
            assert_eq!(files(), std::slice::from_ref(&file));
            std::fs::write(&file, b"another").unwrap();
            assert!(files().is_empty());

            // A picture that cannot be read does not keep the file out of the history.
            let broken = Content {
                png: Some(b"broken".to_vec()),
                files: vec![file],
                ..Default::default()
            };
            assert_eq!(broken.into_entry().unwrap().unwrap().kind, Kind::Files);
        });
    }

    #[test]
    fn copied_picture_files_outlive_the_file() {
        initialize_com();
        let directory = test_dir("clipboard-picture-only");
        let file = directory.join("临时.png");
        let picture = |shade: u8| {
            let pixels = Pixels {
                width: 2,
                height: 1,
                data: vec![shade, 2, 3, 255, 4, 5, 6, 255],
            };
            image::encode_png(&pixels).unwrap()
        };
        let mut store = Store::open(&directory.join("data")).unwrap();
        let mut copy = |shade: u8, time: i64| {
            std::fs::write(&file, picture(shade)).unwrap();
            let mut content = Content {
                files: vec![file.clone()],
                ..Default::default()
            };
            content.read_picture_file(LIMIT);
            let entry = content.into_entry().unwrap().unwrap();
            assert_eq!(entry.kind, Kind::Image);
            store.add(&entry, None, time, LIMIT).unwrap().unwrap()
        };
        // Both have the same name, but are different pictures.
        let (first, second) = (copy(10, 1), copy(90, 2));
        assert_ne!(first, second);
        let load = |id| Content::load(&store, id, false).unwrap().unwrap();
        // While the file is there, it is pasted as it was copied.
        assert_eq!((load(second).files.len(), load(second).png), (1, None));
        assert_eq!(
            (load(first).files.len(), load(first).png),
            (0, Some(picture(10)))
        );
        // Only its time is different.
        let touched = std::fs::File::options().write(true).open(&file).unwrap();
        touched.set_modified(UNIX_EPOCH).unwrap();
        drop(touched);
        assert_eq!(load(second).files.len(), 1);
        std::fs::remove_file(&file).unwrap();
        assert_eq!(load(second).png, Some(picture(90)));
        assert!(!load(second).has_missing_files());
        assert_eq!(store.picture(first).unwrap(), Some(picture(10)));
    }

    #[test]
    fn only_small_pictures_are_read() {
        initialize_com();
        let directory = test_dir("clipboard-picture-size");
        let read = |name: &str, data: &[u8], bytes: i64| {
            let file = directory.join(name);
            std::fs::write(&file, data).unwrap();
            read_picture(&file, Limit { count: 9, bytes }).map(|(file, _)| file == data)
        };
        let pixels = Pixels {
            width: 1,
            height: 1,
            data: vec![0; 4],
        };
        let png = image::encode_png(&pixels).unwrap();
        assert_eq!(read("a.png", &png, 1 << 20), Ok(true));
        assert_eq!(read("a.png", &png, 80), Err(Refusal::TooLarge));
        let broken = read("broken.png", b"broken", 1 << 20);
        assert_eq!(broken, Err(Refusal::Unreadable));
        let gone = read_picture(&directory.join("gone.png"), LIMIT);
        assert_eq!(gone, Err(Refusal::Unreadable));
        let share = read_picture(Path::new("\\\\server\\share\\a.png"), LIMIT);
        assert_eq!(share, Err(Refusal::OnNetwork));
        let mut text = Content {
            files: vec![directory.join("a.txt")],
            ..Default::default()
        };
        std::fs::write(&text.files[0], &png).unwrap();
        text.read_picture_file(LIMIT);
        assert!(text.original.is_none());
    }

    #[test]
    fn pictures_are_read_when_they_are_complete() {
        initialize_com();
        let file = test_dir("clipboard-picture-slow").join("a.png");
        let pixels = Pixels {
            width: 40,
            height: 40,
            data: (0..40 * 40 * 4)
                .map(|index| (index * 7 % 251) as u8)
                .collect(),
        };
        let png = image::encode_png(&pixels).unwrap();
        let (start, rest) = png.split_at(png.len() / 2);
        // The size is known from the start of the file already.
        assert_eq!(image::size_of(start).unwrap(), (40, 40));
        let mut writer = std::fs::File::create(&file).unwrap();
        std::thread::scope(|scope| {
            use std::io::Write;
            writer.write_all(start).unwrap();
            let reader = scope.spawn(|| {
                initialize_com();
                read_picture(&file, LIMIT)
            });
            std::thread::sleep(Duration::from_millis(350));
            writer.write_all(rest).unwrap();
            drop(writer);
            assert_eq!(reader.join().unwrap().unwrap().0, png);
        });
    }

    #[test]
    fn files_without_a_time_are_read() {
        initialize_com();
        let path = test_dir("clipboard-picture-time").join("a.png");
        let pixels = Pixels {
            width: 1,
            height: 1,
            data: vec![0; 4],
        };
        let png = image::encode_png(&pixels).unwrap();
        std::fs::write(&path, &png).unwrap();
        let file = std::fs::File::options().write(true).open(&path).unwrap();
        file.set_modified(UNIX_EPOCH - Duration::from_secs(1 << 32))
            .unwrap();
        drop(file);
        assert_eq!(read_picture(&path, LIMIT).unwrap().0, png);
    }

    #[test]
    fn one_other_file_among_many_pictures_is_noticed() {
        let entry = |last: &str| {
            let names = (0..24).map(|index| format!("C:\\{index}.png"));
            let content = Content {
                files: names.chain([last.to_owned()]).map(PathBuf::from).collect(),
                ..Default::default()
            };
            content.into_entry().unwrap().unwrap()
        };
        let (pictures, mixed) = (entry("C:\\24.png"), entry("C:\\24.pdf"));
        assert_eq!((pictures.length, mixed.length), (25, 25));
        assert_eq!(pictures.preview.lines().last(), Some("C:\\19.png"));
        assert_eq!(mixed.preview.lines().last(), Some("C:\\24.pdf"));
        assert_eq!(mixed.preview.lines().count(), LISTED_FILES);
    }

    /// Two pictures that follow each other.
    fn animation(shades: [u8; 2]) -> Vec<u8> {
        let frames = shades.map(|shade| Pixels {
            width: 2,
            height: 2,
            data: [shade, shade, shade, 255].repeat(4),
        });
        image::tests::encode(&GUID_ContainerFormatGif, &frames, None)
    }

    #[test]
    fn animations_that_begin_alike_stay_apart() {
        initialize_com();
        let directory = test_dir("clipboard-animations");
        let mut store = Store::open(&directory).unwrap();
        let mut copy = |name: &str, file: &[u8], png: Option<Vec<u8>>| {
            let path = directory.join(name);
            std::fs::write(&path, file).unwrap();
            let mut content = Content {
                files: vec![path],
                png,
                ..Default::default()
            };
            content.read_picture_file(LIMIT);
            let entry = content.into_entry().unwrap().unwrap();
            store.add(&entry, None, 1, LIMIT).unwrap().unwrap()
        };
        let (first, second) = (animation([0, 255]), animation([0, 0]));
        let id = copy("a.gif", &first, None);
        assert_ne!(copy("b.gif", &second, None), id);
        assert_eq!(copy("c.gif", &first, None), id);
        // Nor does the picture count that a program provides as well.
        let pixels = image::decode(&first).unwrap();
        let png = image::encode_png(&pixels).unwrap();
        assert_eq!(copy("d.gif", &first, Some(png.clone())), id);
        let still = copy("e.png", &png, None);
        assert_ne!(still, id);
        // The chunk that only animations have follows the header.
        let chunk = b"\0\0\0\x08acTL\0\0\0\x02\0\0\0\0\xf3\x8d\x93\x70";
        let animated = [&png[..33], chunk, &png[33..]].concat();
        assert_ne!(copy("f.png", &animated, Some(png)), still);
    }

    #[test]
    fn a_picture_made_here_is_the_same_as_a_copied_one() {
        initialize_com();
        let pixels = Pixels {
            width: 3,
            height: 2,
            data: (0..24).map(|part| part * 10).collect(),
        };
        let png = image::encode_png(&pixels).unwrap();
        let copied = picture_entry(Some(png), None).unwrap().unwrap();
        let made = picture_from_pixels(pixels).unwrap();
        assert_eq!(made.identity, copied.identity);
        assert_eq!(made.payloads, copied.payloads);
    }

    #[test]
    fn windows_keeps_no_copy_of_large_content_after_releasing_it() {
        with_private_clipboard(|_| {
            const LENGTH: usize = 32 << 20;
            let content = Content {
                text: Some("a".repeat(LENGTH / 2)),
                ..Default::default()
            };
            write(&content).unwrap();
            let (start, before) = {
                let clipboard = OpenedClipboard::to_read().unwrap();
                clipboard.data::<u8>(CF_UNICODETEXT.0 as u32).unwrap();
                let start = unsafe {
                    let memory = HGLOBAL(GetClipboardData(CF_UNICODETEXT.0 as u32).unwrap().0);
                    let start = GlobalLock(memory) as usize;
                    let _ = GlobalUnlock(memory);
                    start
                };
                (start, state())
            };
            let is_kept = || unsafe {
                let mut region = MEMORY_BASIC_INFORMATION::default();
                let length = size_of_val(&region);
                VirtualQuery(Some(start as *const _), &mut region, length);
                region.State == MEM_COMMIT && region.RegionSize >= LENGTH
            };
            assert!(is_kept() && holds_much());
            release_memory();
            assert_eq!((is_kept(), holds_much()), (false, false));
            assert_eq!(state(), before);
            assert_eq!(read().unwrap(), content);
        });
    }

    #[test]
    fn text_ends_at_its_first_zero_and_survives_broken_characters() {
        let units = |text: &str| text.encode_utf16().collect::<Vec<_>>();
        for text in ["", "plain", "中文 ñ 🎉\r\n", " \t"] {
            assert_eq!(text_of(&units(text)), text);
            let more = [units(text), vec![0, 65]].concat();
            assert_eq!(text_of(&more), text);
            assert_eq!(is_blank(&more), text.trim().is_empty(), "{text}");
        }
        assert_eq!(text_of(&[0x61, 0xd83c, 0x62]), "a\u{fffd}b");
    }

    #[test]
    fn only_one_thread_at_a_time_has_the_clipboard_open() {
        with_private_clipboard(|_| {
            let opened = OpenedClipboard::to_read().unwrap();
            let (sender, answer) = std::sync::mpsc::channel();
            let other = std::thread::spawn(move || {
                sender.send(OpenedClipboard::to_read().is_ok()).unwrap();
            });
            assert!(answer.recv_timeout(Duration::from_millis(100)).is_err());
            drop(opened);
            assert!(answer.recv().unwrap());
            other.join().unwrap();
        });
    }

    #[test]
    fn what_was_there_is_exchanged_in_one_go() {
        with_private_clipboard(|_| {
            let text = |text: &str| Content {
                text: Some(text.to_owned()),
                ..Default::default()
            };
            write(&text("first")).unwrap();
            let before = exchange(&text("second"), None, |_| true).unwrap();
            assert_eq!(before, Some(text("first")));
            let known = state_if_ours();
            assert!(known.is_some());
            let before = exchange(&text("third"), known, |_| true).unwrap();
            assert!(before.is_none());
            let pasted = state_if_ours().unwrap();
            write_over(&text("late"), pasted - 1).unwrap();
            assert_eq!(read().unwrap(), text("third"));
            write_over(&text("back"), pasted).unwrap();
            assert_eq!(read().unwrap(), text("back"));
        });
    }

    #[test]
    fn plain_paste_drops_formatting() {
        let mut store = Store::open(&test_dir("clipboard-plain")).unwrap();
        let content = Content {
            text: Some("a".into()),
            html: Some(b"<b>a</b>".to_vec()),
            ..Default::default()
        };
        let entry = content.clone().into_entry().unwrap().unwrap();
        let id = store.add(&entry, None, 1, LIMIT).unwrap().unwrap();
        assert_eq!(Content::load(&store, id, false).unwrap().unwrap(), content);
        assert_eq!(Content::load(&store, id, true).unwrap().unwrap().html, None);
        store.delete(&[id]).unwrap();
        assert!(Content::load(&store, id, false).unwrap().is_none());
    }

    #[test]
    fn links_are_recognized() {
        for link in [
            "https://example.com/a?b=1",
            " www.example.com\r\n",
            "http://[::1]/",
        ] {
            assert!(is_link(link), "{link}");
        }
        for text in [
            "https://a.com and more",
            "www.",
            "https://",
            "example.com",
            "http",
        ] {
            assert!(!is_link(text), "{text}");
        }
    }

    #[test]
    fn blank_text_is_not_recorded() {
        let content = Content {
            text: Some(" \r\n".into()),
            ..Default::default()
        };
        assert!(content.into_entry().unwrap().is_none());
    }
}
