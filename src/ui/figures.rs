//! Pictures within a text: where a page or a document says that they are, and how to get them.
//!
//! A copied text rarely contains its pictures. Browsers only write where they are on the web, and
//! programs for documents where they are on this computer. Word writes them into temporary files
//! whose names it uses again for the next copy, but they are in the RTF that it copies as well.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::UNIX_EPOCH;

use super::html::{attributes, declaration, tag_end, unescape};
use super::loader::{Archive, Original};
use super::sites::{self, Order};
use crate::clipboard::{is_in_cloud, is_too_large};
use crate::image;
use crate::store::Format;

/// Pictures of one text that are shown at most.
pub const MOST: usize = 100;
/// What is not larger than this stands within a line: smileys, formulas and icons.
const SMALL: f32 = 32.0;
/// Lines and dots of this size only make space, or tell someone that a page was opened.
const NOTHING: f32 = 2.0;
/// Pages have an empty picture where one is to come that is not visible yet. It is shorter.
const LONGEST_EMPTY: usize = 300;
/// Programs may need so long to write a temporary file after the copy, in milliseconds.
const WRITING: i64 = 5000;
/// Longer temporary files are not read.
const LONGEST_FILE: u64 = 64 << 20;
/// Pixels of a page are that many of the units in RTF.
const UNITS: f32 = 15.0;
/// So many signs that begin a picture in Markdown may be something else. Each of them is looked at to
/// the end of its line, which would take long for thousands.
const MOST_OTHERS: usize = 100;
/// The same for what may be the title of a picture: so many are looked at, to so many bytes.
const MOST_TITLES: usize = 3;
const LONGEST_TITLE: usize = 1000;

/// A picture in a text.
#[derive(Clone, Debug, PartialEq)]
pub struct Figure {
    /// It stands in front of this byte of the text.
    pub place: usize,
    pub source: Source,
    /// What it shows, for those who cannot see it.
    pub name: String,
    /// Width and height on the page, as far as it says so.
    pub size: [Option<f32>; 2],
    /// Which one of how many pictures of the page it is. There are none if it was not on a page.
    pub number: (usize, usize),
    /// The text names it, so that nothing is missing without it.
    pub is_extra: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Source {
    /// The page has the file in it.
    Data(Arc<Vec<u8>>),
    File(PathBuf),
    Web {
        address: String,
        /// The page that shows it, or nothing if that is unknown.
        page: String,
    },
    /// Only the program that it was copied from can find it.
    Unknown,
}

/// What a page has where it names a picture.
#[derive(Debug, PartialEq)]
pub enum Named {
    Figure(Figure),
    /// Something small within a line, which these words stand for.
    Words(String),
    Nothing,
}

impl Named {
    /// Reads the tag of a picture on this `page`.
    pub fn read(tag: &str, page: &str) -> Self {
        let attributes = attributes(tag);
        let get = |name: &str| {
            let mut attributes = attributes.iter();
            let found = attributes.find(|(other, _)| other.eq_ignore_ascii_case(name));
            found.map_or("", |(_, value)| value.trim())
        };
        let style = get("style").to_ascii_lowercase();
        let size = ["width", "height"].map(|side| {
            let written = declaration(&style, side).and_then(length);
            written.or_else(|| length(get(side)))
        });
        if size.iter().flatten().any(|length| *length <= NOTHING) {
            return Self::Nothing;
        }
        let addresses = [
            "src",
            "data-src",
            "data-original",
            "data-actualsrc",
            "data-lazy-src",
        ];
        let mut addresses = addresses.map(get).into_iter();
        let address = addresses.find(|address| !address.is_empty() && !is_empty_picture(address));
        let name = unescape(get("alt")).trim().to_owned();
        let is_small = match size {
            [_, Some(height)] => height <= SMALL,
            [Some(width), None] => width <= SMALL,
            // Nobody knows before it is loaded.
            [None, None] => is_smiley(&name) || !name.is_empty() && address.is_some_and(is_formula),
        };
        if is_small && !name.is_empty() {
            return Self::Words(name);
        }
        if is_small && size[0].is_none_or(|width| width <= 2.0 * SMALL) {
            return Self::Nothing;
        }
        let source = address.map_or(Source::Unknown, |address| Source::read(address, page));
        Self::Figure(Figure {
            size,
            ..Figure::new(source, name)
        })
    }
}

impl Figure {
    pub fn new(source: Source, name: String) -> Self {
        Self {
            place: 0,
            source,
            name,
            size: [None; 2],
            number: (0, 0),
            is_extra: false,
        }
    }
}

/// A length in pixels, unless it depends on something else.
fn length(text: &str) -> Option<f32> {
    let end = text.find(|sign: char| !sign.is_ascii_digit() && sign != '.');
    let (number, unit) = text.split_at(end.unwrap_or(text.len()));
    let factor = match unit.trim_start().split([' ', '!']).next()? {
        "" | "px" => 1.0,
        "pt" => 4.0 / 3.0,
        "em" | "rem" => 16.0,
        "ex" => 8.0,
        _ => return None,
    };
    Some(number.parse::<f32>().ok()? * factor)
}

/// Whether the words for a picture are those of a smiley, as in 🎉 or [doge].
fn is_smiley(name: &str) -> bool {
    // Some programs write that for any picture.
    if ["[图片]", "[照片]", "[image]", "[img]"].contains(&name) {
        return false;
    }
    let count = name.chars().count();
    let is_sign = count <= 10 && !name.chars().any(char::is_alphanumeric);
    let is_named = count <= 8 && name.starts_with('[') && name.ends_with(']');
    count > 0 && (is_sign || is_named)
}

/// Whether a site draws formulas at this address. They stand within a sentence.
fn is_formula(address: &str) -> bool {
    if !has_scheme(address, "https") && !has_scheme(address, "http") && !address.starts_with("//") {
        return false;
    }
    let address = address.to_ascii_lowercase();
    let (place, query) = address.split_once('?').unwrap_or((&address, ""));
    if image::is_picture(Path::new(place)) {
        return false;
    }
    let mut parts = place.split("//").nth(1).unwrap_or("").split('/');
    let mut site = parts.next().unwrap_or("").split('.');
    // Programs that draw what the address says.
    let names = [
        "latex",
        "latex.php",
        "gif.latex",
        "png.latex",
        "svg.latex",
        "tex",
        "mathtex.cgi",
        "mimetex.cgi",
        "equation",
    ];
    let is_told = |name: &&str| query.starts_with(*name);
    site.any(|name| ["latex", "upmath"].contains(&name))
        || ["tex=", "latex=", "formula="].iter().any(is_told)
        || place.contains("/media/math/render/")
        || !query.is_empty() && parts.next_back().is_some_and(|name| names.contains(&name))
}

fn is_empty_picture(address: &str) -> bool {
    let is_data = has_scheme(address, "data");
    let kind = address.split([',', ';']).next().unwrap_or("");
    is_data && (address.len() <= LONGEST_EMPTY || kind.contains("svg"))
}

fn has_scheme(address: &str, scheme: &str) -> bool {
    let start = address.as_bytes().get(..scheme.len());
    start.is_some_and(|start| start.eq_ignore_ascii_case(scheme.as_bytes()))
        && address.as_bytes().get(scheme.len()) == Some(&b':')
}

impl Source {
    fn read(address: &str, page: &str) -> Self {
        if has_scheme(address, "data") {
            return data(address).map_or(Self::Unknown, |data| Self::Data(Arc::new(data)));
        }
        let address = unescape(address);
        if let Some(file) = local_file(&address) {
            return Self::File(file);
        }
        let address = match address.strip_prefix("//") {
            Some(rest) => format!("https://{rest}"),
            None => address,
        };
        if has_scheme(&address, "https") || has_scheme(&address, "http") {
            let page = page.to_owned();
            return Self::Web { address, page };
        }
        Self::Unknown
    }
}

/// The file in an address that contains it.
fn data(address: &str) -> Option<Vec<u8>> {
    let (kind, data) = address.split_once(',')?;
    if !kind.trim_end().ends_with("base64") {
        return None;
    }
    if data.contains('%') {
        return from_base64(&without_percents(data));
    }
    from_base64(data)
}

fn from_base64(text: &str) -> Option<Vec<u8>> {
    let mut data = Vec::with_capacity(text.len() / 4 * 3);
    let (mut bits, mut count) = (0u32, 0);
    for byte in text.bytes() {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' => break,
            _ if byte.is_ascii_whitespace() => continue,
            _ => return None,
        };
        bits = (bits << 6) | u32::from(value);
        count += 6;
        if count >= 8 {
            count -= 8;
            data.push((bits >> count) as u8);
        }
    }
    Some(data)
}

