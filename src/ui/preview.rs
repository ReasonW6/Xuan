//! The page that shows one entry completely.

use std::fs::{Metadata, symlink_metadata};
use std::mem::discriminant;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use super::app::{Action, App, Drag, Focus};
use super::canvas::{Align, Bitmap, Canvas, Color, Layout, Rect, Style, rect};
use super::edit::can_change;
use super::figures::{self, Found, Search};
use super::flow::{Flow, Script};
use super::html::{self, Document, MAX_LENGTH};
use super::icons::Icon;
use super::list::{
    BESIDE_ICON, BESIDE_MARK, SOURCE_ICON, describe_day, describe_time, file_name, local_time,
};
use super::loader::{Original, Request, View};
use super::look::{Look, has_files, is_code, is_cut, split_link};
use super::motion::{FAST, SMOOTH};
use super::table::{self, Grid, Table};
use super::widgets::{BUTTON, Button, MARGIN, draw_dot};
use crate::clipboard::{is_on_network, is_out_of_sight};
use crate::image::{self, Pixels};
use crate::store::{Entry, Format, Kind, Store};
use crate::win::{Result, now_ms};

const PADDING: f32 = 14.0;
/// Space around the swatch of a color.
pub const AROUND: f32 = 5.0;
/// Height of each way to write a color.
const VALUE: f32 = 50.0;
/// Sentences up to this length are shown large.
const SHORT: usize = 60;
const FILE_ROW: f32 = 52.0;
/// The same with the folder of the file below its name.
const FILE_IN_FOLDER: f32 = 70.0;
/// The folder above files that share it.
const FOLDER_ROW: f32 = 40.0;
/// Direct2D draws nothing larger.
pub const MAX_PICTURE: f32 = 16_000.0;
/// Pictures in a text are kept ready up to that many heights of the page away from what is visible.
const KEPT_PAGES: f32 = 4.0;
/// What takes longer to read than a frame may take: bytes of text and pixels of a picture. The
/// loader does that, and meanwhile the page shows the beginning or the small version.
const LONG: usize = 1 << 20;
/// Formatting takes longer to read than text, above all that of tables with many cells.
const LONG_HTML: usize = 1 << 17;
const LARGE: u64 = 1 << 21;
/// How long the lines that are not visible yet may hold up a frame.
const AHEAD: Duration = Duration::from_millis(3);

enum Body {
    Text(Flow),
    /// A sentence, or an address with the letter of its site. Its lines are balanced for a width.
    Short(String, Option<(f32, Layout)>),
    Code(Flow),
    Table(Grid),
    /// A color, and how it was written if that is none of the ways below it.
    Color(Color, Option<String>),
    Image(Picture),
    /// They are in this folder, if it is the same for all of them.
    Files(Vec<ListedFile>, Option<PathBuf>),
}

/// What the preview shows of a text. It can be read on another thread.
pub struct Text {
    page: Page,
    details: String,
}

enum Page {
    Text(Script),
    Short(String),
    Code(Script),
    Table(Table),
    Color(Color, Option<String>),
}

impl From<Page> for Body {
    fn from(page: Page) -> Self {
        match page {
            Page::Text(script) => Self::Text(Flow::new(script)),
            Page::Short(text) => Self::Short(text, None),
            Page::Code(script) => Self::Code(Flow::new(script)),
            Page::Table(table) => Self::Table(Grid::new(table)),
            Page::Color(color, written) => Self::Color(color, written),
        }
    }
}

impl Text {
    pub fn read(store: &Store, entry: &Entry) -> Result<Self> {
        let plain = store.payload(entry.id, Format::Text)?.unwrap_or_default();
        let plain = String::from_utf8(plain)
            .unwrap_or_else(|error| String::from_utf8_lossy(error.as_bytes()).into_owned());
        let html = store.payload(entry.id, Format::Html)?;
        Ok(Self::new(entry, &plain, html, false))
    }

    /// `is_cut` tells that this is not all of the text.
    fn new(entry: &Entry, plain: &str, html: Option<Vec<u8>>, is_cut: bool) -> Self {
        if let Look::Color(color, text) = Look::of(entry) {
            let is_shown = notations(color).iter().any(|(_, value)| *value == text);
            return Self {
                page: Page::Color(color, (!is_shown).then_some(text)),
                details: describe_contrast(color),
            };
        }
        let mut details = format!("{} 个字符", entry.length);
        // Browsers copy addresses with emphasis that says nothing.
        if entry.kind == Kind::Link {
            let page = Page::Short(plain.trim().to_owned());
            return Self { page, details };
        }
        let goes_on = is_cut || entry.length > MAX_LENGTH;
        if goes_on {
            details += " · 只显示开头";
        }
        // Editors copy code as HTML too, but the original keeps its indentation.
        if is_code(plain) {
            let code = plain.chars().take(MAX_LENGTH).collect();
            let count = plain.trim_end().lines().count();
            // How many lines there are is only known from all of them.
            if !is_cut {
                details = format!("{count} 行 · {details}");
            }
            let page = Page::Code(Script::code(code));
            return Self { page, details };
        }
        // Merged cells and headings are only known from the formatting.
        let beginning = plain
            .char_indices()
            .nth(MAX_LENGTH)
            .map_or(plain, |(end, _)| &plain[..end]);
        // Without a table in it, the text has to look exactly like one.
        let is_rich = entry.rich && html.is_none();
        let table = html.as_deref().and_then(html::table);
        let table = table.or_else(|| Some((table::of_text(beginning, goes_on, is_rich)?, goes_on)));
        if let Some((table, ends_early)) = table {
            if is_cut {
                let page = Page::Table(table);
                return Self { page, details };
            }
            let goes_on = goes_on || ends_early;
            let (rows, columns) = table.size();
            let rows = match goes_on {
                // Cells can have several lines.
                true => format!("约 {} 行", plain.trim_end().lines().count()),
                false => format!("{rows} 行"),
            };
            let end = if goes_on { " · 只显示开头" } else { "" };
            let details = format!("{rows} × {columns} 列{end}");
            let page = Page::Table(table);
            return Self { page, details };
        }
        // Some programs provide HTML that contains nothing readable.
        let mut document = html.map_or_else(Document::default, |html| html::parse(&html));
        if document.text.trim().is_empty() {
            document.text = plain.chars().take(MAX_LENGTH).collect();
            document.runs.clear();
            let end = document.text.len();
            let figures = document.figures.iter_mut();
            figures.for_each(|figure| figure.place = end);
        }
        // Those of the beginning would only be looked for twice.
        if document.figures.is_empty() && !is_cut {
            document.figures = figures::in_markdown(&document.text);
        }
        let mut pictures = document.figures.iter().filter(|figure| !figure.is_extra);
        if pictures.next().is_some() {
            details += &format!(" · {} 张图片", 1 + pictures.count());
        }
        let is_short = document.runs.is_empty()
            && document.figures.is_empty()
            && entry.length <= SHORT
            && !document.text.trim().contains('\n');
        let page = if is_short {
            Page::Short(document.text.trim().to_owned())
        } else {
            Page::Text(Script::text(document, entry.rich))
        };
        Self { page, details }
    }
}

