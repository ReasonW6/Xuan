//! The list page: search, filters and the cards of the history.

use std::path::Path;

use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
use windows::Win32::UI::Input::KeyboardAndMouse::VK_CONTROL;

use super::app::{Action, App, Filter, Focus, is_down};
use super::canvas::{Align, Canvas, Rect, Style, rect};
use super::motion::{FAST, GENTLE, SMOOTH};
use super::{HEIGHT, WIDTH};
use crate::store::{Entry, Kind};
use crate::win::now_ms;

pub const AREA: Rect = rect(0.0, 94.0, WIDTH, HEIGHT - 94.0);
const MARGIN: f32 = 12.0;
const GAP: f32 = 6.0;
const PADDING: f32 = 12.0;
const CARD_WIDTH: f32 = WIDTH - 2.0 * MARGIN;
const TEXT_WIDTH: f32 = CARD_WIDTH - 2.0 * PADDING;
const FOOTER: f32 = 18.0;
const IMAGE_HEIGHT: f32 = 132.0;
const FILE_ROW: f32 = 24.0;

/// Text as shown on a card: without empty lines and indentation.
fn tidy(text: &str) -> String {
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .take(4)
        .collect();
    lines.join("\n").replace('\t', " ")
}

/// Size of a picture on a card.
fn picture_size(entry: &Entry, scale: f32) -> (f32, f32) {
    let (width, height) = (entry.width as f32 / scale, entry.height as f32 / scale);
    let shrink = (TEXT_WIDTH / width).min(IMAGE_HEIGHT / height).min(1.0);
    ((width * shrink).max(8.0), (height * shrink).max(8.0))
}

impl App {
    fn content_height(&self, canvas: &mut Canvas, entry: &Entry) -> f32 {
        match entry.kind {
            Kind::Text | Kind::Link => {
                canvas
                    .layout(&tidy(&entry.preview), Style::Body, TEXT_WIDTH, 3)
                    .height
            }
            Kind::Image => picture_size(entry, self.scale).1,
            Kind::Files if entry.length == 1 => 38.0,
            Kind::Files => {
                FILE_ROW * entry.length.min(3) as f32 + if entry.length > 3 { 18.0 } else { 0.0 }
            }
        }
    }

    /// Measures cards from the top until `end` is reached.
    fn measure(&mut self, canvas: &mut Canvas, end: f32) {
        if self.tops.is_empty() {
            self.tops.push(2.0);
        }
        while self.tops.len() <= self.shown.len() && self.tops[self.tops.len() - 1] < end {
            let entry = &self.entries[self.shown[self.tops.len() - 1]];
            let height = self.content_height(canvas, entry) + PADDING + 8.0 + FOOTER + 9.0;
            self.tops
                .push(self.tops[self.tops.len() - 1] + height + GAP);
        }
    }

    /// Height of the whole list; cards that were not measured yet count as average ones.
    pub fn estimated_height(&self) -> f32 {
        let measured = self.tops.len().saturating_sub(1);
        let end = self.tops.last().copied().unwrap_or(0.0);
        let average = if measured > 0 {
            end / measured as f32
        } else {
            0.0
        };
        end + average * (self.shown.len() - measured) as f32 + 6.0
    }

    /// Index of the card that Ctrl+1 pastes: the first one that is completely visible.
    pub fn first_numbered(&self) -> usize {
        let cards = self.tops.len().saturating_sub(1);
        (0..cards)
            .find(|index| self.tops[*index] >= self.scroll - 4.0)
            .unwrap_or(0)
    }

    pub fn draw_list(&mut self, canvas: &mut Canvas) {
        let theme = self.theme;
        let search = rect(MARGIN, 12.0, WIDTH - 2.0 * MARGIN - 42.0, 36.0);
        self.draw_field(canvas, Focus::Search, search, "搜索", 36.0);
        let glass = rect(search.x + 4.0, search.y, 32.0, search.height);
        canvas.icon('\u{e721}', Style::SmallIcon, glass, theme.tertiary);
        let gear = rect(WIDTH - MARGIN - 36.0, 12.0, 36.0, 36.0);
        self.draw_icon_button(canvas, gear, '\u{e713}', Style::Icon, Action::OpenSettings);
        self.draw_filters(canvas);
        self.draw_cards(canvas);
    }