/// An address as it was before some of its characters were written as numbers.
fn without_percents(address: &str) -> String {
    let bytes = address.as_bytes();
    let mut result = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        let number = bytes.get(at + 1..at + 3).filter(|_| bytes[at] == b'%');
        let number = number.and_then(|number| std::str::from_utf8(number).ok());
        match number.and_then(|number| u8::from_str_radix(number, 16).ok()) {
            Some(byte) => {
                result.push(byte);
                at += 3;
            }
            None => {
                result.push(bytes[at]);
                at += 1;
            }
        }
    }
    String::from_utf8(result).unwrap_or_else(|_| address.to_owned())
}

/// The picture file on a drive of this computer that an address leads to, in all the ways that
/// programs write it. Never one on another computer, because Windows would log on there.
fn local_file(address: &str) -> Option<PathBuf> {
    let is_path = |text: &str| {
        let mut signs = text.bytes();
        signs.next().is_some_and(|sign| sign.is_ascii_alphabetic())
            && signs.next() == Some(b':')
            && matches!(signs.next(), Some(b'/' | b'\\'))
    };
    let path = if is_path(address) {
        address.to_owned()
    } else {
        // Editors show their files under addresses of their own, such as app://obsidian.md/C:/a.png
        // and https://file+.vscode-resource.vscode-cdn.net/c%3A/a.png.
        let (scheme, rest) = address.split_once(':')?;
        let has_host = match scheme.to_ascii_lowercase().as_str() {
            "file" => rest.starts_with("//localhost/"),
            "app" => true,
            "https" => rest.starts_with("//file+.vscode-resource."),
            _ => return None,
        };
        let mut path = rest.trim_start_matches(['/', '\\']);
        if has_host {
            path = path.split_once('/')?.1;
        }
        without_percents(path.split('?').next()?)
    };
    let path = PathBuf::from(path.replace('/', "\\"));
    (path.to_str().is_some_and(is_path) && image::is_picture(&path)).then_some(path)
}