struct ListedFile {
    path: PathBuf,
    exists: bool,
    /// Size and when it was changed, as far as that is known.
    facts: String,
}

impl ListedFile {
    fn new(path: &Path, exists: bool, metadata: Option<Metadata>) -> Self {
        let mut facts = Vec::new();
        if let Some(metadata) = metadata {
            if metadata.is_file() {
                facts.push(format_size(metadata.len() as i64));
            }
            let changed = metadata.modified().ok();
            let changed = changed.and_then(|time| time.duration_since(UNIX_EPOCH).ok());
            if let Some(changed) = changed {
                let time = local_time(changed.as_millis() as i64);
                let time = describe_time(time, local_time(now_ms()));
                // Only numbers stand apart from Chinese.
                let space = if time.starts_with(|first: char| first.is_ascii_digit()) {
                    " "
                } else {
                    ""
                };
                facts.push(format!("修改于{space}{time}"));
            }
        }
        Self {
            path: path.to_owned(),
            exists,
            facts: facts.join(" · "),
        }
    }
}

pub struct Picture {
    /// `None` if it cannot be read.
    original: Option<Original>,
    pub size: (u32, u32),
    /// Decoded for the size of the panel.
    pub bitmap: Option<Bitmap>,
    /// The bitmap was made before the file was copied again.
    is_old: bool,
    /// The small version as a file, which tells whether it still is the same picture.
    small: Option<Vec<u8>>,
    /// Came from the loader and has to become the bitmap.
    loaded: Option<Pixels>,
    /// The size that the loader was asked for, and the ticket of that request.
    asked: Option<([u32; 2], u64)>,
    /// It has not answered yet.
    pub is_awaited: bool,
}

impl Picture {
    pub fn new(original: Option<Original>, size: (u32, u32), loaded: Option<Pixels>) -> Self {
        Self {
            original,
            size,
            bitmap: None,
            is_old: false,
            small: None,
            loaded,
            asked: None,
            is_awaited: false,
        }
    }

    /// Whether it was asked for with this ticket.
    pub fn awaits(&self, ticket: u64) -> bool {
        self.asked.is_some_and(|(_, asked)| asked == ticket)
    }

    /// The loader has read it, or could not. What is there stays then.
    pub fn take(&mut self, view: Option<View>) {
        self.is_awaited = false;
        let Some(view) = view else { return };
        if view.pixels.is_none() {
            // The file was changed since it was copied, so the next frame asks once more.
            (self.size, self.bitmap, self.asked) = (view.size, None, None);
            self.is_old = false;
        }
        self.loaded = view.pixels;
    }

    /// Leaves only what is needed to read it again.
    fn release(&mut self) {
        (self.bitmap, self.loaded, self.asked) = (None, None, None);
        self.is_awaited = false;
    }
}

pub struct Preview {
    pub entry: i64,
    /// When that was copied, and how much there is of it. Formats can come later than the text.
    copy: (i64, i64),
    pub scroll: f32,
    pub height: f32,
    /// How far a wide table is moved to the left, and how much further than the page it reaches.
    pub across: f32,
    beyond: f32,
    body: Body,
    details: String,
    /// The text is too long to read it here, or the files are too far away to look at them. The
    /// loader has to.
    is_waiting: bool,
    /// The ticket of the request for that.
    asked: Option<u64>,
    /// Meanwhile the text of an earlier copy is shown, whose pictures may be other ones.
    is_earlier: bool,
}

impl Preview {
    /// `missing` tells what is known about the file of the entry, if it is only one.
    pub fn load(store: &Store, entry: &Entry, missing: bool) -> Result<Self> {
        let payload = |format| store.payload(entry.id, format);
        let text = |data: Vec<u8>| String::from_utf8_lossy(&data).into_owned();
        let size = (entry.width, entry.height);
        let dimensions = format!("{}×{}", size.0, size.1);
        // Pictures that are too large for the history are read from their file. That can take a
        // while, so the small version stands in for them.
        if entry.kind == Kind::Files
            && Look::of(entry) == Look::Image
            && entry.width > 0
            && !missing
        {
            let small = payload(Format::Thumbnail)?;
            let pixels = small.as_ref();
            let pixels = pixels.and_then(|file| image::decode_premultiplied(file).ok());
            let original = Original::File(PathBuf::from(&entry.preview));
            let picture = Picture {
                small,
                ..Picture::new(Some(original), size, pixels)
            };
            return Ok(Self::new(entry, Body::Image(picture), dimensions));
        }
        let (body, details) = match entry.kind {
            Kind::Text | Kind::Link => {
                let length = |format| Result::Ok(store.length(entry.id, format)?.unwrap_or(0));
                let (text, html) = (length(Format::Text)?, length(Format::Html)?);
                let is_long = text + html > LONG || html > LONG_HTML;
                let text = if is_long {
                    Text::new(entry, &entry.preview, None, is_cut(entry))
                } else {
                    Text::read(store, entry)?
                };
                return Ok(Self {
                    is_waiting: is_long,
                    ..Self::new(entry, text.page.into(), text.details)
                });
            }
            Kind::Image => {
                let length = match store.length(entry.id, Format::Png)? {
                    None => store.length(entry.id, Format::Original)?,
                    length => length,
                };
                let details = format!("{dimensions} · {}", format_size(length.unwrap_or(0) as i64));
                let small = if size.0 as u64 * size.1 as u64 > LARGE {
                    payload(Format::Thumbnail)?
                } else {
                    None
                };
                let pixels = small.as_ref();
                let pixels = pixels.and_then(|file| image::decode_premultiplied(file).ok());
                let original = match &small {
                    Some(_) => Some(Original::Stored(entry.id)),
                    None => {
                        let file = store.picture(entry.id)?;
                        file.map(|file| Original::Data(Arc::new(file)))
                    }
                };
                let picture = Picture {
                    small,
                    ..Picture::new(original, size, pixels)
                };
                (Body::Image(picture), details)
            }
            Kind::Files => {
                let list = payload(Format::Files)?.map(text).unwrap_or_default();
                let paths = || list.lines().map(Path::new);
                // A single file is looked for anyway, and this is loaded again after that.
                let is_missing = entry.length == 1 && missing;
                if is_missing || paths().any(is_on_network) {
                    let files = paths().map(|path| ListedFile::new(path, !is_missing, None));
                    let body = list_files(files.collect());
                    return Ok(Self {
                        is_waiting: entry.length > 1,
                        ..Self::new(entry, body, String::new())
                    });
                }
                describe_files(paths().map(|path| (path, symlink_metadata(path).ok())))
            }
        };
        Ok(Self::new(entry, body, details))
    }

