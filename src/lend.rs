//! Pictures as files for other programs, which take several of them, or one that is dragged, only
//! like that, and texts that are dragged together with files. The history is encrypted and these are
//! not, so they do not stay for long.

use std::collections::HashSet;
use std::fs::{File, FileTimes, Metadata};
use std::io::{ErrorKind, Read, Write};
use std::os::windows::fs::FileTimesExt;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex, MutexGuard};
use std::time::{Duration, SystemTime};

use crate::win::Result;

/// Programs may read a file only when what was pasted is sent.
const TIME: Duration = Duration::from_secs(60 * 60);
/// While a file is not older than this, it is lent again.
const NEW: Duration = Duration::from_secs(15 * 60);
/// When it is deleted, so that there was enough time after the last time it was lent.
pub const END: Duration = TIME.saturating_add(NEW);

/// New files of which nobody knows yet whether a program gets them.
static PENDING: LazyLock<Mutex<Pending>> = LazyLock::new(Mutex::default);

fn pending() -> MutexGuard<'static, Pending> {
    PENDING.lock().unwrap_or_else(|error| error.into_inner())
}

#[derive(Default)]
struct Pending {
    files: HashSet<PathBuf>,
    has_ended: bool,
}

impl Pending {
    /// Makes a new file, which must not replace another one.
    fn begin(&mut self, file: &Path) -> std::io::Result<File> {
        if self.has_ended {
            return Err(ErrorKind::Interrupted.into());
        }
        if self.files.contains(file) {
            return Err(ErrorKind::AlreadyExists.into());
        }
        let new = File::create_new(file)?;
        self.files.insert(file.to_owned());
        Ok(new)
    }

    fn end(&mut self) {
        self.has_ended = true;
        for file in self.files.drain() {
            let _ = std::fs::remove_file(file);
        }
    }
}

/// Deletes what no program has got, before this process ends. The threads that still write do not
/// get to that.
pub fn end() {
    pending().end();
}

/// A file for another program. If it is new, it is deleted with this, unless a program may have it.
pub struct Lent {
    file: PathBuf,
    is_pending: bool,
}

impl Lent {
    pub fn file(&self) -> &Path {
        &self.file
    }

    /// A program has it now, or could have it, so it stays for a while.
    pub fn keep(mut self) {
        if std::mem::take(&mut self.is_pending) {
            pending().files.remove(&self.file);
        }
    }
}

impl Drop for Lent {
    fn drop(&mut self) {
        if self.is_pending {
            // If that fails, the background process does it later.
            let _ = std::fs::remove_file(&self.file);
            pending().files.remove(&self.file);
        }
    }
}

fn folder() -> PathBuf {
    let folder = std::env::temp_dir();
    if cfg!(test) {
        return folder.join("xuan-test").join("lent");
    }
    folder.join("Xuan")
}

/// Writes a picture into a file with this name, or a similar one if that has another content.
pub fn write_picture(name: &str, picture: &[u8]) -> Result<Lent> {
    write_in(&folder(), name, ending_of(picture), &[picture])
}

/// The same for a text.
pub fn write_text(name: &str, text: &[u8]) -> Result<Lent> {
    write_in(&folder(), name, "txt", &[mark_of(text), text])
}

/// The same for a page.
pub fn write_page(name: &str, page: &[u8]) -> Result<Lent> {
    write_in(&folder(), name, "html", &parts_of(page))
}

/// The page can come from anywhere, so as a file it must not run scripts or show other pages in
/// itself. It can still lead to another page, like a link.
const RULE: &str = "<meta http-equiv=\"Content-Security-Policy\" content=\"script-src 'none'; \
    object-src 'none'; frame-src 'none'; form-action 'none'\">";

fn parts_of(page: &[u8]) -> [&[u8]; 4] {
    // Its own mark has to be at the start of the file as well.
    let page = page.strip_prefix(MARK).unwrap_or(page);
    let end = doctype_end(page).unwrap_or(0);
    [mark_of(page), &page[..end], RULE.as_bytes(), &page[end..]]
}

