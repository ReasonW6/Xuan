//! The list page: search, filters and the entries of the history.

use std::path::{Path, PathBuf};

use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
use windows::Win32::UI::Input::KeyboardAndMouse::VK_CONTROL;

use super::app::{Action, App, Filter, Focus, is_down};
use super::canvas::{Align, Bitmap, Canvas, Color, Edge, Rect, Style, rect};
use super::edit::can_change;
use super::icons::Icon;
use super::loader::{Original, Request};
use super::look::{CODE_LINES, Look};
use super::motion::{FAST, GENTLE, SMOOTH};
use super::widgets::Tab;
use crate::store::{Entry, Kind};
use crate::win::now_ms;

/// Space between the panel and the surface of the selected entry.
const EDGE: f32 = 8.0;
const PADDING: f32 = 11.0;
const LEFT: f32 = 22.0;
const RADIUS: f32 = 11.0;
/// How round pictures, tiles and code are.
const INNER: f32 = 7.0;
const GAP: f32 = 2.0;
/// Source and time below the content.
const DETAILS: f32 = 16.0;
const TILE: f32 = 38.0;
/// Height of pictures compared to the width of the list, and how high they get at most.
const PICTURE: f32 = 132.0 / 336.0;
const MAX_PICTURE: f32 = 320.0;
/// Several pictures of one entry stand side by side.
const MOST_PICTURES: usize = 4;
const BETWEEN_PICTURES: f32 = 4.0;
const MAX_STRIP: f32 = 120.0;
/// Distance between the buttons to the right of the details.
const BUTTON: f32 = 26.0;

/// A picture as it is drawn in the list.
#[derive(Default)]
pub struct ListPicture {
    /// `None` if it cannot be shown.
    bitmap: Option<Bitmap>,
    /// The ticket under which the loader makes a better one.
    awaits: Option<u64>,
}

/// Where an entry is in the list.
pub struct Row {
    pub top: f32,
    bottom: f32,
}

/// How a picture is shown in the list: the size to scale it to and the part to keep, in device
/// pixels, and whether it is smaller than its frame.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Framing {
    height: f32,
    size: (u32, u32),
    area: (u32, u32, u32, u32),
    floating: bool,
}

impl Framing {
    /// `space` is the width of the list.
    fn new(entry: &Entry, space: f32, scale: f32) -> Self {
        let highest = (space * PICTURE).min(MAX_PICTURE);
        if entry.width == 0 {
            // The picture is still being read. Most screenshots get this height.
            return Self {
                height: highest,
                size: (1, 1),
                area: (0, 0, 1, 1),
                floating: true,
            };
        }
        let (width, height) = (
            entry.width.max(1) as f32 / scale,
            entry.height.max(1) as f32 / scale,
        );
        let ratio = width / height;
        let is_long = ratio < 0.45;
        let fills = width >= space * 0.8 && (is_long || ratio > 1.45) && ratio < 6.0;
        let (frame, factor, visible) = if fills {
            let frame = (space / ratio).min(highest);
            (frame, space / width, (space, frame))
        } else {
            let space = (space - 20.0, highest - 20.0);
            let factor = if is_long {
                (space.0 / width).min(1.0)
            } else {
                (space.0 / width).min(space.1 / height).min(1.0)
            };
            let visible = (width * factor, (height * factor).min(space.1));
            ((visible.1 + 20.0).max(60.0), factor, visible)
        };
        let pixels = |length: f32| ((length * scale).round() as u32).max(1);
        let size = (pixels(width * factor), pixels(height * factor));
        let part = (pixels(visible.0).min(size.0), pixels(visible.1).min(size.1));
        // Long pictures begin at the top, others show their middle.
        let top = if is_long { 0 } else { (size.1 - part.1) / 2 };
        Self {
            height: frame,
            size,
            area: ((size.0 - part.0) / 2, top, part.0, part.1),
            floating: !fills,
        }
    }
}

impl App {
    fn text_width(&self) -> f32 {
        self.frame.width - 2.0 * LEFT
    }

    /// Pictures that Windows cannot read are shown like other files.
    fn look(&self, entry: &Entry) -> Look {
        match Look::of(entry) {
            Look::Image if entry.kind == Kind::Files && self.unreadable.contains(&entry.id) => {
                Look::File
            }
            look => look,
        }
    }

    /// Height of pictures that stand side by side.
    fn strip_height(&self) -> f32 {
        let gaps = BETWEEN_PICTURES * (MOST_PICTURES - 1) as f32;
        ((self.text_width() - gaps) / MOST_PICTURES as f32).min(MAX_STRIP)
    }