    /// The loader has read the picture file, or could not. The small version stays then.
    pub fn picture_loaded(&mut self, ticket: u64, view: Option<View>) {
        let picture = match &mut self.body {
            Body::Image(picture) => picture,
            Body::Text(flow) => return flow.picture_loaded(ticket, view),
            _ => return,
        };
        if !picture.awaits(ticket) {
            return;
        }
        if let Some(view) = &view {
            let (width, height) = view.size;
            self.details = format!("{width}×{height} · {}", format_size(view.length as i64));
        }
        picture.take(view);
    }

    /// The loader has looked for a picture of the text.
    pub fn figure_found(&mut self, ticket: u64, found: Option<Found>) {
        if let Body::Text(flow) = &mut self.body {
            flow.figure_found(ticket, found);
        }
    }

    /// What the loader has to find out for this preview of an entry.
    pub fn request(&mut self, entry: &Entry, ticket: u64) -> Option<Request> {
        if !std::mem::take(&mut self.is_waiting) {
            return None;
        }
        self.asked = Some(ticket);
        Some(match &self.body {
            Body::Files(files, _) => {
                let files = files.iter().map(|file| file.path.clone());
                Request::Files(ticket, files.collect())
            }
            _ => Request::Text(ticket, entry.clone()),
        })
    }

    /// The loader has read the text. Without it, the beginning stays.
    pub fn text_loaded(&mut self, ticket: u64, text: Result<Text>) -> Result<()> {
        if self.asked == Some(ticket) {
            let text = text?;
            let body = text.page.into();
            if std::mem::take(&mut self.is_earlier) || !shows_same(&self.body, &body) {
                let before = std::mem::replace(&mut self.body, body);
                if let (Body::Text(flow), Body::Text(before)) = (&mut self.body, before) {
                    flow.go_on_from(before);
                }
            }
            self.details = text.details;
        }
        Ok(())
    }

    /// The loader has looked at the files.
    pub fn files_loaded(&mut self, ticket: u64, metadata: Vec<Option<Metadata>>) {
        if let Body::Files(files, _) = &self.body
            && self.asked == Some(ticket)
        {
            let paths = files.iter().map(|file| file.path.as_path());
            (self.body, self.details) = describe_files(paths.zip(metadata));
        }
    }

    pub fn shows_missing_files(&self) -> bool {
        matches!(&self.body, Body::Files(files, _) if files.iter().any(|file| !file.exists))
    }

    pub fn shows_picture(&self) -> bool {
        matches!(self.body, Body::Image(_))
    }

    /// Width of the picture as it was decoded, and whether it is from before a copy.
    #[cfg(test)]
    pub fn shown_picture(&self) -> Option<(u32, bool)> {
        let Body::Image(picture) = &self.body else {
            return None;
        };
        let bitmap = picture.bitmap.as_ref()?;
        Some((unsafe { bitmap.GetPixelSize() }.width, picture.is_old))
    }

    #[cfg(test)]
    pub fn awaits_picture(&self) -> bool {
        matches!(&self.body, Body::Image(picture) if picture.is_awaited)
    }

    #[cfg(test)]
    pub fn shown_text(&self) -> &str {
        match &self.body {
            Body::Text(flow) | Body::Code(flow) => flow.text(),
            _ => "",
        }
    }

    /// Whether the pictures of the text are still wanted, now and later.
    #[cfg(test)]
    pub fn order(&self) -> super::sites::Order {
        match &self.body {
            Body::Text(flow) => flow.order(),
            _ => panic!("no text"),
        }
    }

    /// The size of each picture in the text, and whether it can be seen.
    #[cfg(test)]
    pub fn shown_plates(&self) -> Vec<([f32; 2], bool)> {
        match &self.body {
            Body::Text(flow) => flow.shown_plates(),
            _ => Vec::new(),
        }
    }

    #[cfg(test)]
    pub fn find_plates(&mut self, side: u32) {
        if let Body::Text(flow) = &mut self.body {
            flow.find_plates(side);
        }
    }

    #[cfg(test)]
    pub fn shown_table(&self) -> Option<&Table> {
        match &self.body {
            Body::Table(grid) => Some(grid.table()),
            _ => None,
        }
    }

    /// Takes the place of an earlier preview of the same entry.
    pub fn go_on_from(&mut self, before: Self) {
        if discriminant(&self.body) == discriminant(&before.body) {
            (self.scroll, self.height) = (before.scroll, before.height);
            (self.across, self.beyond) = (before.across, before.beyond);
        }
        if shows_same(&self.body, &before.body) && self.copy == before.copy {
            // With the pictures that it has already.
            self.body = before.body;
            return;
        }
        match (&mut self.body, before.body) {
            (Body::Image(picture), Body::Image(old))
                if picture.small.is_some()
                    && (&picture.small, picture.size) == (&old.small, old.size)
                    && old.bitmap.is_some() =>
            {
                // It is sharper than the small version, which would be seen until the file was
                // read.
                (picture.bitmap, picture.is_old, picture.loaded) = (old.bitmap, true, None);
                self.details = before.details;
            }
            // The same for the beginning of a text.
            (
                Body::Text(_) | Body::Code(_) | Body::Table(_) | Body::Short(..),
                old @ (Body::Text(_) | Body::Code(_) | Body::Table(_)),
            ) if self.is_waiting => {
                self.is_earlier = before.is_earlier || self.copy != before.copy;
                (self.body, self.details) = (old, before.details);
                (self.scroll, self.height) = (before.scroll, before.height);
            }
            (Body::Text(flow), Body::Text(old)) => flow.go_on_from(old),
            (Body::Files(files, _), Body::Files(old, folder))
                if self.is_waiting
                    && files
                        .iter()
                        .map(|file| &file.path)
                        .eq(old.iter().map(|file| &file.path)) =>
            {
                // What was known about them stays until there is an answer.
                self.body = Body::Files(old, folder);
                self.details = before.details;
            }
            _ => {}
        }
    }

    fn new(entry: &Entry, body: Body, details: String) -> Self {
        Self {
            entry: entry.id,
            copy: (entry.time, entry.size),
            scroll: 0.0,
            height: 0.0,
            across: 0.0,
            beyond: 0.0,
            body,
            details,
            is_waiting: false,
            asked: None,
            is_earlier: false,
        }
    }
}

/// Whether both are the same text with pictures.
fn shows_same(one: &Body, other: &Body) -> bool {
    matches!((one, other), (Body::Text(one), Body::Text(other)) if one.shows_same(other))
}

/// Files that exist have metadata.
fn describe_files<'a>(files: impl Iterator<Item = (&'a Path, Option<Metadata>)>) -> (Body, String) {
    // Folders do not tell how large they are.
    let mut total = Some(0);
    let files: Vec<_> = files
        .map(|(path, metadata)| {
            let size = metadata.as_ref().filter(|file| file.is_file());
            total = total.zip(size).map(|(total, file)| total + file.len());
            let exists = metadata.is_some() || is_out_of_sight(path);
            ListedFile::new(path, exists, metadata)
        })
        .collect();
    let missing = files.iter().filter(|file| !file.exists).count();
    // The size of a single file is beside it.
    let details = match total {
        _ if files.len() <= 1 => String::new(),
        _ if missing > 0 => format!("{missing} 个已失效"),
        Some(total) => format!("共 {}", format_size(total as i64)),
        None => String::new(),
    };
    (list_files(files), details)
}