    fn draw_filters(&mut self, canvas: &mut Canvas) {
        let theme = self.theme;
        let row = rect(0.0, 55.0, WIDTH, 32.0);
        let limit = (self.chips_width - WIDTH + 2.0 * MARGIN).max(0.0);
        self.chip_scroll = self.chip_scroll.clamp(0.0, limit);

        let mut chips = Vec::new();
        let mut x = 0.0;
        for filter in self.filters() {
            let label = match filter {
                Filter::All => "全部".to_owned(),
                Filter::Text => "文本".to_owned(),
                Filter::Links => "链接".to_owned(),
                Filter::Images => "图片".to_owned(),
                Filter::Files => "文件".to_owned(),
                Filter::Favorites => "收藏".to_owned(),
                Filter::Group(group) => self.group_name(group),
            };
            let width = canvas.layout(&label, Style::Body, 120.0, 1).width + 20.0;
            chips.push((filter, label, rect(x, row.y + 2.0, width, 28.0)));
            x += width + 2.0;
        }
        self.chips_width = x + 30.0;
        // Keeps the chosen filter visible when it changes with the keyboard.
        if let Some((_, _, chosen)) = chips.iter().find(|(filter, ..)| *filter == self.filter)
            && self
                .motion
                .follow("filter shown", self.entrance as f32, 1000.0)
                != self.entrance as f32
        {
            let visible = WIDTH - 2.0 * MARGIN;
            self.chip_scroll = self
                .chip_scroll
                .min(chosen.x)
                .max(chosen.right() - visible)
                .clamp(0.0, limit);
        }
        let scroll = self.motion.follow("chip scroll", self.chip_scroll, SMOOTH);

        let clip = self.clip;
        self.clip = clip.intersect(&row);
        canvas.clip(row, |canvas| {
            let left = MARGIN - scroll;
            if let Some((_, _, chosen)) = chips.iter().find(|(filter, ..)| *filter == self.filter) {
                let x = self.motion.follow("chip x", chosen.x, SMOOTH);
                let width = self.motion.follow("chip width", chosen.width, SMOOTH);
                let highlight = rect(left + x, chosen.y, width, chosen.height);
                canvas.fill(
                    highlight,
                    14.0,
                    theme.accent.alpha(if theme.dark { 0.2 } else { 0.13 }),
                );
            }
            for (filter, label, area) in chips {
                let area = area.offset(left, 0.0);
                let chosen = self
                    .motion
                    .toggle(("chip", filter), filter == self.filter, SMOOTH);
                let hover = self.hover(canvas, ("chip", filter), area);
                canvas.fill(area, 14.0, theme.hover.fade(hover * (1.0 - chosen)));
                let color = theme
                    .secondary
                    .mix(theme.text, hover)
                    .mix(theme.accent, chosen);
                canvas.text(&label, Style::Body, area, Align::Center, color);
                self.on_click(canvas, area, Action::Show(filter));
            }
            let add = rect(left + x + 2.0, row.y + 2.0, 28.0, 28.0);
            self.draw_icon_button(
                canvas,
                add,
                '\u{e710}',
                Style::SmallIcon,
                Action::NewGroup(None),
            );
        });
        self.clip = clip;
    }

    fn draw_cards(&mut self, canvas: &mut Canvas) {
        self.measure(canvas, self.scroll + AREA.height + 300.0);
        if std::mem::take(&mut self.reveal_selection) && !self.shown.is_empty() {
            while self.tops.len() <= self.selected + 1 {
                let end = self.tops[self.tops.len() - 1] + 1.0;
                self.measure(canvas, end);
            }
            let (top, bottom) = (self.tops[self.selected], self.tops[self.selected + 1]);
            self.scroll = self.scroll.min(top - 2.0).max(bottom + 4.0 - AREA.height);
        }
        if self.tops.len() == self.shown.len() + 1 {
            let end = self.tops[self.shown.len()] + 6.0;
            self.scroll = self.scroll.min(end - AREA.height);
        }
        self.scroll = self.scroll.max(0.0);
        let scroll = self
            .motion
            .follow(("scroll", self.entrance), self.scroll, SMOOTH);
        let height = self.estimated_height();

        let clip = self.clip;
        self.clip = clip.intersect(&AREA);
        canvas.clip(AREA, |canvas| {
            if self.shown.is_empty() {
                self.draw_empty(canvas);
            } else {
                self.draw_visible_cards(canvas, scroll);
            }
        });
        self.draw_scrollbar(canvas, AREA, scroll, height);
        self.clip = clip;
    }