/// The end of the doctype, for which browsers only look before everything but comments.
fn doctype_end(page: &[u8]) -> Option<usize> {
    let mut rest = page;
    let skip = |rest: &[u8], end: &[u8]| {
        let place = rest.windows(end.len()).position(|part| part == end)?;
        Some(place + end.len())
    };
    loop {
        rest = rest.trim_ascii_start();
        let kind = b"<!doctype";
        let start = rest.get(..kind.len())?;
        if start.eq_ignore_ascii_case(kind) {
            return Some(page.len() - rest.len() + skip(rest, b">")?);
        }
        let end = if let Some(comment) = rest.strip_prefix(b"<!--") {
            // Browsers end a comment in all of these ways, and the rule has to be where they do.
            let short = [&b">"[..], b"->"]
                .into_iter()
                .find(|end| comment.starts_with(end));
            let long = || {
                let ends = comment.windows(4).position(|part| part == b"--!>");
                let ends = ends.map(|place| place + 4);
                ends.into_iter().chain(skip(comment, b"-->")).min()
            };
            4 + short.map(<[u8]>::len).or_else(long)?
        } else if rest.starts_with(b"<?") {
            skip(rest, b">")?
        } else {
            return None;
        };
        rest = &rest[end..];
    }
}

const MARK: &[u8] = "\u{feff}".as_bytes();

/// What has to be before a text in UTF-8. Without that, some programs take Chinese for another
/// encoding.
fn mark_of(text: &[u8]) -> &'static [u8] {
    if text.is_ascii() || text.starts_with(MARK) {
        return b"";
    }
    MARK
}

/// The same for a text as RTF, which tells its encoding itself.
pub fn write_rtf(name: &str, rtf: &[u8]) -> Result<Lent> {
    write_in(&folder(), name, "rtf", &[rtf])
}

/// The content is in several parts, so that a large one does not have to be copied.
fn write_in(folder: &Path, name: &str, ending: &str, content: &[&[u8]]) -> Result<Lent> {
    std::fs::create_dir_all(folder)?;
    for number in 1.. {
        let file = folder.join(match number {
            1 => format!("{name}.{ending}"),
            _ => format!("{name} ({number}).{ending}"),
        });
        let Ok(there) = file.metadata() else {
            let begun = pending().begin(&file);
            let new = match begun {
                Ok(new) => new,
                // Another attempt was faster.
                Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error.into()),
            };
            // From here on, also a part of it is deleted if something fails.
            let is_pending = true;
            let lent = Lent { file, is_pending };
            fill(new, content)?;
            return Ok(lent);
        };
        // It is gone as soon as the other attempt comes to nothing.
        if pending().files.contains(&file) {
            continue;
        }
        // The same content is often used again. A program may still need the file, so it is never
        // changed, but one that is about to be deleted is not lent again.
        let age = there.modified().map(|written| written.elapsed());
        let stays = age.is_ok_and(|age| age.is_ok_and(|age| age < NEW));
        if stays && contains(&file, content).unwrap_or(false) {
            let is_pending = false;
            return Ok(Lent { file, is_pending });
        }
    }
    unreachable!()
}

/// Whether this and nothing else is in a file.
fn contains(file: &Path, content: &[&[u8]]) -> std::io::Result<bool> {
    let mut file = File::open(file)?;
    let length: usize = content.iter().map(|part| part.len()).sum();
    if file.metadata()?.len() != length as u64 {
        return Ok(false);
    }
    let mut there = vec![0; 1 << 16];
    for part in content.iter().flat_map(|part| part.chunks(1 << 16)) {
        let there = &mut there[..part.len()];
        file.read_exact(there)?;
        if there != part {
            return Ok(false);
        }
    }
    Ok(true)
}

fn fill(mut file: File, content: &[&[u8]]) -> Result<()> {
    for part in content {
        file.write_all(part)?;
    }
    // Both are the same as long as nobody changes it.
    let now = SystemTime::now();
    file.set_times(FileTimes::new().set_created(now).set_modified(now))?;
    Ok(())
}

/// Whether somebody has saved something in it, for example because an editor opened the file that
/// was dropped on it. Then it is not ours any more.
fn is_changed(file: &Metadata) -> bool {
    // Some file systems count in steps of two seconds.
    let least = Duration::from_secs(2);
    let (Ok(created), Ok(modified)) = (file.created(), file.modified()) else {
        return false;
    };
    modified
        .duration_since(created)
        .is_ok_and(|time| time > least)
}