fn list_files(files: Vec<ListedFile>) -> Body {
    let folder = files.first().and_then(|file| file.path.parent());
    let folder = folder.filter(|folder| {
        let mut files = files.iter();
        files.all(|file| file.path.parent() == Some(folder))
    });
    let folder = folder.map(Path::to_owned);
    Body::Files(files, folder)
}

/// Whether a time leaves out its hours for the tags beside it, given both widths of it. It does not
/// if there is no space for them even then.
fn takes_day((time, day): (f32, f32), tags: f32, space: f32) -> bool {
    time > space || (time + tags > space && day + tags <= space)
}

pub fn format_size(bytes: i64) -> String {
    let bytes = bytes as f64;
    match bytes {
        ..1024.0 => format!("{bytes} B"),
        ..1048576.0 => format!("{:.0} KB", bytes / 1024.0),
        ..1073741824.0 => format!("{:.1} MB", bytes / 1048576.0),
        _ => format!("{:.2} GB", bytes / 1073741824.0),
    }
}

impl App {
    pub fn draw_preview(&mut self, canvas: &mut Canvas) {
        let theme = self.theme;
        let Some(mut preview) = self.preview.take() else {
            return;
        };
        let Some(entry) = self.entry(preview.entry).cloned() else {
            // The background process may have cleaned it up meanwhile.
            self.view = super::app::View::List;
            // The keys stay with a menu or a dialog, which can be without a field.
            if self.focus.is_none() && self.dialog.is_none() {
                self.set_focus(Some(Focus::Search));
            }
            return;
        };

        // Something else begins at its top.
        let name = ("preview", entry.id, discriminant(&preview.body));
        let mut is_settled = true;
        if let Body::Text(flow) = &mut preview.body
            && let Some(shift) = flow.settle(canvas, preview.scroll - PADDING)
        {
            preview.scroll += shift;
            preview.height = flow.height() + 2.0 * PADDING;
            self.motion.shift(name, shift);
            is_settled = false;
        }
        let limit = (preview.height - self.frame.sheet().height).max(0.0);
        let to_end = preview.scroll > limit;
        preview.scroll = preview.scroll.clamp(0.0, limit);
        if let (Some(Drag::Scrollbar(from, scroll)), Some((_, y))) = (&mut self.drag, self.mouse)
            && !is_settled
        {
            // The same distance of the mouse is another one of the page now.
            (*from, *scroll) = (y, preview.scroll);
        }
        let scroll = self.motion.approach(name, 0.0, preview.scroll, SMOOTH);
        let clip = self.clip;
        self.clip = clip.intersect(&self.frame.sheet());
        canvas.fill(self.frame.sheet(), theme.slip, theme.sheet);
        // Clips have square corners, so the content stays clear of the round ones of the sheet.
        let visible = rect(
            self.frame.sheet().x,
            self.frame.sheet().y + 6.0,
            self.frame.sheet().width,
            self.frame.sheet().height - 12.0,
        );
        let width = self.frame.sheet().width - 2.0 * PADDING;
        let (x, y) = (
            self.frame.sheet().x + PADDING,
            self.frame.sheet().y + PADDING - scroll,
        );
        match &mut preview.body {
            Body::Text(flow) | Body::Code(flow) => {
                // Only the whole text tells where its end is.
                let bottom = if to_end && preview.height > 0.0 {
                    f32::MAX
                } else {
                    visible.bottom() - y
                };
                if !flow.go_on(canvas, width, bottom, AHEAD) {
                    self.redraw();
                }
                preview.height = flow.height() + 2.0 * PADDING;
                self.prepare_plates(canvas, flow, &entry, scroll - PADDING);
                let moving = self.drag.is_some();
                canvas.clip(visible, |canvas| {
                    flow.draw(canvas, (x, y), visible, &theme, moving);
                });
            }
            Body::Table(grid) => {
                let stage = self.frame.sheet().inset(AROUND);
                let (width, height) = grid.arrange(canvas, stage.width);
                preview.height = height + 2.0 * AROUND;
                preview.beyond = (width - stage.width).max(0.0);
                preview.across = preview.across.clamp(0.0, preview.beyond);
                let name = ("preview across", entry.id);
                let across = self.motion.approach(name, 0.0, preview.across, SMOOTH);
                // Whole pixels, so that its lines are sharp.
                let place = canvas.snap(rect(stage.x - across, stage.y - scroll, width, height));
                let table = rect(stage.x, place.y, stage.width, height);
                let visible = table.intersect(&stage);
                canvas.clip(visible, |canvas| {
                    grid.draw(canvas, (place.x, place.y), visible, &theme);
                });
                canvas.stroke(visible, theme.inner, theme.outline, 1.0);
                // Below the last row if there is space for it.
                let bottom = (visible.bottom() + 11.0).min(stage.bottom());
                let bar = rect(visible.x, bottom - 11.0, visible.width, 10.0);
                self.draw_across(canvas, bar, across, preview.beyond);
            }
            Body::Short(text, balanced) => {
                let ends_wide = text.ends_with(|end| "，。、；：！？".contains(end));
                let is_link = entry.kind == Kind::Link;
                let (style, space) = if is_link {
                    (Style::Body, width - 32.0)
                } else {
                    (Style::Large, width - 8.0)
                };
                let (balance, text) =
                    balanced.get_or_insert_with(|| (0.0, canvas.document(text, style, space)));
                if *balance != space {
                    text.balance(space);
                    *balance = space;
                }
                let above = if is_link { 108.0 } else { 0.0 };
                let height = above + text.height;
                preview.height = height + 2.0 * PADDING;
                let sheet = self.frame.sheet();
                let y = if preview.height > sheet.height {
                    y
                } else {
                    // A little above the middle looks centered.
                    sheet.y + (sheet.height - height) * 0.46
                };
                let color = if is_link { theme.secondary } else { theme.text };
                // More than half of a wide mark is empty, so the text would look shifted.
                let shift = if ends_wide { style.size() * 0.6 } else { 0.0 };
                let left = sheet.x + (sheet.width - text.width + shift) / 2.0;
                canvas.clip(visible, |canvas| {
                    if is_link {
                        let (site, _) = split_link(&entry.preview);
                        let middle = sheet.x + sheet.width / 2.0;
                        let tile = rect(middle - 28.0, y, 56.0, 56.0);
                        self.draw_site(canvas, &entry.preview, tile, (theme.emblem, Style::Title));
                        let line = rect(x, tile.bottom() + 16.0, width, 24.0);
                        canvas.text(site, Style::Heading, line, Align::Center, theme.text);
                    }
                    canvas.draw_layout(text, left, y + above, color)
                });
            }
            Body::Color(color, written) => {
                preview.height = 0.0;
                self.draw_color(canvas, *color, written.as_deref());
            }
            Body::Image(picture) => {
                let stage = self.frame.sheet().inset(AROUND);
                let size = self.picture_size(picture.size, 1.0, stage);
                let pixels = size.map(|length| (length * self.scale).round() as u32);
                self.prepare_picture(canvas, picture, pixels, true);
                preview.height = size[1] + 2.0 * AROUND;
                let snap = |value: f32| (value * self.scale).round() / self.scale;
                let area = rect(
                    snap(stage.x + (stage.width - size[0]) / 2.0),
                    snap(stage.y + ((stage.height - size[1]) / 2.0).max(0.0) - scroll),
                    size[0],
                    size[1],
                );
                let Some(bitmap) = &picture.bitmap else {
                    canvas.icon(Icon::Image, 40.0, self.frame.sheet(), theme.icon);
                    self.finish_preview(canvas, &entry, preview, scroll, clip);
                    return;
                };
                let radius = picture_radius(size, theme.inner);
                // Long ones move behind a frame.
                let visible = area.intersect(&stage);
                let stands_in = self.drag.is_some() || picture.is_awaited;
                canvas.part(bitmap, [area, visible], radius, stands_in);
                canvas.stroke(visible, radius, theme.outline, 1.0);
            }
            Body::Files(files, folder) => {
                let above = if folder.is_some() { FOLDER_ROW } else { 0.0 };
                let height = if folder.is_some() {
                    FILE_ROW
                } else {
                    FILE_IN_FOLDER
                };
                preview.height = above + height * files.len() as f32 + 16.0;
                let sheet = self.frame.sheet();
                canvas.clip(visible, |canvas| {
                    let top = sheet.y + 8.0 - scroll;
                    if let Some(folder) = &folder {
                        let row = rect(x, top, width, FOLDER_ROW - 4.0);
                        self.draw_folder(canvas, folder, row);
                    }
                    for (index, file) in files.iter().enumerate() {
                        let y = top + above + height * index as f32;
                        if y > sheet.y - height && y < sheet.bottom() {
                            self.draw_file(canvas, file, folder.is_some(), y);
                        }
                    }
                });
            }
        }
        self.finish_preview(canvas, &entry, preview, scroll, clip);
    }