    fn draw_empty(&mut self, canvas: &mut Canvas) {
        let theme = self.theme;
        let (icon, title, text) = if !self.search.is_empty() {
            ('\u{e721}', "没有找到", "换个词试试")
        } else {
            match self.filter {
                Filter::All if self.settings.paused => {
                    ('\u{e769}', "已暂停记录", "可以在托盘图标或设置里继续")
                }
                Filter::All => (
                    '\u{f0e3}',
                    "还没有内容",
                    "复制的文字、图片和文件会出现在这里",
                ),
                Filter::Favorites => ('\u{e734}', "还没有收藏", "收藏的条目会一直保留"),
                Filter::Group(_) => ('\u{e8ec}', "这个分组是空的", "右键点击条目，把它加进来"),
                _ => ('\u{f0e3}', "这里还没有内容", "复制后会自动归类"),
            }
        };
        let appear = self
            .motion
            .approach(("empty", self.entrance), 0.0, 1.0, GENTLE);
        let opacity = canvas.opacity;
        canvas.opacity *= appear;
        let y = AREA.y + 120.0 + 8.0 * (1.0 - appear);
        canvas.icon(
            icon,
            Style::LargeIcon,
            rect(0.0, y, WIDTH, 48.0),
            theme.tertiary.fade(0.7),
        );
        canvas.text(
            title,
            Style::Strong,
            rect(0.0, y + 62.0, WIDTH, 20.0),
            Align::Center,
            theme.text,
        );
        canvas.text(
            text,
            Style::Caption,
            rect(0.0, y + 86.0, WIDTH, 16.0),
            Align::Center,
            theme.tertiary,
        );
        canvas.opacity = opacity;
    }

    fn draw_visible_cards(&mut self, canvas: &mut Canvas, scroll: f32) {
        let numbers = is_down(VK_CONTROL).then(|| self.first_numbered());
        let first = self
            .tops
            .partition_point(|top| *top < scroll - 260.0)
            .saturating_sub(1);
        let mut order = 0;
        for index in first..self.tops.len() - 1 {
            let (top, bottom) = (self.tops[index], self.tops[index + 1] - GAP);
            if bottom < scroll - 40.0 {
                continue;
            }
            if top > scroll + AREA.height + 40.0 {
                break;
            }
            let entry = self.entries[self.shown[index]].clone();
            // Cards start a little lower the further down they are, which lets them flow in.
            let distance = 10.0 + 9.0 * order as f32;
            order += 1;
            let settled = self
                .motion
                .approach(("entrance", self.entrance), 0.0, 1.0, SMOOTH);
            let y = self.motion.follow(("card", entry.id), top, SMOOTH);
            let appear = self
                .motion
                .follow(("appear", entry.id, self.entrance), 1.0, FAST);
            let opacity = canvas.opacity;
            canvas.opacity *= appear * settled;
            let area = rect(
                MARGIN,
                AREA.y + y - scroll + distance * (1.0 - settled),
                CARD_WIDTH,
                bottom - top,
            );
            let number = numbers
                .and_then(|first| index.checked_sub(first))
                .filter(|number| *number < 9)
                .map(|number| number + 1);
            self.draw_card(canvas, &entry, area, index == self.selected, number);
            canvas.opacity = opacity;
        }
    }

    fn draw_card(
        &mut self,
        canvas: &mut Canvas,
        entry: &Entry,
        area: Rect,
        selected: bool,
        number: Option<usize>,
    ) {
        let theme = self.theme;
        let hover = self.hover(canvas, ("card", entry.id), area);
        let chosen = self.motion.toggle(("chosen", entry.id), selected, FAST);
        canvas.fill(
            area,
            8.0,
            theme.card.mix(theme.card_hover, hover.max(chosen)),
        );
        canvas.stroke(
            area,
            8.0,
            theme.card_edge.mix(theme.accent.alpha(0.55), chosen),
            1.0,
        );
        self.on_click(canvas, area, Action::Paste(entry.id));
        // The bar grows out of its middle when the selection arrives.
        let length = 22.0 * chosen;
        let bar = rect(area.x, area.y + (area.height - length) / 2.0, 3.0, length);
        canvas.fill(bar, 1.5, theme.accent.fade(chosen));

        let content = rect(area.x + PADDING, area.y + PADDING, TEXT_WIDTH, area.height);
        let missing = self.files_missing(entry);
        match entry.kind {
            Kind::Text | Kind::Link => {
                let layout = canvas.layout(&tidy(&entry.preview), Style::Body, TEXT_WIDTH, 3);
                let color = if entry.kind == Kind::Link {
                    theme.accent
                } else {
                    theme.text
                };
                canvas.draw_layout(&layout, content.x, content.y, color);
            }
            Kind::Image => {
                let (width, height) = picture_size(entry, self.scale);
                let picture = rect(content.x, content.y, width, height);
                match self.thumbnail(canvas, entry.id) {
                    Some(bitmap) => canvas.bitmap(&bitmap, picture, 5.0),
                    None => canvas.fill(picture, 5.0, theme.control),
                }
                canvas.stroke(picture, 5.0, theme.control_edge, 1.0);
            }
            Kind::Files => self.draw_files(canvas, entry, content, missing),
        }

        let footer = rect(content.x, area.bottom() - FOOTER - 8.0, TEXT_WIDTH, FOOTER);
        self.draw_footer(canvas, entry, footer, hover.max(chosen), missing, number);
    }

