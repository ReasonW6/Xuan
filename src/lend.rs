//! Pictures as files for other programs, which take several of them, or one that is dragged, only
//! like that. The history is encrypted and these are not, so they do not stay for long.

use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::win::Result;

/// Programs may read a file only when what was pasted is sent.
pub const TIME: Duration = Duration::from_secs(60 * 60);

fn folder() -> PathBuf {
    let folder = std::env::temp_dir();
    if cfg!(test) {
        return folder.join("xuan-test").join("lent");
    }
    folder.join("Xuan")
}

/// Writes a picture into a file with this name, or a similar one if there is another picture.
pub fn write(name: &str, picture: &[u8]) -> Result<PathBuf> {
    write_in(&folder(), name, picture)
}

fn write_in(folder: &Path, name: &str, picture: &[u8]) -> Result<PathBuf> {
    std::fs::create_dir_all(folder)?;
    let ending = ending_of(picture);
    for number in 1.. {
        let file = folder.join(match number {
            1 => format!("{name}.{ending}"),
            _ => format!("{name} ({number}).{ending}"),
        });
        let is_there = file.exists();
        if is_there && std::fs::read(&file).is_ok_and(|there| there != picture) {
            continue;
        }
        // The same picture is often used again. It is written once more, so that it stays as long as
        // a new one. That is not possible while a program reads it.
        match std::fs::write(&file, picture) {
            Ok(()) => return Ok(file),
            Err(_) if is_there => {}
            Err(error) => return Err(error.into()),
        }
    }
    unreachable!()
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
    clean_in(&folder(), TIME)
}

fn clean_in(folder: &Path, time: Duration) -> bool {
    let files = std::fs::read_dir(folder).into_iter().flatten().flatten();
    let mut are_left = false;
    for file in files {
        let written = file.metadata().and_then(|metadata| metadata.modified());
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
        let write = |picture: &[u8]| write_in(&folder, "图片", picture).unwrap();
        let (one, other) = (write(b"\x89PNG one"), write(b"\x89PNG other"));
        assert_eq!(one, folder.join("图片.png"));
        assert_eq!(other, folder.join("图片 (2).png"));
        assert_eq!(write(b"\x89PNG other"), other);
        assert_eq!(write(b"GIF89a"), folder.join("图片.gif"));
        assert_eq!(write(b"\0\0\0\x18ftypheic"), folder.join("图片.heic"));
        assert_eq!(write(b"\0\0\0\x18ftypavif"), folder.join("图片.avif"));
        assert_eq!(write(b"\0\0\x01\0\x01"), folder.join("图片.ico"));
        // A program that still reads one keeps it from being written.
        {
            const READ: u32 = 1;
            let mut options = std::fs::OpenOptions::new();
            let _reader = options.read(true).share_mode(READ).open(&one).unwrap();
            assert_eq!(write(b"\x89PNG one"), folder.join("图片 (3).png"));
        }
        assert!(clean_in(&folder, TIME));
        assert_eq!(std::fs::read(&one).unwrap(), b"\x89PNG one");
        assert!(!clean_in(&folder, Duration::ZERO));
        assert!(!folder.exists());
        // There is nothing to do most of the time.
        assert!(!clean_in(&folder, TIME));
    }
}