/// The pictures that a text in Markdown names, each below the line that does so. Those that are
/// beside the document cannot be found, because a copy does not tell where that is.
pub fn in_markdown(text: &str) -> Vec<Figure> {
    let mut figures = Vec::new();
    let mut place = 0;
    let mut others = 0;
    for line in text.split_inclusive('\n') {
        place += line.len();
        let mut rest = line;
        while let Some(start) = rest.find(['!', '<'])
            && figures.len() < MOST
            && others < MOST_OTHERS
        {
            rest = &rest[start..];
            let (named, length) = if let Some((name, address, length)) = markdown_picture(rest) {
                let figure = Figure::new(Source::read(address, ""), name.to_owned());
                (Named::Figure(figure), length)
            } else if rest.starts_with("<img ") {
                let end = tag_end(rest);
                let tag = rest[1..end].trim_end_matches('/');
                (Named::read(tag, ""), end)
            } else {
                others += usize::from(rest.starts_with("!["));
                (Named::Nothing, 1)
            };
            rest = &rest[length..];
            if let Named::Figure(figure) = named
                && figure.source != Source::Unknown
            {
                figures.push(Figure {
                    place,
                    is_extra: true,
                    ..figure
                });
            }
        }
    }
    figures
}

/// Name and address of the picture that a text in Markdown begins with, and the length of that.
fn markdown_picture(text: &str) -> Option<(&str, &str, usize)> {
    let inner = text.strip_prefix("![")?;
    let mut depth = 1;
    let mut is_escaped = false;
    let end = inner.bytes().position(|byte| {
        if std::mem::take(&mut is_escaped) {
            return false;
        }
        is_escaped = byte == b'\\';
        depth += i32::from(byte == b'[') - i32::from(byte == b']');
        depth == 0
    });
    let (name, rest) = inner.split_at(end?);
    // Anything else is not the address of this picture.
    let rest = rest.strip_prefix("](")?;
    let (address, end) = markdown_address(rest)?;
    Some((name, address, text.len() - rest.len() + end))
}

/// The address that this text begins with, and where the bracket around it and its title ends.
fn markdown_address(text: &str) -> Option<(&str, usize)> {
    let inner = text.trim_start();
    if let Some(inner) = inner.strip_prefix('<') {
        let (address, rest) = inner.split_once('>')?;
        return Some((address, text.len() - rest.len() + end_of_title(rest)?));
    }
    let (mut depth, mut titles) = (0, 0);
    let mut is_behind_space = false;
    for (index, byte) in text.bytes().enumerate() {
        let is_space = matches!(byte, b' ' | b'\t');
        match byte {
            b'(' => depth += 1,
            b')' if depth == 0 => return Some((text[..index].trim(), index + 1)),
            b')' => depth -= 1,
            // Spaces can also be in the path of a file.
            _ if is_space && !is_behind_space && titles < MOST_TITLES => {
                let rest = &text[index..];
                if let Some(end) = end_of_title(rest) {
                    return Some((text[..index].trim(), index + end));
                }
                titles += usize::from(rest.trim_start().starts_with(['"', '\'', '(']));
            }
            _ => {}
        }
        is_behind_space = is_space;
    }
    None
}

/// Where the bracket around an address ends if only a title and a size such as `=300x200` are left in
/// it, in any order.
fn end_of_title(text: &str) -> Option<usize> {
    let behind_size = |rest: &str| {
        let rest = rest.trim_start();
        let is_size = |c: char| c.is_ascii_digit() || matches!(c, 'x' | 'X' | '*' | '%' | '.');
        let size = rest.strip_prefix('=');
        rest.len()
            - size
                .map_or(rest, |size| size.trim_start_matches(is_size).trim_start())
                .len()
    };
    let behind = |rest: &str| {
        let rest = rest.trim_start();
        let rest = rest[behind_size(rest)..].strip_prefix(')')?;
        Some(text.len() - rest.len())
    };
    let rest = text.trim_start();
    let rest = &rest[behind_size(rest)..];
    let quote = match rest.chars().next()? {
        '(' => ')',
        quote @ ('"' | '\'') => quote,
        _ => return behind(rest),
    };
    let title = &rest[1..];
    let beginning = &title[..title.floor_char_boundary(LONGEST_TITLE)];
    // Brackets are also in the names of files.
    let most = if quote == ')' { 1 } else { usize::MAX };
    let mut ends = beginning.match_indices(quote).take(most);
    ends.find_map(|(end, _)| behind(&title[end + 1..]))
}

/// A picture in RTF.
#[derive(Debug, Default, PartialEq)]
struct Embedded<'a> {
    /// Its file, if it is one that Windows can read: as it is, or as hexadecimal numbers.
    is_file: bool,
    is_hex: bool,
    data: &'a [u8],
    /// Width and height on a page, in pixels, and how far that may be from what the page says.
    size: [Option<(f32, f32)>; 2],
}