    fn draw_files(&mut self, canvas: &mut Canvas, entry: &Entry, area: Rect, missing: bool) {
        let theme = self.theme;
        let color = if missing { theme.tertiary } else { theme.text };
        let opacity = canvas.opacity;
        let files: Vec<&str> = entry.preview.lines().take(3).collect();
        let single = entry.length == 1;
        for (index, file) in files.iter().enumerate() {
            let path = Path::new(file);
            let name = path
                .file_name()
                .map_or(*file, |name| name.to_str().unwrap_or(file));
            let size = if single { 34.0 } else { 18.0 };
            let y = area.y + FILE_ROW * index as f32;
            let icon = rect(area.x, y + if single { 2.0 } else { 3.0 }, size, size);
            canvas.opacity = opacity * if missing { 0.45 } else { 1.0 };
            match self.file_icon(canvas, path) {
                Some(bitmap) => canvas.bitmap(&bitmap, icon, 3.0),
                None => canvas.icon('\u{e8a5}', Style::Icon, icon, theme.tertiary),
            }
            canvas.opacity = opacity;
            let x = area.x + size + 9.0;
            let width = area.right() - x;
            if single {
                let folder = path
                    .parent()
                    .map_or(String::new(), |folder| folder.display().to_string());
                canvas.text(
                    name,
                    Style::Body,
                    rect(x, y, width, 20.0),
                    Align::Start,
                    color,
                );
                canvas.text(
                    &folder,
                    Style::Caption,
                    rect(x, y + 20.0, width, 16.0),
                    Align::Start,
                    theme.tertiary,
                );
            } else {
                canvas.text(
                    name,
                    Style::Body,
                    rect(x, y, width, FILE_ROW),
                    Align::Start,
                    color,
                );
            }
        }
        if entry.length > 3 {
            let text = format!("还有 {} 个", entry.length - 3);
            let row = rect(area.x + 27.0, area.y + 3.0 * FILE_ROW, 200.0, 16.0);
            canvas.text(&text, Style::Caption, row, Align::Start, theme.tertiary);
        }
    }