    /// Makes the bitmap of a picture for this size in device pixels. The loader reads the picture for
    /// that, unless it is small and wanted `at_once`.
    fn prepare_picture(
        &mut self,
        canvas: &Canvas,
        picture: &mut Picture,
        pixels: [u32; 2],
        at_once: bool,
    ) {
        // Decoding takes too long for every step while the panel changes its size.
        let bitmap = |pixels: Pixels| canvas.create_bitmap(&pixels);
        if let Some(Ok(loaded)) = picture.loaded.take().map(bitmap) {
            (picture.bitmap, picture.is_old) = (Some(loaded), false);
        }
        let fits = picture.bitmap.as_ref().is_some_and(|bitmap| {
            let size = unsafe { bitmap.GetPixelSize() };
            let is_right = [size.width, size.height] == pixels && !picture.is_old;
            is_right || self.drag.is_some()
        });
        if fits {
            return;
        }
        let [width, height] = pixels;
        match &picture.original {
            Some(Original::Data(file)) if at_once => {
                let all = (0, 0, width, height);
                let resized = image::resize(&**file, (width, height), all);
                picture.bitmap = resized.and_then(bitmap).ok();
                if picture.bitmap.is_none() {
                    // It would fail again with every frame.
                    picture.original = None;
                }
            }
            Some(original) if picture.asked.is_none_or(|(asked, _)| asked != pixels) => {
                let ticket = self.ticket();
                (picture.asked, picture.is_awaited) = (Some((pixels, ticket)), true);
                self.loader.request(Request::View {
                    ticket,
                    original: original.clone(),
                    expected: picture.size,
                    size: (width, height),
                });
            }
            _ => {}
        }
    }

    /// Has the pictures of a text loaded that are visible or nearly so. `top` is where the visible
    /// part of the text begins.
    fn prepare_plates(&mut self, canvas: &Canvas, flow: &mut Flow, entry: &Entry, top: f32) {
        let page = self.frame.sheet().height;
        let (order, album) = (flow.order(), flow.album());
        for (plate, above, below) in flow.placed_plates() {
            let distance = (top - below).max(above - top - page);
            if distance > page {
                if distance > KEPT_PAGES * page
                    && let Some((picture, _)) = plate.picture(self.scale)
                {
                    picture.release();
                }
                continue;
            }
            if let Some((ticket, figure)) = plate.look_for(|| self.ticket()) {
                let search = Search {
                    figure,
                    entry: entry.id,
                    time: entry.time,
                    order: self.settings.web_pictures.then(|| order.clone()),
                    album: album.clone(),
                };
                let request = Request::Figure(ticket, Box::new(search));
                self.loader.request(request);
            } else if let Some((picture, pixels)) = plate.picture(self.scale) {
                self.prepare_picture(canvas, picture, pixels, false);
            }
        }
    }

    /// Size of a picture that is as large as fits into `area`. It is enlarged up to `largest`
    /// times.
    pub fn picture_size(&self, (width, height): (u32, u32), largest: f32, area: Rect) -> [f32; 2] {
        let space = (area.width, area.height);
        let (width, height) = (
            width.max(1) as f32 / self.scale,
            height.max(1) as f32 / self.scale,
        );
        let across = (space.0 / width).min(largest);
        // Long screenshots stay readable and scroll instead of shrinking to a strip.
        let factor = if height > 2.2 * width {
            across.min(MAX_PICTURE / self.scale / height)
        } else {
            across.min(space.1 / height)
        };
        // Whole pixels, so that all edges are sharp.
        [width * factor, height * factor]
            .map(|length| (length * self.scale).round().max(1.0) / self.scale)
    }

    /// When and where an entry was copied, in the same way as in the list.
    pub fn draw_origin(&mut self, canvas: &mut Canvas, entry: &Entry, mut line: Rect) {
        let theme = self.theme;
        if let Some(id) = entry.source {
            let area = rect(line.x, line.y, SOURCE_ICON, SOURCE_ICON);
            match self.source_icon(canvas, id) {
                Some(icon) => canvas.bitmap(&icon, canvas.snap(area), 0.0),
                None => canvas.icon(Icon::File, SOURCE_ICON, area, theme.icon),
            }
            self.offer_source(canvas, entry, area.inset(-4.0));
            line.x += SOURCE_ICON + BESIDE_ICON;
            line.width -= SOURCE_ICON + BESIDE_ICON;
        }
        let (copied, now) = (local_time(entry.time), local_time(now_ms()));
        let mut time = describe_time(copied, now);
        let day = describe_day(copied, now);
        let tags = self.space_for_tags(canvas, entry);
        let mut width = |text: &str| canvas.layout(text, Style::Caption, 1000.0, 1).width;
        let widths = (width(&time), width(&day));
        if !day.is_empty() && takes_day(widths, tags, line.width) {
            time = day;
        }
        let width = canvas.text(&time, Style::Caption, line, Align::Start, theme.tertiary);
        if tags > 0.0 && width + tags <= line.width {
            let start = width + BESIDE_MARK;
            let line = rect(line.x + start, line.y, line.width - start, line.height);
            self.draw_tags(canvas, entry, line);
        }
    }