impl Embedded<'_> {
    fn file(&self) -> Option<Vec<u8>> {
        if !self.is_file || self.data.is_empty() {
            return None;
        }
        if !self.is_hex {
            return Some(self.data.to_vec());
        }
        let digits = self.data.iter();
        let mut digits = digits.filter_map(|digit| (*digit as char).to_digit(16));
        let mut file = Vec::with_capacity(self.data.len() / 2);
        while let (Some(high), Some(low)) = (digits.next(), digits.next()) {
            file.push((high << 4 | low) as u8);
        }
        Some(file)
    }
}

/// The pictures of a text in RTF, in their order.
fn in_rtf(rtf: &[u8]) -> Vec<Embedded<'_>> {
    #[derive(Clone, Copy, Default)]
    struct Group {
        is_skipped: bool,
        /// The data of this picture is in it.
        picture: Option<usize>,
    }
    /// Width and height without what is cut off, and how much of that is shown in percent.
    #[derive(Clone, Copy)]
    struct Extent {
        goal: [f32; 2],
        scale: [f32; 2],
    }
    let mut pictures: Vec<Embedded> = Vec::new();
    let mut extents: Vec<Extent> = Vec::new();
    let mut around = Vec::new();
    let mut group = Group::default();
    let mut at = 0;
    while let Some(sign) = rtf.get(at) {
        match sign {
            b'{' => {
                around.push(group);
                group = Group {
                    // Groups within a picture describe it.
                    is_skipped: group.is_skipped || group.picture.is_some(),
                    picture: None,
                };
                at += 1;
            }
            b'}' => {
                group = around.pop().unwrap_or_default();
                at += 1;
            }
            b'\\' => {
                let rest = &rtf[at + 1..];
                let length = |rest: &[u8], is_part: fn(&u8) -> bool| {
                    rest.iter().position(|sign| !is_part(sign))
                };
                let word = length(rest, u8::is_ascii_alphabetic).unwrap_or(rest.len());
                if word == 0 {
                    // A sign, or a letter as two digits.
                    at += if rest.first() == Some(&b'\'') { 4 } else { 2 };
                    continue;
                }
                let (word, rest) = rest.split_at(word);
                let minus = usize::from(rest.first() == Some(&b'-'));
                let digits = length(&rest[minus..], u8::is_ascii_digit);
                let end = digits.map_or(rest.len(), |digits| minus + digits);
                let number = std::str::from_utf8(&rest[..end]).unwrap_or("");
                let number = number.parse::<i32>().ok();
                at = rtf.len() - rest.len() + end;
                at += usize::from(rtf.get(at) == Some(&b' '));
                match word {
                    // Copies in an old format, bullets, and what is not part of the text.
                    b"nonshppict" | b"shprslt" | b"listpicture" | b"header" | b"headerl"
                    | b"headerr" | b"headerf" | b"footer" | b"footerl" | b"footerr"
                    | b"footerf" => {
                        group.is_skipped = true;
                    }
                    b"pict" if !group.is_skipped => {
                        group.picture = Some(pictures.len());
                        pictures.push(Embedded::default());
                        extents.push(Extent {
                            goal: [0.0; 2],
                            scale: [100.0; 2],
                        });
                    }
                    b"bin" => {
                        let start = at.min(rtf.len());
                        let length = number.unwrap_or(0).max(0) as usize;
                        at = start.saturating_add(length).min(rtf.len());
                        if let Some(picture) = group.picture {
                            pictures[picture].data = &rtf[start..at];
                            pictures[picture].is_hex = false;
                        }
                    }
                    _ => {
                        let (Some(index), number) = (group.picture, number.unwrap_or(0) as f32)
                        else {
                            continue;
                        };
                        let (picture, extent) = (&mut pictures[index], &mut extents[index]);
                        match word {
                            b"pngblip" | b"jpegblip" => picture.is_file = true,
                            b"picwgoal" => extent.goal[0] += number,
                            b"pichgoal" => extent.goal[1] += number,
                            b"piccropl" | b"piccropr" => extent.goal[0] -= number,
                            b"piccropt" | b"piccropb" => extent.goal[1] -= number,
                            b"picscalex" => extent.scale[0] = number,
                            b"picscaley" => extent.scale[1] = number,
                            _ => {}
                        }
                    }
                }
            }
            _ => {
                let is_special = |sign: &u8| matches!(sign, b'{' | b'}' | b'\\');
                let length = rtf[at..].iter().position(is_special);
                let end = length.map_or(rtf.len(), |length| at + length);
                if let Some(picture) = group.picture.map(|picture| &mut pictures[picture])
                    && end - at > picture.data.len()
                {
                    (picture.data, picture.is_hex) = (&rtf[at..end], true);
                }
                at = end;
            }
        }
    }
    for (picture, extent) in pictures.iter_mut().zip(extents) {
        picture.size = [0, 1].map(|side| {
            let whole = extent.goal[side] / UNITS;
            // Only whole percents are written.
            (whole > 0.0).then_some((whole * extent.scale[side] / 100.0, 2.0 + whole / 100.0))
        });
    }
    pictures
}

/// The pictures in the RTF that was copied together with a page. It can be long, so it is only read
/// once for all of them.
#[derive(Clone, Default)]
pub struct Album(Arc<Mutex<Option<Arc<[Kept]>>>>);

