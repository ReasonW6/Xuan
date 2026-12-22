//! The page that shows one entry completely.

use std::path::{Path, PathBuf};

use super::app::{Action, App};
use super::canvas::{Align, Bitmap, Canvas, Layout, Style, rect};
use super::html::{self, Document, MAX_LENGTH};
use super::motion::SMOOTH;
use super::{HEIGHT, WIDTH};
use crate::clipboard::exists;
use crate::image;
use crate::store::{Entry, Format, Kind, Store};
use crate::win::Result;

const MARGIN: f32 = 16.0;
const HEADER: f32 = 56.0;
const FILE_ROW: f32 = 44.0;

enum Body {
    Text(Document, Option<Layout>),
    /// The picture as a file until the canvas is there to decode it for.
    Image(Vec<u8>, Option<Bitmap>),
    Files(Vec<(PathBuf, bool)>),
}

pub struct Preview {
    pub entry: i64,
    pub scroll: f32,
    pub height: f32,
    body: Body,
    details: String,
}

impl Preview {
    pub fn load(store: &Store, entry: &Entry) -> Result<Self> {
        let payload = |format| store.payload(entry.id, format);
        let text = |data: Vec<u8>| String::from_utf8_lossy(&data).into_owned();
        let (body, details) = match entry.kind {
            Kind::Text | Kind::Link => {
                let plain = payload(Format::Text)?.map(text).unwrap_or_default();
                let rich = payload(Format::Html)?.map(|data| html::parse(&data));
                // Some programs provide HTML that contains nothing readable.
                let document = rich.filter(|document| !document.text.trim().is_empty());
                let document = document.unwrap_or_else(|| Document {
                    text: plain.chars().take(MAX_LENGTH).collect(),
                    runs: Vec::new(),
                });
                let mut details = format!("{} 个字符", entry.length);
                if entry.length > MAX_LENGTH {
                    details += "，只显示开头";
                }
                (Body::Text(document, None), details)
            }
            Kind::Image => {
                let file = payload(Format::Png)?.unwrap_or_default();
                let size = format_size(file.len() as i64);
                (
                    Body::Image(file, None),
                    format!("{} × {} · {size}", entry.width, entry.height),
                )
            }
            Kind::Files => {
                let list = payload(Format::Files)?.map(text).unwrap_or_default();
                let files: Vec<_> = list
                    .lines()
                    .map(|line| (PathBuf::from(line), exists(Path::new(line))))
                    .collect();
                let missing = files.iter().filter(|(_, exists)| !exists).count();
                let mut details = format!("{} 个文件", files.len());
                if missing > 0 {
                    details += &format!("，{missing} 个已失效");
                }
                (Body::Files(files), details)
            }
        };
        Ok(Self {
            entry: entry.id,
            scroll: 0.0,
            height: 0.0,
            body,
            details,
        })
    }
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
            return;
        };

        let area = rect(0.0, HEADER, WIDTH, HEIGHT - HEADER);
        let limit = (preview.height - area.height).max(0.0);
        preview.scroll = preview.scroll.clamp(0.0, limit);
        let scroll = self
            .motion
            .approach(("preview", entry.id), 0.0, preview.scroll, SMOOTH);
        let width = WIDTH - 2.0 * MARGIN;
        let clip = self.clip;
        self.clip = clip.intersect(&area);
        canvas.clip(area, |canvas| match &mut preview.body {
            Body::Text(document, layout) => {
                let layout = layout.get_or_insert_with(|| {
                    let layout = canvas.document(&document.text, width);
                    canvas.format(&layout, &document.runs, theme.accent);
                    layout
                });
                preview.height = layout.height + 24.0;
                canvas.draw_layout(layout, MARGIN, area.y + 4.0 - scroll, theme.text);
            }
            Body::Image(file, bitmap) => {
                if bitmap.is_none() && !file.is_empty() {
                    let decoded = image::decode_premultiplied(&std::mem::take(file))
                        .and_then(|pixels| canvas.create_bitmap(&pixels));
                    *bitmap = decoded.ok();
                }
                let (w, h) = (
                    entry.width as f32 / self.scale,
                    entry.height as f32 / self.scale,
                );
                let shrink = (width / w).min((area.height - MARGIN) / h);
                // Long screenshots stay readable and scroll instead of shrinking to a strip.
                let shrink = if h > 3.0 * w {
                    (width / w).min(1.0)
                } else {
                    shrink.min(1.0)
                };
                let (w, h) = (w * shrink, h * shrink);
                preview.height = h + MARGIN;
                let y = ((area.height - MARGIN - h) / 2.0).max(0.0);
                let picture = rect((WIDTH - w) / 2.0, area.y + y - scroll, w, h);
                match bitmap {
                    Some(bitmap) => canvas.bitmap(bitmap, picture, 6.0),
                    None => canvas.icon('\u{e8b9}', Style::LargeIcon, picture, theme.tertiary),
                }
                canvas.stroke(picture, 6.0, theme.control_edge, 1.0);
            }
            Body::Files(files) => {
                preview.height = FILE_ROW * files.len() as f32 + MARGIN;
                for (index, (path, exists)) in files.iter().enumerate() {
                    let y = area.y + FILE_ROW * index as f32 - scroll;
                    if y < area.y - FILE_ROW || y > area.bottom() {
                        continue;
                    }
                    self.draw_file(canvas, path, *exists, y);
                }
            }
        });
        self.draw_scrollbar(canvas, area, scroll, preview.height);
        self.clip = clip;

        let back = rect(8.0, 10.0, 36.0, 36.0);
        self.draw_icon_button(canvas, back, '\u{e72b}', Style::Icon, Action::Back);
        let more = rect(WIDTH - 44.0, 10.0, 36.0, 36.0);
        self.draw_icon_button(
            canvas,
            more,
            '\u{e712}',
            Style::Icon,
            Action::EntryMenu(entry.id),
        );
        let paste = rect(WIDTH - 112.0, 12.0, 62.0, 32.0);
        self.draw_button(canvas, paste, "粘贴", true, Action::Paste(entry.id));
        let source = entry.source.and_then(|id| self.sources.get(&id));
        let title = source.map_or_else(|| "预览".to_owned(), |source| source.name.clone());
        let title_area = rect(52.0, 9.0, WIDTH - 172.0, 20.0);
        canvas.text(&title, Style::Strong, title_area, Align::Start, theme.text);
        let details_area = rect(52.0, 29.0, WIDTH - 172.0, 16.0);
        canvas.text(
            &preview.details,
            Style::Caption,
            details_area,
            Align::Start,
            theme.tertiary,
        );
        self.preview = Some(preview);
    }

    fn draw_file(&mut self, canvas: &mut Canvas, path: &Path, exists: bool, y: f32) {
        let theme = self.theme;
        let icon = rect(MARGIN, y + 6.0, 32.0, 32.0);
        let opacity = canvas.opacity;
        canvas.opacity *= if exists { 1.0 } else { 0.45 };
        match self.file_icon(canvas, path) {
            Some(bitmap) => canvas.bitmap(&bitmap, icon, 3.0),
            None => canvas.icon('\u{e8a5}', Style::Icon, icon, theme.tertiary),
        }
        let name = path
            .file_name()
            .map_or(path.as_os_str(), |name| name)
            .to_string_lossy();
        let folder = path
            .parent()
            .map_or(String::new(), |folder| folder.display().to_string());
        let x = MARGIN + 42.0;
        let width = WIDTH - x - MARGIN;
        canvas.text(
            &name,
            Style::Body,
            rect(x, y + 4.0, width, 20.0),
            Align::Start,
            theme.text,
        );
        let folder = if exists {
            folder
        } else {
            format!("已失效 · {folder}")
        };
        canvas.text(
            &folder,
            Style::Caption,
            rect(x, y + 24.0, width, 16.0),
            Align::Start,
            theme.tertiary,
        );
        canvas.opacity = opacity;
    }
}

#[cfg(test)]
mod tests {
    use super::format_size;

    #[test]
    fn sizes_are_short() {
        assert_eq!(format_size(12), "12 B");
        assert_eq!(format_size(2048), "2 KB");
        assert_eq!(format_size(5 << 20), "5.0 MB");
        assert_eq!(format_size(3 << 29), "1.50 GB");
    }
}