    fn content_height(&self, canvas: &mut Canvas, entry: &Entry) -> f32 {
        match self.look(entry) {
            Look::Text(text) => {
                let lines = canvas.layout(&text, Style::Body, self.text_width(), 2);
                lines.height + 5.0 + DETAILS
            }
            Look::Code(code) => {
                let lines = code.lines().count().min(CODE_LINES) as f32;
                lines * Style::Code.line_height() + 18.0 + 8.0 + DETAILS
            }
            Look::Image => {
                Framing::new(entry, self.text_width(), self.scale).height + 8.0 + DETAILS
            }
            Look::Images => self.strip_height() + 8.0 + DETAILS,
            Look::Color(..) | Look::Link(..) | Look::File | Look::Files => TILE,
        }
    }

    fn measured_end(&self) -> f32 {
        self.rows.last().map_or(4.0 - GAP, |row| row.bottom)
    }

    /// Measures entries from the top up to the one with this index.
    fn measure_up_to(&mut self, canvas: &mut Canvas, index: usize) {
        while self.rows.len() <= index.min(self.shown.len().saturating_sub(1))
            && !self.shown.is_empty()
        {
            self.measure(canvas, self.measured_end() + 1.0);
        }
    }

    /// Entries get other heights when the width changes; the first visible one stays in place.
    pub fn anchor_scroll(&mut self) {
        let first = self.rows.partition_point(|row| row.bottom <= self.scroll);
        if self.anchor.is_none()
            && let Some(row) = self.rows.get(first)
        {
            self.anchor = Some((first, self.scroll - row.top));
        }
        self.rows.clear();
    }

    /// Measures entries from the top until `end` is reached.
    fn measure(&mut self, canvas: &mut Canvas, end: f32) {
        loop {
            let index = self.rows.len();
            let bottom = self.measured_end();
            if index >= self.shown.len() || bottom >= end {
                return;
            }
            let entry = &self.entries[self.shown[index]];
            let top = bottom + GAP;
            let bottom = top + self.content_height(canvas, entry) + 2.0 * PADDING;
            self.rows.push(Row { top, bottom });
        }
    }

    /// Height of the whole list; entries that were not measured yet count as average ones.
    pub fn estimated_height(&self) -> f32 {
        let measured = self.rows.len();
        let end = self.rows.last().map_or(0.0, |row| row.bottom);
        let average = end / measured.max(1) as f32;
        end + average * (self.shown.len() - measured) as f32 + EDGE
    }

    /// Index of the entry that Ctrl+1 pastes: the first one that is completely visible.
    pub fn first_numbered(&self) -> usize {
        self.rows
            .iter()
            .position(|row| row.top >= self.scroll - 4.0)
            .unwrap_or(0)
    }

    pub fn draw_list(&mut self, canvas: &mut Canvas) {
        let header = self.frame.header();
        self.draw_entries(canvas);
        let theme = self.theme;
        let settings = rect(header.right() - 40.0, header.y, 40.0, 40.0);
        let search = rect(header.x, header.y, header.width - 46.0, header.height);
        let has_text = !self.search.display().is_empty();
        let right = if has_text { 38.0 } else { 14.0 };
        self.draw_field(canvas, Focus::Search, search, "搜索", (38.0, right));
        let glass = rect(search.x + 12.0, search.y, 18.0, search.height);
        canvas.icon(Icon::Search, 18.0, glass, theme.icon);
        if has_text {
            let clear = rect(search.right() - 35.0, search.y + 5.0, 30.0, 30.0);
            let action = Action::ClearSearch;
            self.draw_icon_button(canvas, "clear", clear, Icon::Close, "清除", action);
        }
        self.draw_header_button(
            canvas,
            settings,
            Icon::Settings,
            "设置",
            Action::OpenSettings,
        );
        self.draw_filters(canvas);
    }

    fn draw_filters(&mut self, canvas: &mut Canvas) {
        let row = self.frame.tabs();
        let padding = self.frame.tab_padding();
        let mut tabs = Vec::new();
        let mut x = row.x;
        for (label, filter) in [
            ("全部", Filter::All),
            ("文本", Filter::Text),
            ("链接", Filter::Links),
            ("图片", Filter::Images),
            ("文件", Filter::Files),
            ("收藏", Filter::Favorites),
        ] {
            let width = canvas.layout(label, Style::Label, 100.0, 1).width + 2.0 * padding;
            tabs.push(Tab {
                label: label.to_owned(),
                area: rect(x, row.y, width, row.height),
                action: Action::Show(filter),
                opens: false,
            });
            x += width;
        }
        let chosen = tabs
            .iter()
            .position(|tab| tab.action == Action::Show(self.filter));
        // The last tab stands for all groups and takes the name of the chosen one.
        let label = match self.filter {
            Filter::Group(group) => self.group_name(group),
            _ => "分组".to_owned(),
        };
        let space = row.right() - x - 4.0;
        let around = 2.0 * padding + 15.0;
        let width = canvas.layout(&label, Style::Label, space - around, 1).width + around;
        tabs.push(Tab {
            label,
            area: rect(row.right() - width, row.y, width, row.height),
            action: Action::GroupsMenu,
            opens: true,
        });
        let last = tabs.len() - 1;
        self.draw_tabs(canvas, "filters", tabs, chosen.unwrap_or(last));
    }