struct Kept {
    /// `None` if Windows cannot read it.
    file: Option<Arc<Vec<u8>>>,
    size: [Option<(f32, f32)>; 2],
}

impl Album {
    fn pictures(&self, archive: &Archive, entry: i64) -> Option<Arc<[Kept]>> {
        let mut pictures = self.0.lock().unwrap_or_else(|error| error.into_inner());
        if pictures.is_none() {
            let rtf = archive.read(|store| store.payload(entry, Format::Rtf));
            *pictures = Some(keep(&rtf.ok()?.unwrap_or_default()).into());
        }
        pictures.clone()
    }
}

fn keep(rtf: &[u8]) -> Vec<Kept> {
    let pictures = in_rtf(rtf).into_iter().map(|picture| Kept {
        file: picture.file().map(Arc::new),
        size: picture.size,
    });
    pictures.collect()
}

impl Figure {
    /// The file of this picture among those that are in the RTF.
    fn embedded(&self, pictures: &[Kept]) -> Option<Arc<Vec<u8>>> {
        let (index, count) = self.number;
        let fits = |picture: &&Kept| {
            let sides = self.size.iter().zip(&picture.size);
            let mut both = sides.filter_map(|(written, size)| written.zip(*size));
            both.all(|(written, (length, most))| (written - length).abs() <= most)
        };
        let same_count = pictures.len() == count;
        let mut found = pictures.get(index).filter(|_| same_count).filter(fits);
        if found.is_none() {
            // Drawings and formulas may only be pictures in one of them, and move the others.
            let is_known = |size: &[Option<_>; 2]| size[0].is_some() && size[1].is_some();
            let mut fitting = pictures.iter().filter(fits);
            found = fitting.next().filter(|_| fitting.next().is_none());
            let has_size = self.size.iter().all(Option::is_some);
            found = found.filter(|picture| has_size && is_known(&picture.size));
        }
        found?.file.clone()
    }
}

/// A picture that is wanted for the preview of an entry.
pub struct Search {
    pub figure: Figure,
    pub entry: i64,
    /// When that was copied.
    pub time: i64,
    /// Without it, nothing is asked for on the web.
    pub order: Option<Order>,
    pub album: Album,
}

/// Where a picture is, and how large it is.
pub type Found = (Original, (u32, u32));

impl Search {
    pub fn perform(self, archive: &Archive) -> Option<Found> {
        let in_rtf = || {
            if self.figure.number.1 == 0 {
                return None;
            }
            let pictures = self.album.pictures(archive, self.entry)?;
            measured(Original::Data(self.figure.embedded(&pictures)?))
        };
        match &self.figure.source {
            Source::Data(file) => measured(Original::Data(file.clone())),
            Source::File(path) if is_temporary(path) => {
                in_rtf().or_else(|| read_temporary(path, self.time))
            }
            Source::File(path) => read_file(path).or_else(in_rtf),
            Source::Web { address, page } => in_rtf().or_else(|| {
                let file = sites::picture(address, page, self.order.as_ref()?).ok()?;
                measured(Original::Data(Arc::new(file)))
            }),
            Source::Unknown => in_rtf(),
        }
    }
}

fn read_file(path: &Path) -> Option<Found> {
    if is_in_cloud(path) {
        return None;
    }
    measured(Original::File(path.to_owned())).or_else(|| {
        // Some editors write the path like an address. A name can also have such signs of its own.
        let name = path.to_str()?;
        let plain = without_percents(name);
        (plain != name).then(|| measured(Original::File(plain.into())))?
    })
}

/// All of a temporary file, because it can be another picture any moment: the next copy may take the
/// same name. It already is one if it was written after this `time`.
fn read_temporary(path: &Path, time: i64) -> Option<Found> {
    if std::fs::metadata(path).ok()?.len() > LONGEST_FILE {
        return None;
    }
    let file = std::fs::read(path).ok()?;
    let written = std::fs::metadata(path).ok()?.modified().ok()?;
    let written = written.duration_since(UNIX_EPOCH).ok()?.as_millis() as i64;
    (written <= time + WRITING).then(|| measured(Original::Data(Arc::new(file))))?
}

fn measured(original: Original) -> Option<Found> {
    let size = image::size_of(&original).ok()?;
    (!is_too_large(size)).then_some((original, size))
}