fn ending_of(picture: &[u8]) -> &'static str {
    match picture {
        [0xff, 0xd8, ..] => "jpg",
        [b'G', b'I', b'F', ..] => "gif",
        [b'B', b'M', ..] => "bmp",
        [
            b'R',
            b'I',
            b'F',
            b'F',
            _,
            _,
            _,
            _,
            b'W',
            b'E',
            b'B',
            b'P',
            ..,
        ] => "webp",
        [
            _,
            _,
            _,
            _,
            b'f',
            b't',
            b'y',
            b'p',
            b'a',
            b'v',
            b'i',
            b'f' | b's',
            ..,
        ] => "avif",
        [_, _, _, _, b'f', b't', b'y', b'p', ..] => "heic",
        [0, 0, 1, 0, ..] => "ico",
        [b'I', b'I', b'*', 0, ..] | [b'M', b'M', 0, b'*', ..] => "tif",
        _ => "png",
    }
}

/// Deletes files that were lent for long enough. Returns whether there are others.
pub fn clean() -> bool {
    clean_in(&folder(), END)
}

/// Deletes all of them but those that somebody has changed, because nobody will do that later.
pub fn delete_all() {
    clean_in(&folder(), Duration::ZERO);
}

fn clean_in(folder: &Path, time: Duration) -> bool {
    let files = std::fs::read_dir(folder).into_iter().flatten().flatten();
    let mut are_left = false;
    for file in files {
        let metadata = file.metadata();
        if metadata.as_ref().is_ok_and(is_changed) {
            continue;
        }
        let written = metadata.and_then(|metadata| metadata.modified());
        // A clock that was set back must not keep them forever.
        let is_new = written.is_ok_and(|written| written.elapsed().is_ok_and(|age| age < time));
        are_left |= is_new || std::fs::remove_file(file.path()).is_err();
    }
    if !are_left {
        let _ = std::fs::remove_dir(folder);
    }
    are_left
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::win::test_dir;
    use std::os::windows::fs::OpenOptionsExt;

    #[test]
    fn pictures_get_their_own_files_which_do_not_stay() {
        let folder = test_dir("lend").join("files");
        let lend =
            |picture: &[u8]| write_in(&folder, "图片", ending_of(picture), &[picture]).unwrap();
        let write = |picture: &[u8]| {
            let lent = lend(picture);
            let file = lent.file().to_owned();
            lent.keep();
            file
        };
        let (one, other) = (write(b"\x89PNG one"), write(b"\x89PNG other"));
        assert_eq!(one, folder.join("图片.png"));
        assert_eq!(other, folder.join("图片 (2).png"));
        assert_eq!(write(b"\x89PNG other"), other);
        assert_eq!(write(b"GIF89a"), folder.join("图片.gif"));
        assert_eq!(write(b"\0\0\0\x18ftypheic"), folder.join("图片.heic"));
        assert_eq!(write(b"\0\0\0\x18ftypavif"), folder.join("图片.avif"));
        assert_eq!(write(b"\0\0\x01\0\x01"), folder.join("图片.ico"));
        // A program that still reads one is not disturbed when it is lent again.
        let time = |file: &Path| file.metadata().unwrap().modified().unwrap();
        let written = time(&one);
        {
            const READ: u32 = 1;
            let mut options = std::fs::OpenOptions::new();
            let _reader = options.read(true).share_mode(READ).open(&one).unwrap();
            assert_eq!(write(b"\x89PNG one"), one);
        }
        assert_eq!(time(&one), written);
        // The next one should not lose its file soon.
        let old = std::fs::OpenOptions::new().write(true).open(&one).unwrap();
        old.set_modified(written - NEW * 2).unwrap();
        drop(old);
        assert_eq!(write(b"\x89PNG one"), folder.join("图片 (3).png"));
        assert!(clean_in(&folder, END));
        assert_eq!(std::fs::read(&one).unwrap(), b"\x89PNG one");
        assert!(!clean_in(&folder, Duration::ZERO));
        assert!(!folder.exists());
        // There is nothing to do most of the time.
        assert!(!clean_in(&folder, END));
    }

    #[test]
    fn a_file_that_no_program_gets_is_deleted_at_once() {
        let folder = test_dir("lend-pending").join("files");
        let lend = |text: &str| write_in(&folder, "文本", "txt", &[text.as_bytes()]).unwrap();
        let first = lend("one");
        // The first one can be gone before the second one is needed.
        let second = lend("one");
        assert_ne!(first.file(), second.file());
        let (first_file, file) = (first.file().to_owned(), second.file().to_owned());
        drop(first);
        assert!(!first_file.exists() && file.exists());
        second.keep();
        // This one was there before, and a program has it.
        std::fs::rename(&file, &first_file).unwrap();
        let again = lend("one");
        assert_eq!(again.file(), first_file);
        drop(again);
        assert!(first_file.exists());
    }

    #[test]
    fn a_page_keeps_its_encoding_and_kind_before_the_rule() {
        let write = |page: &str| String::from_utf8(parts_of(page.as_bytes()).concat()).unwrap();
        let mark = "\u{feff}";
        assert_eq!(write("<b>a</b>"), format!("{RULE}<b>a</b>"));
        let page = "<!-- a --!><script>1</script><!-- --><!doctype html>";
        assert_eq!(write(page), format!("{RULE}{page}"));
        for page in ["<b>粗</b>", "\u{feff}<b>粗</b>"] {
            assert_eq!(write(page), format!("{mark}{RULE}<b>粗</b>"));
        }
        for kind in [
            "<!DOCTYPE html>",
            "<?xml version='1.0'?>\n<!-- > -->\n<!doctype html>",
            "<!-- a --!><!--><!---><!----><!--!> --><!doctype html>",
        ] {
            let page = write(&format!("{kind}\n<b>粗</b>"));
            assert_eq!(page, format!("{mark}{kind}{RULE}\n<b>粗</b>"));
        }
        assert_eq!(
            write("<!-- a --><b>a</b>"),
            format!("{RULE}<!-- a --><b>a</b>")
        );
    }

    #[test]
    fn nothing_is_left_behind_when_the_process_ends() {
        let folder = test_dir("lend-end");
        let [one, other, late] = ["one", "other", "late"].map(|name| folder.join(name));
        let mut pending = Pending::default();
        // The first one is still being written.
        let _writer = pending.begin(&one).unwrap();
        drop(pending.begin(&other).unwrap());
        let again = pending.begin(&one).unwrap_err();
        assert_eq!(again.kind(), ErrorKind::AlreadyExists);
        pending.end();
        assert!(pending.begin(&late).is_err());
        assert!(!one.exists() && !other.exists() && !late.exists());
    }

    #[test]
    fn a_file_is_compared_without_reading_all_of_it() {
        let file = test_dir("lend-compare").join("a");
        let content = vec![7; (1 << 16) + 9];
        std::fs::write(&file, &content).unwrap();
        let has = |parts: &[&[u8]]| contains(&file, parts).unwrap();
        assert!(has(&[&content]) && has(&[b"", &content[..5], &content[5..]]));
        assert!(!has(&[&content[1..]]) && !has(&[&content[1..], b"x"]));
        assert!(!has(&[&content, b"x"]));
    }

    #[test]
    fn a_file_that_somebody_has_changed_stays() {
        let folder = test_dir("lend-changed").join("files");
        let lend = |name: &str| {
            let lent = write_in(&folder, name, "txt", &[b"te", b"xt"]).unwrap();
            let file = lent.file().to_owned();
            lent.keep();
            file
        };
        let (changed, other) = (lend("a"), lend("b"));
        let file = File::options().append(true).open(&changed).unwrap();
        (&file).write_all(b" and more").unwrap();
        let later = SystemTime::now() + Duration::from_secs(10);
        file.set_modified(later).unwrap();
        drop(file);
        // There is nothing left to wait for.
        assert!(!clean_in(&folder, Duration::ZERO));
        assert_eq!(std::fs::read(&changed).unwrap(), b"text and more");
        assert!(!other.exists());
    }
}