    fn draw_entries(&mut self, canvas: &mut Canvas) {
        let area = self.frame.list();
        if let Some((index, distance)) = self.anchor.take() {
            self.measure_up_to(canvas, index);
            if let Some(row) = self.rows.get(index) {
                self.scroll = row.top + distance.min(row.bottom - row.top);
            }
        }
        self.measure(canvas, self.scroll + area.height + 300.0);
        if std::mem::take(&mut self.reveal_selection) && !self.shown.is_empty() {
            self.measure_up_to(canvas, self.selected);
            let row = &self.rows[self.selected];
            // The fading edges need some room.
            let space = if self.selected == 0 { row.top } else { 16.0 };
            self.scroll = self
                .scroll
                .min(row.top - space)
                .max(row.bottom + 16.0 - area.height);
        }
        if self.rows.len() == self.shown.len() {
            self.scroll = self.scroll.min(self.estimated_height() - area.height);
        }
        self.scroll = self.scroll.max(0.0);
        let scroll = self
            .motion
            .follow(("scroll", self.entrance), self.scroll, SMOOTH);
        let height = self.estimated_height();

        let clip = self.clip;
        self.clip = clip.intersect(&area);
        // At rest, the shadow of the first entry may reach a little out of the list.
        let above = (12.0 - scroll).max(0.0);
        let visible = rect(area.x, area.y - above, area.width, area.height + above);
        canvas.clip(visible, |canvas| {
            if self.shown.is_empty() {
                self.draw_empty(canvas);
            } else {
                self.draw_visible_entries(canvas, scroll);
            }
        });
        if !self.shown.is_empty() {
            canvas.fade_edge(area, Edge::Top, scroll / 12.0);
            let below = height - area.height - scroll;
            canvas.fade_edge(area, Edge::Bottom, below / 12.0);
        }
        self.draw_scrollbar(canvas, area, scroll, height);
        self.clip = clip;
    }

    fn draw_empty(&mut self, canvas: &mut Canvas) {
        let area = self.frame.list();
        let theme = self.theme;
        let (title, text) = if !self.search.is_empty() {
            ("没有找到", "换个词，或者切换到“全部”再试试")
        } else {
            match self.filter {
                Filter::All if self.settings.paused => ("已暂停记录", "可以在托盘图标或设置里继续"),
                Filter::All => ("还没有内容", "复制文字、图片或文件，就会出现在这里"),
                Filter::Text => ("还没有文本", "复制的文字会出现在这里"),
                Filter::Links => ("还没有链接", "复制的网址会出现在这里"),
                Filter::Images => ("还没有图片", "复制的图片和截图会出现在这里"),
                Filter::Files => ("还没有文件", "复制的文件会出现在这里"),
                Filter::Favorites => ("还没有收藏", "点条目上的星标，就会一直保留"),
                Filter::Group(_) => ("这个分组是空的", "右键点击条目，把它加进来"),
            }
        };
        let is_new = self.search.is_empty() && self.filter == Filter::All && !self.settings.paused;
        let appear = self
            .motion
            .approach(("empty", self.entrance), 0.0, 1.0, GENTLE);
        let opacity = canvas.opacity;
        canvas.opacity *= appear;
        let y = area.y + area.height * 0.3 + 8.0 * (1.0 - appear);
        if is_new {
            let keys = ["Ctrl", "C"];
            // Drawn once outside of the panel to find out how wide the keys are.
            let width = 2.0 * self.frame.width
                - self.draw_keys(canvas, &keys, 2.0 * self.frame.width, y, 34.0);
            self.draw_keys(
                canvas,
                &keys,
                (self.frame.width + width) / 2.0,
                y - 34.0,
                34.0,
            );
        }
        canvas.text(
            title,
            Style::Heading,
            rect(0.0, y, self.frame.width, 24.0),
            Align::Center,
            theme.text,
        );
        canvas.text(
            text,
            Style::Label,
            rect(0.0, y + 28.0, self.frame.width, 20.0),
            Align::Center,
            theme.tertiary,
        );
        canvas.opacity = opacity;
    }