    /// Everything around the sheet.
    fn finish_preview(
        &mut self,
        canvas: &mut Canvas,
        entry: &Entry,
        preview: Preview,
        scroll: f32,
        clip: Rect,
    ) {
        let theme = self.theme;
        canvas.stroke(self.frame.sheet(), theme.slip, theme.edge, 1.0);
        self.clip = clip;
        // Its height is only known now, and the next frame goes back if it has become less.
        let limit = (preview.height - self.frame.sheet().height).max(0.0);
        if preview.scroll > limit {
            self.redraw();
        }
        self.draw_sheet_scrollbar(canvas, scroll, preview.height);

        let back = self.frame.back();
        self.draw_header_button(canvas, back, Icon::Back, "返回\tEsc", Action::Back);
        // In the same order and place as in the list.
        let star = rect(
            self.frame.header().right() - 38.0,
            self.frame.header().y + 3.0,
            32.0,
            32.0,
        );
        self.draw_star(canvas, star, entry.id, entry.favorite);
        let pin = star.offset(-star.width, 0.0);
        self.draw_pin(canvas, pin, entry.id, entry.pinned);
        let id = entry.id;
        let mut buttons = vec![
            (Icon::More, "更多", Action::EntryMenu(id)),
            (Icon::Delete, "删除", Action::Delete(id)),
        ];
        if can_change(entry) {
            buttons.push((Icon::Change, "修改\tCtrl+E", Action::Change(id)));
        }
        let mut start = pin.x;
        for (icon, tip, action) in buttons {
            start -= 32.0;
            let area = rect(start, star.y, star.width, star.height);
            self.draw_icon_button(canvas, "preview", area, icon, tip, action);
        }
        let x = back.right() + self.theme.beside_back();
        let header = self.frame.header();
        let line = rect(x, header.y - 1.0, start - 6.0 - x, 22.0);
        let look = match (&preview.body, Look::of(entry)) {
            // The formatting can say that a text is a table, or the rest of it that it is none.
            (Body::Table(grid), Look::Text(_)) => Look::Table(grid.table().clone()),
            (Body::Text(_) | Body::Short(..), Look::Table(_)) => Look::Text(String::new()),
            (_, look) => look,
        };
        let title = describe(entry, &look);
        canvas.text(&title, Style::Name, line, Align::Start, theme.text);
        self.draw_origin(
            canvas,
            entry,
            rect(x, header.y + 22.0, line.width + 5.0, 16.0),
        );

        let paste = rect(
            self.frame.width - MARGIN - 104.0,
            self.frame.height - MARGIN - BUTTON,
            104.0,
            BUTTON,
        );
        let action = Action::Paste(entry.id);
        self.draw_button(canvas, paste, "粘贴\tEnter", Button::Primary, action);
        let other = match entry.kind {
            Kind::Link => Some(("打开链接", Action::OpenLink(entry.id))),
            _ if has_files(entry) => Some(("打开位置", Action::ShowInFolder(entry.id))),
            // The space belongs to the contrast. Colors have no formatting to speak of.
            _ if matches!(look, Look::Color(..)) => None,
            _ if entry.rich => Some(("粘贴为纯文本", Action::PastePlain(entry.id))),
            _ => None,
        };
        let mut right = paste.x - 10.0;
        if let Some((label, action)) = other {
            let width = canvas.layout(label, Style::LabelMedium, 200.0, 1).width + 32.0;
            let button = rect(paste.x - 8.0 - width, paste.y, width, paste.height);
            self.draw_button(canvas, button, label, Button::Loose, action);
            right = button.x - 10.0;
        }
        let left = MARGIN + PADDING;
        let details = rect(left, paste.y, right - left, paste.height);
        draw_facts(canvas, &preview.details, details, theme.tertiary);
        self.preview = Some(preview);
    }

    /// `written` is how the color was copied, if that is worth knowing.
    fn draw_color(&mut self, canvas: &mut Canvas, color: Color, written: Option<&str>) {
        let theme = self.theme;
        let sheet = self.frame.sheet().inset(AROUND);
        // The values below it always have the same height.
        let swatch = rect(
            sheet.x,
            sheet.y,
            sheet.width,
            sheet.height - 4.0 * VALUE - AROUND,
        );
        canvas.fill(swatch, theme.inner, color);
        canvas.stroke(swatch, theme.inner, theme.outline, 1.0);
        if let Some(written) = written {
            let (white, black) = contrast(color);
            let ink = Color::hex(if white > black { 0xffffff } else { 0x000000 });
            let side = PADDING - AROUND;
            let line = rect(
                swatch.x + side,
                swatch.bottom() - side - 18.0,
                swatch.width - 2.0 * side,
                18.0,
            );
            canvas.text(written, Style::Label, line, Align::Start, ink.alpha(0.86));
        }
        for (index, (name, value)) in notations(color).iter().enumerate() {
            let row = rect(
                swatch.x,
                swatch.bottom() + AROUND + VALUE * index as f32,
                swatch.width,
                VALUE - 1.0,
            );
            let inner = row.inset(PADDING - AROUND);
            let hover = self.hover(canvas, ("value", index), row);
            if index > 0 {
                let line = rect(inner.x, row.y - 1.0, inner.width, 1.0);
                canvas.fill(line, 0.0, theme.divider);
            }
            canvas.fill(row, theme.inner, theme.subtle.fade(hover));
            let label = row.offset(inner.x - row.x, 0.0);
            let color = theme.tertiary.mix(theme.text, hover);
            canvas.text(name, Style::Label, label, Align::Start, color);
            let icon = rect(inner.right() - 16.0, row.y, 16.0, row.height);
            canvas.icon(Icon::Copy, 16.0, icon, theme.icon.mix(theme.lit, hover));
            let space = rect(inner.x, row.y, inner.width - 26.0, row.height);
            canvas.text(value, Style::Body, space, Align::End, theme.text);
            self.on_click(canvas, row, Action::Copy(value.clone()));
        }
    }