/// Whether a file is in a folder for temporary ones. Such a path can be written in several ways, and
/// the user can have chosen another folder for them.
fn is_temporary(path: &Path) -> bool {
    let mut folders = path.components();
    let is_known = folders.any(|folder| {
        let name = folder.as_os_str().to_string_lossy().to_ascii_lowercase();
        // The second one is that of Word.
        ["temp", "tmp"].contains(&name.as_str()) || name.starts_with("msohtmlclip")
    });
    is_known || path.starts_with(std::env::temp_dir())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image::{Pixels, encode_png};
    use crate::win::{initialize_com, test_dir};

    fn png(width: u32, height: u32) -> Vec<u8> {
        initialize_com();
        let data = vec![200; (width * height * 4) as usize];
        encode_png(&Pixels {
            width,
            height,
            data,
        })
        .unwrap()
    }

    fn hex(data: &[u8]) -> String {
        data.iter().map(|byte| format!("{byte:02x}")).collect()
    }

    fn figure(tag: &str) -> Figure {
        match Named::read(tag, "https://a.example/page") {
            Named::Figure(figure) => figure,
            other => panic!("{tag}: {other:?}"),
        }
    }

    #[test]
    fn files_are_found_however_a_program_writes_their_address() {
        for (address, expected) in [
            (
                "file:///C:/Users/a/Temp/clip_image002.png",
                r"C:\Users\a\Temp\clip_image002.png",
            ),
            (
                "file:///C:/%E5%9B%BE%20%E7%89%87/a%20b.PNG",
                r"C:\图 片\a b.PNG",
            ),
            ("file:///C:/图片/100%.png", r"C:\图片\100%.png"),
            (r"file:///C:\a\b.jpg", r"C:\a\b.jpg"),
            ("file://C:/a.jpg", r"C:\a.jpg"),
            ("file://localhost/C:/a.jpg", r"C:\a.jpg"),
            (r"D:\notes\a b.png", r"D:\notes\a b.png"),
            ("D:/notes/a.png", r"D:\notes\a.png"),
            ("app://3f2a/D:/notes/a.png?1735600000000", r"D:\notes\a.png"),
            (
                "https://file+.vscode-resource.vscode-cdn.net/d%3A/notes/a.png?version%3D1",
                r"D:\notes\a.png",
            ),
        ] {
            assert_eq!(local_file(address), Some(expected.into()), "{address}");
        }
        // Nothing on another computer, and nothing but pictures.
        for address in [
            "file://server/share/a.png",
            "file:////server/share/a.png",
            r"\\server\share\a.png",
            r"file:///\\server\share\a.png",
            r"\\.\C:\a.png",
            "app://server/a.png",
            "https://a.example/C:/a.png",
            "file:///C:/a.txt",
            "images/a.png",
            "a.png",
            "file:",
            "",
        ] {
            assert_eq!(local_file(address), None, "{address}");
        }
    }

    #[test]
    fn a_tag_tells_where_its_picture_is() {
        let web = |address: &str| Source::Web {
            address: address.to_owned(),
            page: "https://a.example/page".to_owned(),
        };
        let found =
            figure(r#"img alt="A &amp; B" src="https://b.example/a.png?x=1&amp;y=2" width=300"#);
        assert_eq!(found.source, web("https://b.example/a.png?x=1&y=2"));
        assert_eq!(
            (found.name.as_str(), found.size),
            ("A & B", [Some(300.0), None])
        );
        assert_eq!(
            figure("img src=//b.example/a").source,
            web("https://b.example/a")
        );
        // The page would have loaded it later.
        let late =
            "img src='data:image/gif;base64,R0lGODlhAQABAAAAACw=' data-src='https://b.example/a'";
        assert_eq!(figure(late).source, web("https://b.example/a"));
        let picture = png(64, 48);
        let encoded = {
            const SIGNS: &[u8] =
                b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
            let bits: Vec<u8> = picture
                .iter()
                .flat_map(|byte| (0..8).rev().map(move |bit| byte >> bit & 1))
                .collect();
            let sign = |bits: &[u8]| {
                let value = (0..6).fold(0, |value, bit| value << 1 | bits.get(bit).unwrap_or(&0));
                SIGNS[value as usize] as char
            };
            bits.chunks(6).map(sign).collect::<String>()
        };
        assert_eq!(from_base64(&encoded).as_ref(), Some(&picture));
        let long = format!("{encoded}{}", "A".repeat(LONGEST_EMPTY));
        let found = figure(&format!("img src=\"data:image/png;base64,{long}==\""));
        let Source::Data(data) = found.source else {
            panic!("{:?}", found.source);
        };
        assert!(data.starts_with(&picture));
        for unknown in [
            "img",
            "img src=cid:a",
            "img src=images/a.png",
            "img src='data:,a'",
        ] {
            assert_eq!(figure(unknown).source, Source::Unknown, "{unknown}");
        }
        let page = Named::read("img src=http://b.example/a", "");
        assert!(
            matches!(page, Named::Figure(figure) if matches!(figure.source, Source::Web { .. }))
        );
    }

    #[test]
    fn small_pictures_become_the_words_for_them() {
        let read = |tag: &str| Named::read(tag, "");
        let words = |text: &str| Named::Words(text.to_owned());
        assert_eq!(read("img alt=🎉 src=https://a.example/a"), words("🎉"));
        assert_eq!(
            read("img alt='[doge]' src=https://a.example/a"),
            words("[doge]")
        );
        assert_eq!(
            read("img alt='x^2' style='height: 2.5ex; width: 90px'"),
            words("x^2")
        );
        assert_eq!(read("img alt=icon width=24"), words("icon"));
        for address in [
            "https://latex.csdn.net/eq?x%5E2",
            "//www.zhihu.com/equation?tex=x%5E2",
            "https://latex.codecogs.com/gif.latex?x%5E2",
            "https://wikimedia.org/api/rest_v1/media/math/render/svg/0f",
            "https://s0.wp.com/latex.php?latex=x%5E2&bg=ffffff",
            "https://math.jianshu.com/math?formula=x%5E2",
        ] {
            let tag = format!("img alt=x^2 src={address}");
            assert_eq!(read(&tag), words("x^2"), "{address}");
        }
        for tag in [
            "img alt=x src=https://a.example/latex/a.png",
            "img alt=x src=https://a.example/mathematics/1",
            "img alt=x src=https://a.example/math/1?size=large",
            "img alt=x src=https://a.example/equation",
            "img src=https://latex.csdn.net/eq?x",
            "img alt=x width=300 src=https://latex.csdn.net/eq?x",
            "img alt=[图片] src=https://a.example/1",
        ] {
            assert!(matches!(read(tag), Named::Figure(_)), "{tag}");
        }
        for nothing in [
            "img width=1 height=1 src=https://a.example/a",
            "img width=600 height=1 alt=line",
            "img style='width:0'",
            "img width=16 height=16 src=https://a.example/a",
        ] {
            assert_eq!(read(nothing), Named::Nothing, "{nothing}");
        }
        assert_eq!(figure("img alt=图 width=100% height=auto").size, [None; 2]);
        assert_eq!(
            figure("img width=9 style='WIDTH: 75pt'").size,
            [Some(100.0), None]
        );
        assert_eq!(
            figure("img width=400 height=20").size,
            [Some(400.0), Some(20.0)]
        );
    }

    #[test]
    fn pictures_that_a_text_names_stand_below_its_line() {
        let text = "# Title\n![one](D:\\a.png) and ![two](<D:/b (1).png>)\ntext\n\
            ![](https://a.example/c_(d).png \"title\")\n![beside](images/e.png)\n![broken](\n\
            <img src=\"D:\\f.png\" style=\"zoom:50%;\" /> a < b!";
        let figures = in_markdown(text);
        let line = |figure: &Figure| text[..figure.place].lines().count();
        assert_eq!(figures.iter().map(line).collect::<Vec<_>>(), [2, 2, 4, 7]);
        assert!(figures.iter().all(|figure| figure.is_extra));
        let sources: Vec<_> = figures.into_iter().map(|figure| figure.source).collect();
        let web = Source::Web {
            address: "https://a.example/c_(d).png".to_owned(),
            page: String::new(),
        };
        let file = |path: &str| Source::File(path.into());
        assert_eq!(
            sources,
            [
                file(r"D:\a.png"),
                file(r"D:\b (1).png"),
                web,
                file(r"D:\f.png")
            ]
        );
        assert!(in_markdown("wow! a < b ![] ![a] ![a]( <img").is_empty());
        // Links behind something that looks like the beginning of a picture must not be followed.
        for text in [
            "注意![1] 点击[退订](https://a.example/unsubscribe?u=1)",
            "![logo][logo] and [Home](https://a.example/?token=1)",
            "![a\\] b](https://a.example/1 [c](https://a.example/2",
        ] {
            assert!(in_markdown(text).is_empty(), "{text}");
        }
        let sources = |text: &str| {
            let figures = in_markdown(text).into_iter();
            figures
                .map(|figure| (figure.source, figure.name))
                .collect::<Vec<_>>()
        };
        let named = |path, name: &str| (file(path), name.to_owned());
        assert_eq!(
            sources("[![a [b] \\]](D:\\a b.png 'it is \"c\"')](https://a.example/)"),
            [named(r"D:\a b.png", r"a [b] \]")]
        );
        assert_eq!(
            sources("![one] ![two](D:\\(1)\\a.png)"),
            [named(r"D:\(1)\a.png", "two")]
        );
        // What stands behind the address does not belong to it.
        for rest in [
            "",
            " ",
            " =500x300",
            " =30%x \"title\"",
            " 'title :)'",
            " \"a) \"b\" c)\" ",
            " (title)",
            " 'title' =500x300",
            " \"a (b)\" =x300 ",
        ] {
            assert_eq!(
                sources(&format!(
                    "![one](D:\\a (1).png{rest}) ![two](<D:\\b(.png>{rest})"
                )),
                [named(r"D:\a (1).png", "one"), named(r"D:\b(.png", "two")],
                "{rest}"
            );
        }
        for start in [
            "![](",
            "![]( \"",
            "![](<",
            "![](a =",
            "![](a (",
            " ",
            "![](a \"b)",
        ] {
            let start = "![](a ".to_owned() + &start.repeat(20_000);
            assert!(in_markdown(&start).is_empty());
        }
    }

    /// As Word writes it: with a description before the data, and a copy in an old format.
    fn rtf(pictures: &[&[u8]]) -> Vec<u8> {
        let picture = |picture: &&[u8]| {
            let data = hex(picture);
            let (first, second) = data.split_at(data.len() / 2);
            format!(
                "text \\'d6\\'d0\\{{ {{\\*\\shppict{{\\pict{{\\*\\picprop{{\\sp{{\\sn a}}{{\\sv 1}}}}}}\
                \\picscalex50\\picscaley50\\picw9\\pich9\\picwgoal6300\\piccropl300\\pichgoal3000\\pngblip\
                \\bliptag-9{{\\*\\blipuid c9ad24f8}}\r\n{first}\r\n{second}}}}}\
                {{\\nonshppict{{\\pict\\wmetafile8 0102}}}}\\par"
            )
        };
        let bullet = "{\\*\\listpicttable{\\*\\listpicture{\\pict\\pngblip 00}}}";
        let text: String = pictures.iter().map(picture).collect();
        format!("{{\\rtf1\\ansi{bullet}{text}}}").into_bytes()
    }

    #[test]
    fn pictures_of_a_document_are_in_its_rtf() {
        let (one, two) = (png(3, 2), png(5, 4));
        let document = rtf(&[&one, &two]);
        let found = in_rtf(&document);
        let files: Vec<_> = found.iter().map(Embedded::file).collect();
        assert_eq!(files, [Some(one.clone()), Some(two.clone())]);
        let size = found[0].size.map(|size| size.map(|(length, _)| length));
        assert_eq!(size, [Some(200.0), Some(100.0)]);
        // Data can also be there as it is, with signs that mean something elsewhere.
        let mut binary = b"{\\rtf1{\\pict\\jpegblip\\bin5 }{\\\\}}{\\pict\\emfblip 01}}".to_vec();
        let found = in_rtf(&binary);
        assert_eq!(found[0].file().as_deref(), Some(b"}{\\\\}".as_slice()));
        assert_eq!((found.len(), found[1].file()), (2, None));
        // Broken ones end somewhere.
        for end in (0..binary.len()).rev() {
            binary.truncate(end);
            in_rtf(&binary);
        }
        in_rtf(b"{\\bin99999999999 a}}}}\\bin-5 \\");
    }

    #[test]
    fn a_picture_is_the_one_at_its_place_or_of_its_size() {
        let (one, two) = (png(3, 2), png(5, 4));
        let mut wanted = figure("img width=200 height=100");
        let find = |figure: &Figure, rtf: &[u8]| {
            let file = figure.embedded(&keep(rtf));
            file.map(|file| file.to_vec())
        };
        let document = rtf(&[&one, &two]);
        wanted.number = (1, 2);
        assert_eq!(find(&wanted, &document), Some(two.clone()));
        // A formula is only a picture on the page, and both of these would fit.
        wanted.number = (2, 3);
        assert_eq!(find(&wanted, &document), None);
        assert_eq!(find(&wanted, &rtf(&[&one])), Some(one.clone()));
        wanted.size = [Some(200.0), Some(150.0)];
        assert_eq!(find(&wanted, &rtf(&[&one])), None);
        // Here a drawing is one only on the page and a picture in it only in the other one, so the
        // count is the same, but not the place. Word cuts the percents off.
        let picture = |goal: [i32; 2], percent, file: &[u8]| {
            let [width, height] = goal;
            let file = hex(file);
            format!(
                "{{\\pict\\picwgoal{width}\\pichgoal{height}\\picscalex{percent}\\picscaley{percent}\\pngblip {file}}}"
            )
        };
        let document = format!(
            "{{\\rtf1{{\\headerl {0}}}{{\\footerr {0}}}{0}{1}}}",
            picture([1800, 1200], 100, &one),
            picture([8313, 6231], 99, &two),
        );
        let on_page = |width: f32, height: f32, index| Figure {
            size: [Some(width), Some(height)],
            number: (index, 2),
            ..figure("img")
        };
        let document = document.as_bytes();
        assert_eq!(find(&on_page(554.0, 415.0, 0), document), Some(two.clone()));
        assert_eq!(find(&on_page(554.0, 415.0, 1), document), Some(two));
        assert_eq!(find(&on_page(272.0, 210.0, 1), document), None);
    }

    #[test]
    fn a_temporary_file_that_was_written_again_is_another_picture() {
        initialize_com();
        let folder = test_dir("figures-files");
        let archive = Archive::new(&test_dir("figures-history"));
        let look = |path: &Path, time: i64| {
            let figure = Figure {
                source: Source::File(path.to_owned()),
                ..figure("img")
            };
            let search = Search {
                figure,
                entry: 1,
                time,
                order: None,
                album: Album::default(),
            };
            search.perform(&archive).map(|(_, size)| size)
        };
        let temporary = folder.join("Temp").join("clip_image001.png");
        std::fs::create_dir_all(temporary.parent().unwrap()).unwrap();
        std::fs::write(&temporary, png(3, 2)).unwrap();
        let now = crate::win::now_ms();
        assert_eq!(look(&temporary, now), Some((3, 2)));
        assert_eq!(look(&temporary, now - 60_000), None);
        assert_eq!(look(&folder.join("gone.png"), now), None);
        assert_eq!(look(&folder.join("Temp"), now), None);
        // A path can be written like an address.
        let plain = |name: &str| read_file(&folder.join(name)).map(|(_, size)| size);
        std::fs::write(folder.join("a b.png"), png(5, 4)).unwrap();
        assert_eq!(plain("a%20b.png"), Some((5, 4)));
        std::fs::write(folder.join("a%20b.png"), png(3, 2)).unwrap();
        assert_eq!(plain("a%20b.png"), Some((3, 2)));
        // Whoever chooses another folder still has that of Word in it.
        for path in [
            r"D:\tmp\a.png",
            r"R:\msohtmlclip1\01\a.png",
            r"C:\Users\A~1\TEMP\a.png",
        ] {
            assert!(is_temporary(Path::new(path)), "{path}");
        }
        assert!(is_temporary(&std::env::temp_dir().join("a.png")));
        assert!(!is_temporary(Path::new(r"D:\Templates\temp.png")));
    }
}