    fn draw_visible_entries(&mut self, canvas: &mut Canvas, scroll: f32) {
        let numbers = is_down(VK_CONTROL).then(|| self.first_numbered());
        let settled = self
            .motion
            .approach(("entrance", self.entrance), 0.0, 1.0, SMOOTH);
        let opacity = canvas.opacity;

        // One surface for all entries, which glides to the selected one.
        if let Some(row) = self.rows.get(self.selected) {
            let (top, height) = (row.top, row.bottom - row.top);
            let top = self
                .motion
                .follow(("selection", self.arrangement), top, SMOOTH);
            let height = self
                .motion
                .follow(("selection height", self.arrangement), height, SMOOTH);
            canvas.opacity = opacity * settled;
            let y = self.frame.list().y + top - scroll + 10.0 * (1.0 - settled);
            let surface = rect(EDGE, y, self.frame.width - 2.0 * EDGE, height);
            canvas.fill(surface, RADIUS, self.theme.tinted);
        }

        let first = self.rows.partition_point(|row| row.bottom < scroll - 260.0);
        let mut order = 0;
        for index in first..self.rows.len() {
            let Row { top, bottom } = self.rows[index];
            if bottom < scroll - 40.0 {
                continue;
            }
            if top > scroll + self.frame.list().height + 40.0 {
                break;
            }
            let entry = self.entries[self.shown[index]].clone();
            // Entries start a little lower the further down they are, which lets them flow in.
            let distance = (10.0 + 8.0 * order as f32) * (1.0 - settled);
            order += 1;
            let y = self
                .motion
                .follow(("entry", entry.id, self.arrangement), top, SMOOTH);
            canvas.opacity = opacity * settled;
            let area = rect(
                EDGE,
                self.frame.list().y + y - scroll + distance,
                self.frame.width - 2.0 * EDGE,
                bottom - top,
            );
            let number = numbers
                .and_then(|first| index.checked_sub(first))
                .filter(|number| *number < 9)
                .map(|number| number + 1);
            self.draw_entry(canvas, &entry, area, index == self.selected, number);
        }
        canvas.opacity = opacity;
    }

    fn draw_entry(
        &mut self,
        canvas: &mut Canvas,
        entry: &Entry,
        area: Rect,
        selected: bool,
        number: Option<usize>,
    ) {
        let theme = self.theme;
        let hover = self.hover(canvas, ("entry", entry.id), area);
        let chosen = self.motion.toggle(("chosen", entry.id), selected, FAST);
        canvas.fill(area, RADIUS, theme.hover.fade(hover * (1.0 - chosen)));
        self.on_click(canvas, area, Action::Paste(entry.id));

        let content = rect(
            LEFT,
            area.y + PADDING,
            self.text_width(),
            area.height - 2.0 * PADDING,
        );
        let missing = self.files_missing(entry);
        let details = rect(
            content.x,
            content.bottom() - DETAILS,
            self.text_width(),
            DETAILS,
        );
        // Beside a tile, name and details share its height.
        let name = rect(
            content.x + TILE + 12.0,
            content.y,
            self.text_width() - TILE - 12.0,
            21.0,
        );
        let tile = rect(content.x, content.y, TILE, TILE);
        let mut line = details;
        let mut extra = String::new();
        match self.look(entry) {
            Look::Text(text) => {
                let layout = canvas.layout(&text, Style::Body, self.text_width(), 2);
                canvas.draw_layout(&layout, content.x, content.y, theme.text);
                if entry.rich {
                    extra = "富文本".to_owned();
                }
            }
            Look::Code(code) => {
                let lines = code.lines().count().min(CODE_LINES);
                let height = lines as f32 * Style::Code.line_height();
                let well = rect(content.x, content.y, self.text_width(), height + 18.0);
                canvas.fill(well, INNER, theme.well);
                let layout = canvas.code(&code, self.text_width() - 24.0, lines as u32);
                canvas.draw_layout(&layout, well.x + 12.0, well.y + 9.0, theme.text);
                if entry.rich {
                    extra = "富文本".to_owned();
                }
            }
            Look::Color(color, text) => {
                canvas.fill(tile, INNER, color);
                canvas.stroke(tile, INNER, theme.outline.fade(1.6), 1.0);
                canvas.text(&text, Style::Medium, name, Align::Start, theme.text);
                line = beside_tile(details);
            }
            Look::Link(site, rest) => {
                canvas.fill(tile, INNER, theme.tinted);
                let letter = site_letter(&site);
                canvas.text(&letter, Style::Heading, tile, Align::Center, theme.accent);
                let width = canvas.text(&site, Style::Medium, name, Align::Start, theme.text);
                let space = rect(name.x + width, name.y, name.width - width, name.height);
                if space.width > 24.0 {
                    canvas.text(&rest, Style::Body, space, Align::Start, theme.tertiary);
                }
                line = beside_tile(details);
            }
            Look::Image => {
                let frame = rect(
                    content.x,
                    content.y,
                    self.text_width(),
                    details.y - content.y - 8.0,
                );
                let opacity = canvas.opacity;
                canvas.opacity *= if missing { 0.45 } else { 1.0 };
                self.draw_picture(canvas, entry, frame);
                canvas.opacity = opacity;
            }
            Look::Images => {
                let strip = rect(content.x, content.y, self.text_width(), self.strip_height());
                let opacity = canvas.opacity;
                canvas.opacity *= if missing { 0.45 } else { 1.0 };
                self.draw_pictures(canvas, entry, strip);
                canvas.opacity = opacity;
                extra = format!("{} 张图片", entry.length);
            }
            Look::File | Look::Files => {
                self.draw_files(canvas, entry, tile, name, missing);
                line = beside_tile(details);
            }
        }
        let owns_menu = self
            .menu
            .as_ref()
            .is_some_and(|menu| menu.owner == Some(entry.id));
        let active = if owns_menu { 1.0 } else { hover.max(chosen) };
        let buttons = rect(content.right(), details.y, 0.0, DETAILS);
        let start = self.draw_buttons(canvas, entry, buttons, active, number);
        self.draw_details(canvas, entry, line, start - 6.0, &extra, missing);
    }

