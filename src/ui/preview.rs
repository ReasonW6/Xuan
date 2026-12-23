//! The page that shows one entry completely.

use std::path::{Path, PathBuf};

use super::app::{Action, App, Focus};
use super::canvas::{Align, Bitmap, Canvas, Color, Layout, Rect, Style, rect};
use super::edit::can_change;
use super::html::{self, Document, MAX_LENGTH};
use super::icons::Icon;
use super::list::{describe_time, file_name, local_time};
use super::look::{Look, has_files, is_code};
use super::motion::SMOOTH;
use super::widgets::Button;
use crate::clipboard::exists;
use crate::image;
use crate::store::{Entry, Format, Kind, Store};
use crate::win::{Result, now_ms};

const RADIUS: f32 = 12.0;
const PADDING: f32 = 18.0;
const FILE_ROW: f32 = 52.0;
/// Direct2D draws nothing larger.
const MAX_PICTURE: f32 = 16_000.0;

enum Body {
    Text(Document, Option<Layout>),
    Code(String, Option<Layout>),
    Color(Color),
    /// The picture as a file, its size, and decoded for the size of the panel.
    Image(Vec<u8>, (u32, u32), Option<Bitmap>),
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
        // Pictures that are too large for the history are read from their file.
        if entry.kind == Kind::Files
            && Look::of(entry) == Look::Image
            && let Ok(file) = std::fs::read(&entry.preview)
            && let Ok(size) = image::size_of_file(&file)
        {
            let (body, details) = Self::image(file, size);
            return Ok(Self::new(entry.id, body, details));
        }
        let (body, details) = match entry.kind {
            Kind::Text | Kind::Link => {
                let plain = payload(Format::Text)?.map(text).unwrap_or_default();
                let rich = payload(Format::Html)?.map(|data| html::parse(&data));
                if let Look::Color(color, _) = Look::of(entry) {
                    return Ok(Self::new(entry.id, Body::Color(color), "颜色".to_owned()));
                }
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
                // Editors copy code as HTML too, but the original keeps its indentation.
                if entry.kind == Kind::Text && is_code(&plain) {
                    let code = plain.chars().take(MAX_LENGTH).collect();
                    (Body::Code(code, None), details)
                } else {
                    (Body::Text(document, None), details)
                }
            }
            Kind::Image => {
                let file = store.picture(entry.id)?.unwrap_or_default();
                Self::image(file, (entry.width, entry.height))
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
        Ok(Self::new(entry.id, body, details))
    }

    fn image(file: Vec<u8>, size: (u32, u32)) -> (Body, String) {
        let details = format!("{}×{}，{}", size.0, size.1, format_size(file.len() as i64));
        (Body::Image(file, size, None), details)
    }

    fn new(entry: i64, body: Body, details: String) -> Self {
        Self {
            entry,
            scroll: 0.0,
            height: 0.0,
            body,
            details,
        }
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
            self.set_focus(Some(Focus::Search));
            return;
        };

        let limit = (preview.height - self.frame.sheet().height).max(0.0);
        preview.scroll = preview.scroll.clamp(0.0, limit);
        let scroll = self
            .motion
            .approach(("preview", entry.id), 0.0, preview.scroll, SMOOTH);
        let clip = self.clip;
        self.clip = clip.intersect(&self.frame.sheet());
        canvas.fill(self.frame.sheet(), RADIUS, theme.sheet);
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
            self.frame.sheet().y + PADDING - 2.0 - scroll,
        );
        match &mut preview.body {
            Body::Text(document, layout) => {
                let layout = layout.get_or_insert_with(|| {
                    let is_short = document.runs.is_empty() && entry.length < 120;
                    let style = if is_short { Style::Large } else { Style::Body };
                    let layout = canvas.document(&document.text, style, width);
                    canvas.format(&layout, &document.runs);
                    layout
                });
                layout.fit(width);
                preview.height = layout.height + 2.0 * PADDING;
                let color = if entry.kind == Kind::Link {
                    theme.accent
                } else {
                    theme.text
                };
                canvas.clip(visible, |canvas| canvas.draw_layout(layout, x, y, color));
            }
            Body::Code(code, layout) => {
                let layout = layout.get_or_insert_with(|| canvas.code_document(code, width));
                layout.fit(width);
                preview.height = layout.height + 2.0 * PADDING;
                canvas.clip(visible, |canvas| {
                    canvas.draw_layout(layout, x, y, theme.text)
                });
            }
            Body::Color(color) => {
                preview.height = 0.0;
                self.draw_color(canvas, *color);
            }
            Body::Image(file, size, picture) => {
                let size = self.picture_size(*size, 1.0);
                let height = size[1] + 28.0;
                let pixels = size.map(|length| (length * self.scale).round() as u32);
                // Decoding takes too long for every step while the panel changes its size.
                let fits = picture.as_ref().is_some_and(|picture| {
                    let size = unsafe { picture.GetPixelSize() };
                    [size.width, size.height] == pixels || self.drag.is_some()
                });
                if !fits && !file.is_empty() {
                    let all = (0, 0, pixels[0], pixels[1]);
                    let bitmap = image::resize(file, (pixels[0], pixels[1]), all)
                        .and_then(|pixels| canvas.create_bitmap(&pixels));
                    *picture = bitmap.ok();
                    if picture.is_none() {
                        // It would fail again with every frame.
                        file.clear();
                    }
                }
                preview.height = height;
                let snap = |value: f32| (value * self.scale).round() / self.scale;
                let area = rect(
                    snap(self.frame.sheet().x + (self.frame.sheet().width - size[0]) / 2.0),
                    snap(
                        self.frame.sheet().y
                            + ((self.frame.sheet().height - size[1]) / 2.0).max(14.0)
                            - scroll,
                    ),
                    size[0],
                    size[1],
                );
                let Some(bitmap) = picture else {
                    canvas.icon(Icon::Image, 40.0, self.frame.sheet(), theme.icon);
                    self.finish_preview(canvas, &entry, preview, scroll, clip);
                    return;
                };
                canvas.clip(visible, |canvas| canvas.bitmap(bitmap, area, 5.0));
            }
            Body::Files(files) => {
                preview.height = FILE_ROW * files.len() as f32 + 16.0;
                canvas.clip(visible, |canvas| {
                    for (index, (path, exists)) in files.iter().enumerate() {
                        let y = self.frame.sheet().y + 8.0 + FILE_ROW * index as f32 - scroll;
                        if y > self.frame.sheet().y - FILE_ROW && y < self.frame.sheet().bottom() {
                            self.draw_file(canvas, path, *exists, y);
                        }
                    }
                });
            }
        }
        self.finish_preview(canvas, &entry, preview, scroll, clip);
    }

    /// Size of a picture on the sheet. It is enlarged up to `largest` times.
    pub fn picture_size(&self, (width, height): (u32, u32), largest: f32) -> [f32; 2] {
        let space = (
            self.frame.sheet().width - 28.0,
            self.frame.sheet().height - 28.0,
        );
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
        [width * factor, height * factor].map(|length| length.max(1.0))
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
        canvas.stroke(self.frame.sheet(), RADIUS, theme.outline.fade(0.7), 1.0);
        let track = rect(
            self.frame.sheet().x,
            self.frame.sheet().y + 8.0,
            self.frame.sheet().width - 1.0,
            self.frame.sheet().height - 14.0,
        );
        let height = preview.height * track.height / self.frame.sheet().height;
        self.draw_scrollbar(
            canvas,
            track,
            scroll * track.height / self.frame.sheet().height,
            height,
        );
        self.clip = clip;

        let back = rect(
            self.frame.header().x - 6.0,
            self.frame.header().y,
            40.0,
            40.0,
        );
        self.draw_header_button(canvas, back, Icon::Back, "返回", Action::Back);
        // In the same order and place as in the list.
        let star = rect(
            self.frame.header().right() - 34.0,
            self.frame.header().y + 4.0,
            32.0,
            32.0,
        );
        self.draw_star(canvas, star, entry.id, entry.favorite);
        let id = entry.id;
        let mut buttons = vec![
            (Icon::More, "更多", Action::EntryMenu(id)),
            (Icon::Delete, "删除", Action::Delete(id)),
        ];
        if can_change(entry) {
            buttons.push((Icon::Change, "修改", Action::Change(id)));
        }
        let mut start = star.x;
        for (icon, tip, action) in buttons {
            start -= 34.0;
            let area = rect(start, star.y, star.width, star.height);
            self.draw_icon_button(canvas, "preview", area, icon, tip, action);
        }
        let source = entry.source.and_then(|id| self.sources.get(&id));
        let title = source.map_or_else(|| "预览".to_owned(), |source| source.name.clone());
        let mut x = back.right() + 6.0;
        if let Some(icon) = entry.source.and_then(|id| self.source_icon(canvas, id)) {
            canvas.bitmap(&icon, rect(x, self.frame.header().y + 8.0, 24.0, 24.0), 0.0);
            x += 34.0;
        }
        let space = start - 6.0 - x;
        canvas.text(
            &title,
            Style::Medium,
            rect(x, self.frame.header().y + 1.0, space, 21.0),
            Align::Start,
            theme.text,
        );
        let time = describe_time(local_time(entry.time), local_time(now_ms()));
        canvas.text(
            &time,
            Style::Caption,
            rect(x, self.frame.header().y + 22.0, space, 16.0),
            Align::Start,
            theme.tertiary,
        );

        let paste = rect(
            self.frame.width - 14.0 - 92.0,
            self.frame.height - 50.0,
            92.0,
            38.0,
        );
        let action = Action::Paste(entry.id);
        self.draw_button(canvas, paste, "粘贴", Button::Primary, action);
        let other = match entry.kind {
            Kind::Link => Some(("打开链接", Action::OpenLink(entry.id))),
            _ if has_files(entry) => Some(("打开位置", Action::ShowInFolder(entry.id))),
            _ if entry.rich => Some(("纯文本粘贴", Action::PastePlain(entry.id))),
            _ => None,
        };
        let mut right = paste.x - 10.0;
        if let Some((label, action)) = other {
            let width = canvas.layout(label, Style::LabelMedium, 200.0, 1).width + 32.0;
            let button = rect(paste.x - 8.0 - width, paste.y, width, paste.height);
            self.draw_button(canvas, button, label, Button::Plain, action);
            right = button.x - 10.0;
        }
        let details = rect(22.0, paste.y, right - 22.0, paste.height);
        canvas.text(
            &preview.details,
            Style::Caption,
            details,
            Align::Start,
            theme.tertiary,
        );
        self.preview = Some(preview);
    }

    fn draw_color(&mut self, canvas: &mut Canvas, color: Color) {
        let theme = self.theme;
        // The values below it always have the same height.
        let height = self.frame.sheet().height - 206.0;
        let swatch = rect(
            self.frame.sheet().x + 14.0,
            self.frame.sheet().y + 14.0,
            self.frame.sheet().width - 28.0,
            height,
        );
        canvas.fill(swatch, 7.0, color);
        canvas.stroke(swatch, 7.0, theme.outline, 1.0);
        let [r, g, b] = [color.r, color.g, color.b].map(|value| (value * 255.0).round() as u8);
        let (hue, saturation, lightness) = hsl(color);
        let values = [
            ("HEX", format!("#{r:02X}{g:02X}{b:02X}")),
            ("RGB", format!("{r}, {g}, {b}")),
            (
                "HSL",
                format!("{hue:.0}°, {saturation:.0}%, {lightness:.0}%"),
            ),
        ];
        for (index, (name, value)) in values.iter().enumerate() {
            let row = rect(
                swatch.x + 6.0,
                swatch.bottom() + 22.0 + 44.0 * index as f32,
                swatch.width - 12.0,
                32.0,
            );
            canvas.text(name, Style::Label, row, Align::Start, theme.tertiary);
            canvas.text(value, Style::Medium, row, Align::End, theme.text);
            if index > 0 {
                let line = rect(row.x, row.y - 6.0, row.width, 1.0);
                canvas.fill(line, 0.0, theme.divider);
            }
        }
    }

    fn draw_file(&mut self, canvas: &mut Canvas, path: &Path, exists: bool, y: f32) {
        let theme = self.theme;
        let icon = rect(self.frame.sheet().x + 14.0, y + 8.0, 36.0, 36.0);
        let opacity = canvas.opacity;
        canvas.opacity *= if exists { 1.0 } else { 0.45 };
        self.draw_file_icon(canvas, path, icon);
        canvas.opacity = opacity;
        let folder = path
            .parent()
            .map_or(String::new(), |folder| folder.display().to_string());
        let mut x = icon.right() + 12.0;
        let right = self.frame.sheet().right() - 18.0;
        let color = if exists { theme.text } else { theme.tertiary };
        let name = rect(x, y + 6.0, right - x, 21.0);
        canvas.text(&file_name(path), Style::Body, name, Align::Start, color);
        if !exists {
            let mark = rect(x, y + 28.0, 100.0, 16.0);
            x += canvas.text("已失效", Style::Caption, mark, Align::Start, theme.danger) + 9.0;
        }
        let line = rect(x, y + 28.0, right - x, 16.0);
        canvas.text(&folder, Style::Caption, line, Align::Start, theme.tertiary);
    }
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

#[cfg(test)]
mod tests {
    use super::*;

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
    fn sizes_are_short() {
        assert_eq!(format_size(12), "12 B");
        assert_eq!(format_size(2048), "2 KB");
        assert_eq!(format_size(5 << 20), "5.0 MB");
        assert_eq!(format_size(3 << 29), "1.50 GB");
    }
}
