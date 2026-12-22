//! Reading from and writing to the system clipboard.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL, HWND};
use windows::Win32::System::DataExchange::*;
use windows::Win32::System::Memory::*;
use windows::Win32::System::Ole::{CF_DIB, CF_HDROP, CF_UNICODETEXT};
use windows::Win32::UI::Shell::{DragQueryFileW, HDROP};
use windows::core::{HSTRING, w};

use crate::image;
use crate::store::{Format, Kind, NewEntry, PREVIEW_LENGTH, Store};
use crate::win::Result;

const THUMBNAIL_WIDTH: u32 = 712;
const THUMBNAIL_HEIGHT: u32 = 320;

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
    pub files: Vec<PathBuf>,
    /// The files were cut, so pasting moves them.
    pub cut: bool,
}

struct OpenedClipboard;

impl OpenedClipboard {
    /// Another program may hold the clipboard for a moment, so this retries for a while.
    fn new(owner: Option<HWND>) -> Result<Self> {
        let mut result = Ok(());
        for _ in 0..25 {
            result = unsafe { OpenClipboard(owner) };
            if result.is_ok() {
                return Ok(Self);
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        Err(result.unwrap_err().into())
    }

    fn data(&self, format: u32) -> Option<Vec<u8>> {
        unsafe {
            IsClipboardFormatAvailable(format).ok()?;
            let memory = HGLOBAL(GetClipboardData(format).ok()?.0);
            let start = GlobalLock(memory);
            if start.is_null() {
                return None;
            }
            let data = std::slice::from_raw_parts(start.cast::<u8>(), GlobalSize(memory)).to_vec();
            let _ = GlobalUnlock(memory);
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
    }
}

pub fn is_ours() -> bool {
    unsafe { IsClipboardFormatAvailable(formats().marker).is_ok() }
}

pub fn read() -> Result<Content> {
    let formats = formats();
    let clipboard = OpenedClipboard::new(None)?;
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
            content.cut = clipboard.data(formats.drop_effect).is_some_and(|effect| {
                effect
                    .first()
                    .is_some_and(|bits| bits & DROPEFFECT_MOVE != 0)
            });
        }
    }
    if !content.files.is_empty() {
        return Ok(content);
    }
    content.text = clipboard.data(CF_UNICODETEXT.0 as u32).map(|data| {
        let units: Vec<u16> = data
            .chunks_exact(2)
            .map(|unit| u16::from_le_bytes([unit[0], unit[1]]))
            .take_while(|unit| *unit != 0)
            .collect();
        String::from_utf16_lossy(&units)
    });
    if content
        .text
        .as_ref()
        .is_some_and(|text| !text.trim().is_empty())
    {
        content.html = clipboard.data(formats.html).map(until_zero);
        content.rtf = clipboard.data(formats.rtf).map(until_zero);
        return Ok(content);
    }
    content.png = clipboard.data(formats.png);
    if content.png.is_none() {
        content.dib = clipboard.data(CF_DIB.0 as u32);
    }
    Ok(content)
}

fn until_zero(mut data: Vec<u8>) -> Vec<u8> {
    if let Some(end) = data.iter().position(|byte| *byte == 0) {
        data.truncate(end);
    }
    data
}

/// Replaces the clipboard content. `owner` must be a window of this process.
pub fn write(owner: HWND, content: &Content) -> Result<()> {
    let formats = formats();
    // Decode before taking the clipboard, so other programs never wait for it.
    let dib = match (&content.dib, &content.png) {
        (Some(dib), _) => Some(dib.clone()),
        (None, Some(png)) => Some(image::dib_from_pixels(&image::decode(png)?)),
        (None, None) => None,
    };
    let clipboard = OpenedClipboard::new(Some(owner))?;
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
    /// Prepares the content for the history. `None` if there is nothing worth recording.
    pub fn into_entry(self) -> Result<Option<NewEntry>> {
        if !self.files.is_empty() {
            let lines: Vec<_> = self
                .files
                .iter()
                .map(|path| path.to_string_lossy())
                .collect();
            let list = lines.join("\n");
            return Ok(Some(NewEntry {
                kind: Kind::Files,
                identity: identity("files", list.to_lowercase().into_bytes()),
                preview: lines[..lines.len().min(20)].join("\n"),
                length: self.files.len(),
                width: 0,
                height: 0,
                payloads: vec![(Format::Files, list.into_bytes())],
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
            }));
        }
        let file = match (&self.png, &self.dib) {
            (Some(png), _) => png.clone(),
            (None, Some(dib)) => image::bmp_from_dib(dib).ok_or("无法识别的图片")?,
            (None, None) => return Ok(None),
        };
        let pixels = image::decode(&file)?;
        let png = match self.png {
            Some(png) => png,
            None => image::encode_png(&pixels)?,
        };
        let thumbnail = image::thumbnail(&pixels, THUMBNAIL_WIDTH, THUMBNAIL_HEIGHT)?;
        let (width, height) = (pixels.width, pixels.height);
        Ok(Some(NewEntry {
            kind: Kind::Image,
            identity: identity(&format!("image {width}x{height}"), pixels.data),
            preview: String::new(),
            length: 0,
            width,
            height,
            payloads: vec![(Format::Png, png), (Format::Thumbnail, thumbnail)],
        }))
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
        let empty = content.text.is_none() && content.files.is_empty() && content.png.is_none();
        Ok((!empty).then_some(content))
    }

    /// Files that were moved or deleted since they were copied.
    pub fn has_missing_files(&self) -> bool {
        self.files.iter().any(|file| !exists(file))
    }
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
    use crate::image::Pixels;
    use crate::win::{initialize_com, test_dir, with_private_clipboard};

    const LIMIT: crate::store::Limit = crate::store::Limit {
        count: 500,
        bytes: 1 << 30,
    };

    fn round_trip(content: Content) -> Content {
        with_private_clipboard(move |window| {
            write(window, &content).unwrap();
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
        let result = with_private_clipboard(move |window| {
            initialize_com();
            // As a screenshot tool would provide it: only a bitmap.
            let dib = Some(image::dib_from_pixels(&pixels));
            write(
                window,
                &Content {
                    dib,
                    ..Default::default()
                },
            )
            .unwrap();
            let entry = read().unwrap().into_entry().unwrap().unwrap();
            assert_eq!((entry.kind, entry.width, entry.height), (Kind::Image, 2, 2));

            let mut store = Store::open(&test_dir("clipboard-image")).unwrap();
            let id = store.add(&entry, None, 1, LIMIT).unwrap().unwrap();
            write(window, &Content::load(&store, id, false).unwrap().unwrap()).unwrap();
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