    fn draw_picture(&mut self, canvas: &mut Canvas, entry: &Entry, frame: Rect) {
        let theme = self.theme;
        let framing = Framing::new(entry, self.text_width(), self.scale);
        canvas.fill(frame, INNER, theme.well);
        if entry.width == 0 {
            canvas.icon(Icon::Image, 24.0, frame, theme.icon);
            if self.examined.insert(entry.id) {
                let file = PathBuf::from(&entry.preview);
                let limit = self.settings.limit();
                self.loader
                    .request(Request::PictureFile(entry.id, file, limit));
            }
            return;
        }
        let Some(picture) = self.picture(canvas, entry, &framing) else {
            canvas.icon(Icon::Image, 24.0, frame, theme.icon);
            return;
        };
        let (width, height) = (
            framing.area.2 as f32 / self.scale,
            framing.area.3 as f32 / self.scale,
        );
        let snap = |value: f32| (value * self.scale).round() / self.scale;
        let area = if framing.floating {
            rect(
                snap(frame.x + (frame.width - width) / 2.0),
                snap(frame.y + (frame.height - height) / 2.0),
                width,
                height,
            )
        } else {
            frame
        };
        let radius = if framing.floating { 3.0 } else { INNER };
        canvas.bitmap(&picture, area, radius);
        canvas.stroke(frame, INNER, theme.outline, 1.0);

        let mut text = format!("{}×{}", entry.width, entry.height);
        if entry.height > entry.width * 2 {
            text = format!("长图 {text}");
        }
        draw_label(canvas, &text, (frame.right() - 6.0, frame.bottom() - 6.0));
    }

    /// The first pictures of several files, each one filling a part of `strip`.
    fn draw_pictures(&mut self, canvas: &mut Canvas, entry: &Entry, strip: Rect) {
        let theme = self.theme;
        let files: Vec<&Path> = entry
            .preview
            .lines()
            .take(MOST_PICTURES)
            .map(Path::new)
            .collect();
        let count = files.len() as f32;
        let width = (strip.width - BETWEEN_PICTURES * (count - 1.0)) / count;
        for (index, file) in files.iter().enumerate() {
            let x = strip.x + (width + BETWEEN_PICTURES) * index as f32;
            let cell = rect(x, strip.y, width, strip.height);
            canvas.fill(cell, INNER, theme.well);
            match self.file_icon(canvas, file) {
                Some(picture) => canvas.cover(&picture, cell, INNER),
                None => canvas.icon(Icon::Image, 20.0, cell, theme.icon),
            }
            canvas.stroke(cell, INNER, theme.outline, 1.0);
            let hidden = entry.length - files.len();
            if hidden > 0 && index + 1 == files.len() {
                let corner = (cell.right() - 6.0, cell.bottom() - 6.0);
                draw_label(canvas, &format!("+{hidden}"), corner);
            }
        }
    }

    fn picture(&mut self, canvas: &Canvas, entry: &Entry, framing: &Framing) -> Option<Bitmap> {
        for (ticket, pixels) in std::mem::take(&mut self.loaded_pictures) {
            // It may have been changed or drawn in another size since it was asked for.
            let mut pictures = self.pictures.values_mut();
            if let Some(picture) = pictures.find(|picture| picture.awaits == Some(ticket))
                && let Ok(bitmap) = canvas.create_bitmap(&pixels)
            {
                *picture = ListPicture {
                    bitmap: Some(bitmap),
                    awaits: None,
                };
            }
        }
        if let Some(picture) = self.pictures.get(&entry.id) {
            return picture.bitmap.clone();
        }
        let picture = self.make_picture(canvas, entry, framing);
        let picture = picture.unwrap_or_default();
        let bitmap = picture.bitmap.clone();
        self.pictures.insert(entry.id, picture);
        bitmap
    }