    /// The folder that all files are in, above them.
    fn draw_folder(&mut self, canvas: &mut Canvas, folder: &Path, row: Rect) {
        let theme = self.theme;
        // In the columns of the icons and names below it.
        let icon = rect(row.x, row.y, 36.0, row.height);
        canvas.icon(Icon::Folder, 16.0, icon, theme.icon);
        let line = rect(row.x + 48.0, row.y, row.width - 48.0, row.height);
        let path = shorten_path(folder, |text| {
            canvas.layout(text, Style::Label, 5000.0, 1).width <= line.width
        });
        canvas.text(&path, Style::Label, line, Align::Start, theme.secondary);
        let line = rect(row.x, row.bottom() - 1.0, row.width, 1.0);
        canvas.fill(line, 0.0, theme.divider);
    }

    /// `knows_folder` tells that the folder is written somewhere else.
    fn draw_file(&mut self, canvas: &mut Canvas, file: &ListedFile, knows_folder: bool, y: f32) {
        let theme = self.theme;
        let sheet = self.frame.sheet();
        let height = if knows_folder {
            FILE_ROW
        } else {
            FILE_IN_FOLDER
        };
        let icon = rect(sheet.x + PADDING, y + (height - 36.0) / 2.0, 36.0, 36.0);
        self.draw_file_tile(canvas, &[&file.path], icon, !file.exists);
        let mut x = icon.right() + 12.0;
        let right = sheet.right() - PADDING;
        let color = if file.exists {
            theme.text
        } else {
            theme.tertiary
        };
        let name = rect(x, y + 6.0, right - x, 21.0);
        let text = file_name(&file.path);
        canvas.text(&text, Style::Body, name, Align::Start, color);
        let mut below = y + 28.0;
        // Drives are in no folder.
        let folder = file.path.parent().filter(|_| !knows_folder);
        if let Some(folder) = folder {
            let line = rect(x, below, right - x, 16.0);
            let folder = shorten_path(folder, |text| {
                canvas.layout(text, Style::Caption, 5000.0, 1).width <= line.width
            });
            canvas.text(&folder, Style::Caption, line, Align::Start, theme.tertiary);
            below += 18.0;
        }
        if !file.exists {
            let mark = rect(x, below, 100.0, 16.0);
            x += canvas.text("已失效", Style::Caption, mark, Align::Start, theme.danger) + 9.0;
        }
        let line = rect(x, below, right - x, 16.0);
        draw_facts(canvas, &file.facts, line, theme.tertiary);
    }

    /// The scrollbar in `area` for a table that is `beyond` wider than that.
    fn draw_across(&mut self, canvas: &mut Canvas, area: Rect, across: f32, beyond: f32) {
        if beyond < 1.0 {
            return;
        }
        let track = rect(area.x + 6.0, area.y, area.width - 12.0, area.height);
        let length = (track.width * area.width / (area.width + beyond)).max(32.0);
        let room = (track.width - length).max(1.0);
        if self.interactive {
            self.scroll_ratio_across = beyond / room;
        }
        let x = track.x + room * (across / beyond).clamp(0.0, 1.0);
        let dragging = matches!(self.drag, Some(Drag::Across(..)));
        let near = self.is_over(canvas, track) || dragging;
        let grow = self.motion.toggle("across", near, FAST);
        let height = 2.5 + 1.5 * grow;
        let thumb = rect(x, track.bottom() - 2.0 - height, length, height);
        canvas.fill(
            thumb,
            height / 2.0,
            self.theme.text.alpha(0.24 + 0.2 * grow),
        );
        self.on_click(canvas, track, Action::Nothing);
        self.on_click(
            canvas,
            rect(x, track.y, length, track.height),
            Action::Across,
        );
    }

    /// The scrollbar of a page whose sheet has content of this height. It is beside the sheet.
    pub fn draw_sheet_scrollbar(&mut self, canvas: &mut Canvas, scroll: f32, height: f32) {
        let sheet = self.frame.sheet();
        let beside = rect(0.0, sheet.y, self.frame.width, sheet.height);
        self.draw_scrollbar(canvas, beside, scroll, height);
    }
}

/// Small pictures keep nearly all of their corners.
pub fn picture_radius(size: [f32; 2], most: f32) -> f32 {
    (size[0].min(size[1]) * 0.1).min(most)
}

/// Facts with a dot between them, as in the list.
fn describe(entry: &Entry, look: &Look) -> String {
    let name = match look {
        Look::Text(_) if entry.rich => "富文本",
        Look::Text(_) => "文本",
        Look::Code(_) => "代码",
        Look::Table(_) => "表格",
        Look::Color(..) => "颜色",
        Look::Link(..) => "链接",
        Look::Image if entry.height > entry.width * 2 => "长图",
        Look::Image => "图片",
        Look::Images => return format!("{} 张图片", entry.length),
        Look::File => "文件",
        Look::Files => return format!("{} 个文件", entry.length),
    };
    name.to_owned()
}

fn draw_facts(canvas: &mut Canvas, facts: &str, mut line: Rect, color: Color) {
    for (index, fact) in facts.split(" · ").enumerate() {
        let before = if index > 0 { 16.0 } else { 0.0 };
        if line.width < before + 24.0 {
            return;
        }
        if index > 0 {
            draw_dot(canvas, line.x + 7.0, line.y + line.height / 2.0, color);
            line = rect(line.x + before, line.y, line.width - before, line.height);
        }
        let width = canvas.text(fact, Style::Caption, line, Align::Start, color);
        line = rect(line.x + width, line.y, line.width - width, line.height);
    }
}

/// A folder without its middle parts if all of it does not fit. The last ones tell folders apart.
pub fn shorten_path(path: &Path, mut fits: impl FnMut(&str) -> bool) -> String {
    let whole = path.display().to_string();
    // The name of another computer begins with two of them.
    let start = whole.len() - whole.trim_start_matches('\\').len();
    let mut parts = whole[start..].split('\\').filter(|part| !part.is_empty());
    let first = &whole[..start + parts.next().map_or(0, str::len)];
    let parts: Vec<&str> = parts.collect();
    if parts.is_empty() || fits(&whole) {
        return whole;
    }
    let shorter = |count: usize| {
        let last = parts[parts.len() - count..].join("\\");
        // Fonts for Chinese have the ellipsis in the middle of the line.
        format!("{first}\\...\\{last}")
    };
    let count = (1..parts.len()).rev().find(|count| fits(&shorter(*count)));
    shorter(count.unwrap_or(1))
}

/// Hue in degrees, saturation and lightness in percent.
fn hsl(color: Color) -> (f32, f32, f32) {
    let (r, g, b) = (color.r, color.g, color.b);
    let (max, min) = (r.max(g).max(b), r.min(g).min(b));
    let (lightness, range) = ((max + min) / 2.0, max - min);
    if range == 0.0 {
        return (0.0, 0.0, lightness * 100.0);
    }
    let hue = if max == r {
        ((g - b) / range).rem_euclid(6.0)
    } else if max == g {
        (b - r) / range + 2.0
    } else {
        (r - g) / range + 4.0
    };
    let saturation = range / (1.0 - (2.0 * lightness - 1.0).abs());
    (hue * 60.0, saturation * 100.0, lightness * 100.0)
}