    /// Source and time on the left, badges or buttons on the right.
    fn draw_footer(
        &mut self,
        canvas: &mut Canvas,
        entry: &Entry,
        area: Rect,
        active: f32,
        missing: bool,
        number: Option<usize>,
    ) {
        let theme = self.theme;
        let mut right = area.right();
        if let Some(number) = number {
            let key = rect(right - 46.0, area.y, 46.0, area.height);
            canvas.fill(key, 4.0, theme.accent);
            canvas.text(
                &format!("Ctrl {number}"),
                Style::Caption,
                key,
                Align::Center,
                theme.on_accent,
            );
            right = key.x - 8.0;
        } else {
            let opacity = canvas.opacity;
            canvas.opacity *= active;
            let more = rect(right - 22.0, area.y - 3.0, 24.0, 24.0);
            let star = more.offset(-26.0, 0.0);
            if active > 0.3 {
                self.draw_icon_button(
                    canvas,
                    more,
                    '\u{e712}',
                    Style::SmallIcon,
                    Action::EntryMenu(entry.id),
                );
                if !entry.favorite {
                    let action = Action::ToggleFavorite(entry.id);
                    self.draw_icon_button(canvas, star, '\u{e734}', Style::SmallIcon, action);
                }
            }
            canvas.opacity = opacity;
            // The star of a favorite is always there and makes room for the menu button.
            if entry.favorite {
                let x = right - 16.0 - 30.0 * active;
                let area = rect(x - 4.0, area.y - 3.0, 24.0, 24.0);
                canvas.icon('\u{e735}', Style::SmallIcon, area, theme.star);
                self.on_click(canvas, area, Action::ToggleFavorite(entry.id));
            }
            right -= 50.0 * active
                + if entry.favorite {
                    20.0 * (1.0 - active)
                } else {
                    0.0
                };
        }

        let mut badges = Vec::new();
        if missing {
            badges.push("已失效".to_owned());
        }
        if entry.rich {
            badges.push("富文本".to_owned());
        }
        if entry.kind == Kind::Image {
            badges.push(format!("{} × {}", entry.width, entry.height));
        }
        for text in badges {
            let layout = canvas.layout(&text, Style::Caption, 120.0, 1);
            let badge = rect(
                right - layout.width - 12.0,
                area.y,
                layout.width + 12.0,
                area.height,
            );
            canvas.fill(badge, 4.0, theme.control);
            canvas.text(&text, Style::Caption, badge, Align::Center, theme.tertiary);
            right = badge.x - 4.0;
        }

        let mut x = area.x;
        if let Some(source) = entry.source {
            if let Some(icon) = self.source_icon(canvas, source) {
                canvas.bitmap(&icon, rect(x, area.y + 1.0, 16.0, 16.0), 2.0);
                x += 22.0;
            }
            let name = self
                .sources
                .get(&source)
                .map_or(String::new(), |source| source.name.clone());
            let space = rect(x, area.y, (right - x - 70.0).max(20.0), area.height);
            x += canvas.text(&name, Style::Caption, space, Align::Start, theme.tertiary) + 8.0;
        }
        let time = describe_time(
            local_time(entry.time),
            local_time(now_ms()),
            now_ms() - entry.time,
        );
        let space = rect(x, area.y, (right - x).max(0.0), area.height);
        canvas.text(
            &time,
            Style::Caption,
            space,
            Align::Start,
            theme.tertiary.fade(0.8),
        );
    }
}

fn local_time(milliseconds: i64) -> SYSTEMTIME {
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

pub fn describe_time(time: SYSTEMTIME, now: SYSTEMTIME, age: i64) -> String {
    const MINUTE: i64 = 60_000;
    let clock = format!("{}:{:02}", time.wHour, time.wMinute);
    let date = |time: &SYSTEMTIME| (time.wYear, time.wMonth, time.wDay);
    if age < MINUTE {
        "刚刚".to_owned()
    } else if age < 60 * MINUTE {
        format!("{} 分钟前", age / MINUTE)
    } else if date(&time) == date(&now) {
        clock
    } else if age < 48 * 60 * MINUTE && (now.wDayOfWeek + 7 - time.wDayOfWeek) % 7 == 1 {
        format!("昨天 {clock}")
    } else if time.wYear == now.wYear {
        format!("{}月{}日", time.wMonth, time.wDay)
    } else {
        format!("{}年{}月{}日", time.wYear, time.wMonth, time.wDay)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOUR: i64 = 3_600_000;

    #[test]
    fn times_get_less_precise_with_age() {
        let at = |month, day, weekday, hour| SYSTEMTIME {
            wYear: 2026,
            wMonth: month,
            wDay: day,
            wDayOfWeek: weekday,
            wHour: hour,
            wMinute: 5,
            ..Default::default()
        };
        // Tuesday, December 22.
        let now = at(12, 22, 2, 20);
        assert_eq!(describe_time(now, now, 5_000), "刚刚");
        assert_eq!(describe_time(now, now, 5 * 60_000), "5 分钟前");
        assert_eq!(describe_time(at(12, 22, 2, 9), now, 11 * HOUR), "9:05");
        assert_eq!(
            describe_time(at(12, 21, 1, 23), now, 21 * HOUR),
            "昨天 23:05"
        );
        assert_eq!(describe_time(at(12, 20, 0, 21), now, 47 * HOUR), "12月20日");
        let old = SYSTEMTIME {
            wYear: 2025,
            ..at(3, 1, 6, 0)
        };
        assert_eq!(describe_time(old, now, 9000 * HOUR), "2025年3月1日");
    }

    #[test]
    fn cards_show_text_without_gaps() {
        assert_eq!(
            tidy("\r\n    fn a() {\r\n\r\n\t\tb\tc\r\n}"),
            "fn a() {\nb c\n}"
        );
    }
}