    fn make_picture(
        &mut self,
        canvas: &Canvas,
        entry: &Entry,
        framing: &Framing,
    ) -> Option<ListPicture> {
        use crate::image::{decode_premultiplied, resize};
        use crate::store::Format;
        let thumbnail = self.store.payload(entry.id, Format::Thumbnail).ok()??;
        let bitmap = resize(&thumbnail, framing.size, framing.area).ok()?;
        let bitmap = canvas.create_bitmap(&bitmap).ok()?;
        let mut awaits = None;
        // Thumbnails of long pictures are too narrow, so the original replaces them soon.
        let width = decode_premultiplied(&thumbnail).map_or(0, |pixels| pixels.width);
        if width < framing.size.0.min(entry.width) * 9 / 10 {
            let original = match entry.kind {
                Kind::Files => Some(Original::File(PathBuf::from(&entry.preview))),
                _ => self
                    .store
                    .picture(entry.id)
                    .ok()
                    .flatten()
                    .map(Original::Data),
            };
            if let Some(original) = original {
                let ticket = self.ticket();
                self.loader.request(Request::Picture {
                    ticket,
                    original,
                    expected: (entry.width, entry.height),
                    size: framing.size,
                    area: framing.area,
                });
                awaits = Some(ticket);
            }
        }
        Some(ListPicture {
            bitmap: Some(bitmap),
            awaits,
        })
    }

    fn draw_files(
        &mut self,
        canvas: &mut Canvas,
        entry: &Entry,
        tile: Rect,
        name: Rect,
        missing: bool,
    ) {
        let theme = self.theme;
        let color = if missing { theme.tertiary } else { theme.text };
        let files: Vec<&Path> = entry.preview.lines().take(4).map(Path::new).collect();
        let Some(first) = files.first() else { return };
        let opacity = canvas.opacity;
        let faded = opacity * if missing { 0.45 } else { 1.0 };
        if entry.length == 1 {
            canvas.opacity = faded;
            self.draw_file_icon(canvas, first, tile);
        } else {
            // Several files look like an open box with the first ones inside.
            canvas.fill(tile, INNER, theme.well);
            canvas.opacity = faded;
            for (index, file) in files.iter().enumerate() {
                let (column, row) = ((index % 2) as f32, (index / 2) as f32);
                let y = if files.len() < 3 {
                    12.0
                } else {
                    5.5 + 14.5 * row
                };
                let area = rect(tile.x + 5.5 + 14.5 * column, tile.y + y, 12.5, 12.5);
                self.draw_file_icon(canvas, file, area);
            }
        }
        canvas.opacity = opacity;
        let first = file_name(first);
        if entry.length == 1 {
            canvas.text(&first, Style::Medium, name, Align::Start, color);
            return;
        }
        // The number stays visible however long the name is.
        let count = format!(" 等 {} 个文件", entry.length);
        let width = canvas.layout(&count, Style::Body, 200.0, 1).width;
        let space = rect(name.x, name.y, name.width - width, name.height);
        let used = canvas.text(&first, Style::Medium, space, Align::Start, color);
        let rest = rect(name.x + used, name.y, width + 2.0, name.height);
        canvas.text(&count, Style::Body, rest, Align::Start, theme.secondary);
    }

    pub fn draw_file_icon(&mut self, canvas: &mut Canvas, file: &Path, area: Rect) {
        match self.file_icon(canvas, file) {
            Some(bitmap) => {
                // Pictures of files keep their proportions.
                let size = unsafe { bitmap.GetSize() };
                let factor = (area.width / size.width).min(area.height / size.height);
                let (width, height) = (size.width * factor, size.height * factor);
                let area = rect(
                    area.x + (area.width - width) / 2.0,
                    area.y + (area.height - height) / 2.0,
                    width,
                    height,
                );
                canvas.bitmap(&bitmap, area, if width == height { 0.0 } else { 4.0 });
            }
            None => canvas.icon(Icon::File, area.width * 0.8, area, self.theme.icon),
        }
    }