/// Brightness, chroma and hue in the way that matches how they are seen. The numbers come from
/// <https://bottosson.github.io/posts/oklab/>.
fn oklch(color: Color) -> (f32, f32, f32) {
    let [r, g, b] = [color.r, color.g, color.b].map(|value| {
        if value <= 0.04045 {
            value / 12.92
        } else {
            ((value + 0.055) / 1.055).powf(2.4)
        }
    });
    let l = (0.412_221_46 * r + 0.536_332_55 * g + 0.051_445_995 * b).cbrt();
    let m = (0.211_903_5 * r + 0.680_699_5 * g + 0.107_396_96 * b).cbrt();
    let s = (0.088_302_46 * r + 0.281_718_85 * g + 0.629_978_7 * b).cbrt();
    let brightness = 0.210_454_26 * l + 0.793_617_8 * m - 0.004_072_047 * s;
    let green_red = 1.977_998_5 * l - 2.428_592_2 * m + 0.450_593_7 * s;
    let blue_yellow = 0.025_904_037 * l + 0.782_771_77 * m - 0.808_675_77 * s;
    let chroma = green_red.hypot(blue_yellow);
    // Greys have no hue, only rounding errors that look like one.
    let hue = if chroma < 0.001 {
        0.0
    } else {
        blue_yellow.atan2(green_red).to_degrees().rem_euclid(360.0)
    };
    (brightness, chroma, hue)
}

/// How well white and black texts can be read on a color, by the measure of the WCAG.
fn contrast(color: Color) -> (f32, f32) {
    let linear = |value: f32| match value {
        ..=0.04045 => value / 12.92,
        _ => ((value + 0.055) / 1.055).powf(2.4),
    };
    let light = 0.2126 * linear(color.r) + 0.7152 * linear(color.g) + 0.0722 * linear(color.b);
    (1.05 / (light + 0.05), (light + 0.05) / 0.05)
}

fn describe_contrast(color: Color) -> String {
    let (white, black) = contrast(color);
    format!("对比度 白字 {white:.1} · 黑字 {black:.1}")
}

/// The names and values with which a color can be written.
fn notations(color: Color) -> [(&'static str, String); 4] {
    let [r, g, b] = [color.r, color.g, color.b].map(|value| (value * 255.0).round() as u8);
    let (hue, saturation, lightness) = hsl(color);
    let (brightness, chroma, angle) = oklch(color);
    [
        ("HEX", format!("#{r:02X}{g:02X}{b:02X}")),
        ("RGB", format!("{r}, {g}, {b}")),
        (
            "HSL",
            format!("{hue:.0}°, {saturation:.0}%, {lightness:.0}%"),
        ),
        (
            "OKLCH",
            format!("{:.1}% {chroma:.3} {angle:.0}°", brightness * 100.0),
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_time_gets_shorter_only_if_that_helps() {
        let takes_day = |tags, space| takes_day((127.0, 92.0), tags, space);
        assert!(!takes_day(47.0, 174.0) && takes_day(47.0, 173.0));
        assert!(takes_day(47.0, 139.0) && !takes_day(47.0, 138.0));
        assert!(!takes_day(0.0, 127.0) && takes_day(0.0, 126.0));
    }
    use crate::clipboard::Content;
    use crate::win::test_dir;

    #[test]
    fn a_table_with_much_formatting_is_one_from_the_first_frame() {
        let mut store = Store::open(&test_dir("preview-table")).unwrap();
        let style = "x".repeat(400);
        // The preview ends at another place within a row each time.
        for length in 1..12 {
            let name = "名".repeat(length);
            let rows = (0..500).map(|row| format!("{name}{row}\t{row}\r\n"));
            let cells =
                (0..500).map(|row| format!("<tr class=\"{style}\"><td>{name}{row}<td>{row}</tr>"));
            let html = format!("<body><table>{}</table></body>", cells.collect::<String>());
            let content = Content {
                text: Some(rows.collect()),
                html: Some(html.into_bytes()),
                ..Default::default()
            };
            let entry = content.into_entry(store.key()).unwrap().unwrap();
            let limit = crate::settings::Settings::default().limit();
            store.add(&entry, None, length as i64, limit).unwrap();
            let entry = store.entries().unwrap().remove(0);
            // Before the loader has read all of it.
            let preview = Preview::load(&store, &entry, false).unwrap();
            assert!(preview.is_waiting && preview.shown_table().is_some());
            assert!(preview.details.ends_with(" 个字符 · 只显示开头"));
        }
    }

    #[test]
    fn colors_tell_how_well_texts_can_be_read_on_them() {
        assert_eq!(
            describe_contrast(Color::hex(0xffffff)),
            "对比度 白字 1.0 · 黑字 21.0"
        );
        assert_eq!(
            describe_contrast(Color::hex(0x6e9bd8)),
            "对比度 白字 2.9 · 黑字 7.3"
        );
    }

    #[test]
    fn colors_are_described() {
        let describe = |value| {
            let (hue, saturation, lightness) = hsl(Color::hex(value));
            format!("{hue:.0} {saturation:.0} {lightness:.0}")
        };
        assert_eq!(describe(0xff0000), "0 100 50");
        assert_eq!(describe(0x4f6bed), "229 81 62");
        assert_eq!(describe(0x808080), "0 0 50");
    }

    #[test]
    fn colors_are_described_as_they_are_seen() {
        let describe = |value| {
            let (brightness, chroma, hue) = oklch(Color::hex(value));
            format!("{:.1} {chroma:.3} {hue:.0}", brightness * 100.0)
        };
        assert_eq!(describe(0xff0000), "62.8 0.258 29");
        assert_eq!(describe(0x0000ff), "45.2 0.313 264");
        assert_eq!(describe(0xffffff), "100.0 0.000 0");
        assert_eq!(describe(0x000000), "0.0 0.000 0");
    }

    #[test]
    fn long_folders_keep_their_ends() {
        let shorten = |path: &str, most: usize| {
            shorten_path(Path::new(path), |text| text.chars().count() <= most)
        };
        let path = r"C:\Users\me\Documents\2026\合同";
        assert_eq!(shorten(path, 40), path);
        assert_eq!(shorten(path, 26), r"C:\...\Documents\2026\合同");
        assert_eq!(shorten(path, 15), r"C:\...\2026\合同");
        assert_eq!(shorten(path, 3), r"C:\...\合同");
        assert_eq!(shorten(r"\\server\share\a\b", 14), r"\\server\...\b");
        assert_eq!(shorten(r"C:\", 1), r"C:\");
        assert_eq!(shorten("", 1), "");
    }

    #[test]
    fn sizes_are_short() {
        assert_eq!(format_size(12), "12 B");
        assert_eq!(format_size(2048), "2 KB");
        assert_eq!(format_size(5 << 20), "5.0 MB");
        assert_eq!(format_size(3 << 29), "1.50 GB");
    }
}