    /// Time, source and what else is worth knowing, in one quiet line. From `end` on it is covered
    /// by the buttons.
    fn draw_details(
        &mut self,
        canvas: &mut Canvas,
        entry: &Entry,
        area: Rect,
        end: f32,
        extra: &str,
        missing: bool,
    ) {
        const SPACE: f32 = 9.0;
        let theme = self.theme;
        let time = describe_time(local_time(entry.time), local_time(now_ms()));
        let mut x = area.x;
        let mut texts = vec![(time.as_str(), theme.secondary)];
        if missing {
            texts.push(("已失效", theme.danger));
        }
        for (text, color) in texts {
            let space = rect(x, area.y, (end - x).max(1.0), area.height);
            x += canvas.text(text, Style::Caption, space, Align::Start, color) + SPACE;
        }
        if let Some(source) = entry.source {
            if let Some(icon) = self.source_icon(canvas, source)
                && x + 14.0 <= end
            {
                canvas.bitmap(&icon, rect(x, area.y + 1.0, 14.0, 14.0), 0.0);
                x += 20.0;
            }
            let name = self.sources.get(&source).map(|source| source.name.clone());
            let extra_width = if extra.is_empty() {
                0.0
            } else {
                canvas.layout(extra, Style::Caption, 300.0, 1).width + SPACE
            };
            // Only the name may be cut off. What follows it stays in place when buttons appear.
            let space = (area.right() - BUTTON - x - extra_width).max(24.0);
            if let Some(name) = name {
                let layout = canvas.layout(&name, Style::Caption, space, 1);
                let room = rect(x, area.y, space.min(end - x), area.height);
                if room.width >= 24.0_f32.min(layout.width) {
                    canvas.text(&name, Style::Caption, room, Align::Start, theme.tertiary);
                }
                x += layout.width + SPACE;
            }
        }
        if !extra.is_empty() {
            let width = canvas.layout(extra, Style::Caption, 300.0, 1).width;
            if x + width <= end {
                let space = rect(x, area.y, width + 1.0, area.height);
                canvas.text(extra, Style::Caption, space, Align::Start, theme.accent);
            }
        }
    }

    /// Buttons at the right end of the details. Their places never change. Returns where they
    /// start.
    fn draw_buttons(
        &mut self,
        canvas: &mut Canvas,
        entry: &Entry,
        area: Rect,
        active: f32,
        number: Option<usize>,
    ) -> f32 {
        let theme = self.theme;
        let star = rect(area.x - 21.0, area.y - 5.0, BUTTON, BUTTON);
        if let Some(number) = number {
            let key = rect(area.x - 20.0, area.y - 2.0, 20.0, 20.0);
            canvas.fill(key, 5.0, theme.primary);
            canvas.text(
                &number.to_string(),
                Style::LabelMedium,
                key,
                Align::Center,
                theme.on_primary,
            );
            return key.x;
        }
        let opacity = canvas.opacity;
        let mut start = if entry.favorite { star.x } else { area.x };
        canvas.opacity *= active;
        if active > 0.3 {
            let id = entry.id;
            let mut buttons = vec![
                (Icon::More, "更多", Action::EntryMenu(id)),
                (Icon::Delete, "删除", Action::Delete(id)),
                (Icon::Preview, "预览", Action::OpenPreview(id)),
            ];
            if can_change(entry) {
                buttons.push((Icon::Change, "修改", Action::Change(id)));
            }
            start = star.x;
            for (icon, tip, action) in buttons {
                start -= BUTTON;
                let area = rect(start, star.y, BUTTON, BUTTON);
                self.draw_icon_button(canvas, id, area, icon, tip, action);
            }
        }
        if entry.favorite {
            canvas.opacity = opacity;
        }
        if entry.favorite || active > 0.3 {
            self.draw_star(canvas, star, entry.id, entry.favorite);
        }
        canvas.opacity = opacity;
        start
    }
}

/// Small text on a picture, in the corner at the bottom right.
fn draw_label(canvas: &mut Canvas, text: &str, (right, bottom): (f32, f32)) {
    let width = canvas.layout(text, Style::Caption, 200.0, 1).width + 12.0;
    let label = rect(right - width, bottom - 18.0, width, 18.0);
    canvas.fill(label, 5.0, Color::hex(0x161a20).alpha(0.62));
    let white = Color::hex(0xffffff).alpha(0.95);
    canvas.text(text, Style::Caption, label, Align::Center, white);
}

/// The first letter of the name that a site is known by, like G for mail.google.com.
fn site_letter(site: &str) -> String {
    let host = site.split([':', '/']).next().unwrap_or(site);
    let mut parts: Vec<&str> = host.split('.').collect();
    // The ending may have two parts, as in co.uk.
    if parts.len() > 1 {
        parts.pop();
    }
    if parts.len() > 1
        && matches!(
            parts[parts.len() - 1],
            "co" | "com" | "net" | "org" | "gov" | "edu" | "ac"
        )
    {
        parts.pop();
    }
    let name = parts.last().unwrap_or(&"");
    let letter = name.chars().next().unwrap_or('?');
    letter.to_uppercase().collect()
}

fn beside_tile(details: Rect) -> Rect {
    let shift = TILE + 12.0;
    rect(
        details.x + shift,
        details.y,
        details.width - shift,
        details.height,
    )
}

pub fn file_name(path: &Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
}

pub fn local_time(milliseconds: i64) -> SYSTEMTIME {
    // FILETIME counts 100-nanosecond steps since 1601.
    let ticks = (milliseconds + 11_644_473_600_000) * 10_000;
    let file_time = FILETIME {
        dwLowDateTime: ticks as u32,
        dwHighDateTime: (ticks >> 32) as u32,
    };
    let (mut utc, mut local) = (SYSTEMTIME::default(), SYSTEMTIME::default());
    unsafe {
        let _ = FileTimeToSystemTime(&file_time, &mut utc);
        let _ = SystemTimeToTzSpecificLocalTime(None, &utc, &mut local);
    }
    local
}

/// Number of a day, so that days can be subtracted.
fn day(time: &SYSTEMTIME) -> i64 {
    // Years that begin in March have the leap day at their end.
    let (year, month) = (time.wYear as i64, time.wMonth as i64);
    let (year, month) = if month > 2 {
        (year, month - 3)
    } else {
        (year - 1, month + 9)
    };
    year * 365 + year / 4 - year / 100 + year / 400 + (153 * month + 2) / 5 + time.wDay as i64
}

/// When something was copied. The date is left out for today and yesterday.
pub fn describe_time(time: SYSTEMTIME, now: SYSTEMTIME) -> String {
    let clock = format!("{:02}:{:02}", time.wHour, time.wMinute);
    match day(&now) - day(&time) {
        0 => clock,
        1 => format!("昨天 {clock}"),
        _ => format!("{}年{}月{}日 {clock}", time.wYear, time.wMonth, time.wDay),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Kind;

    fn at(month: u16, day: u16, hour: u16) -> SYSTEMTIME {
        SYSTEMTIME {
            wYear: 2026,
            wMonth: month,
            wDay: day,
            wHour: hour,
            wMinute: 5,
            ..Default::default()
        }
    }

    #[test]
    fn times_have_a_date_unless_it_was_today_or_yesterday() {
        let now = at(12, 22, 20);
        assert_eq!(describe_time(now, now), "20:05");
        assert_eq!(describe_time(at(12, 22, 0), now), "00:05");
        assert_eq!(describe_time(at(12, 21, 9), now), "昨天 09:05");
        assert_eq!(describe_time(at(12, 20, 21), now), "2026年12月20日 21:05");
        let old = SYSTEMTIME {
            wYear: 2025,
            ..at(3, 1, 0)
        };
        assert_eq!(describe_time(old, now), "2025年3月1日 00:05");
        // The clock was wrong when it was copied.
        assert_eq!(describe_time(at(12, 23, 8), now), "2026年12月23日 08:05");
        let new_year = at(1, 1, 8);
        let eve = SYSTEMTIME {
            wYear: 2025,
            ..at(12, 31, 23)
        };
        assert_eq!(describe_time(eve, new_year), "昨天 23:05");
    }

    #[test]
    fn days_are_counted_across_months_and_years() {
        assert_eq!(day(&at(3, 1, 0)) - day(&at(2, 28, 0)), 1);
        let last = SYSTEMTIME {
            wYear: 2025,
            ..at(12, 31, 0)
        };
        assert_eq!(day(&at(1, 1, 0)) - day(&last), 1);
        assert_eq!(day(&at(12, 31, 0)) - day(&last), 365);
    }

    #[test]
    fn sites_have_a_letter() {
        assert_eq!(site_letter("learn.microsoft.com"), "M");
        assert_eq!(site_letter("github.com"), "G");
        assert_eq!(site_letter("www.example.co.uk"), "E");
        assert_eq!(site_letter("mail.qq.com"), "Q");
        assert_eq!(site_letter("localhost:8080"), "L");
    }

    fn framing(width: u32, height: u32, space: f32, scale: f32) -> Framing {
        let entry = Entry {
            id: 1,
            kind: Kind::Image,
            time: 0,
            source: None,
            favorite: false,
            length: 0,
            width,
            height,
            rich: false,
            preview: String::new(),
            groups: Vec::new(),
        };
        Framing::new(&entry, space, scale)
    }

    #[test]
    fn pictures_fit_their_frame() {
        for (space, scale) in [(336.0, 1.0), (336.0, 1.25), (296.0, 2.0), (1200.0, 1.0)] {
            for (width, height) in [
                (1920, 1080),
                (720, 5200),
                (900, 900),
                (16, 16),
                (4000, 100),
                (30, 4000),
                (1, 1),
            ] {
                let Framing {
                    height: frame,
                    size,
                    area: (x, y, w, h),
                    ..
                } = framing(width, height, space, scale);
                assert!((60.0..=MAX_PICTURE).contains(&frame), "{width}x{height}");
                assert!(x + w <= size.0 && y + h <= size.1, "{width}x{height}");
                assert!(w as f32 <= space * scale + 1.0);
                assert!(h as f32 <= frame * scale + 1.0);
            }
        }
        assert!(!framing(1920, 1080, 336.0, 1.0).floating);
        assert!(!framing(720, 5200, 336.0, 1.0).floating);
        assert!(framing(900, 900, 336.0, 1.0).floating);
        // Not read yet: as high as a screenshot.
        let unknown = framing(0, 0, 336.0, 1.0).height;
        assert_eq!(unknown, framing(1920, 1080, 336.0, 1.0).height);
    }
}
