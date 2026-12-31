//! The list page: search, filters and the entries of the history.

use std::path::{Path, PathBuf};
use std::time::Duration;

use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
use windows::Win32::UI::Input::KeyboardAndMouse::VK_CONTROL;

use super::app::{Action, App, Filter, Focus, Match, View, is_down};
use super::canvas::{Align, Bitmap, Canvas, Color, Edge, Rect, Style, rect};
use super::canvas::{BOTTOM_FADE, MESSAGE_FADE, TOP_FADE};
use super::edit::can_change;
use super::fluent;
use super::icons::Icon;
use super::liquid::{Rest, Slide, smooth};
use super::loader::{Original, Request};
use super::look::{
    Look, code_excerpt, code_shows, excerpt, find_terms, fold, found_word, has_files,
    heading_length, is_cut, shorten_link, show_found, split_link, with_end, words,
};
use super::motion::{FAST, GENTLE, SMOOTH};
use super::table::LIST_ROW;
use super::tags::tag_terms;
use super::widgets::{GROOVE, MARGIN, OPENS, Tab, draw_dot, keys_width};
use crate::image::Pixels;
use crate::store::{Entry, Hue, Kind};
use crate::win::now_ms;

/// A search that is finished earlier shows nothing before its results.
const SHORT_SEARCH: Duration = Duration::from_millis(300);
/// Space within the slip of an entry: above and below, and at the sides.
const PADDING: f32 = 8.0;
pub const SIDE: f32 = 14.0;
const LEFT: f32 = MARGIN + SIDE;
/// Pictures almost reach the edge of the slip, and their corners follow its corners.
const INSET: f32 = 5.0;
/// Space between entries.
const GAP: f32 = 6.0;
/// Height of the line above entries that were found in another way than those before.
const HEADING: f32 = 26.0;
/// Source and time below the content.
const DETAILS: f32 = 16.0;
const TILE: f32 = 36.0;
/// Icons of programs in small lines, and the space behind them.
pub const SOURCE_ICON: f32 = 16.0;
pub const BESIDE_ICON: f32 = 6.0;
/// Space between two facts with a dot in its middle, and before the mark, which has none.
const BETWEEN_FACTS: f32 = 12.0;
pub const BESIDE_MARK: f32 = 7.0;
/// Space between the types and the groups at least.
const BEFORE_GROUPS: f32 = 14.0;
/// Width of the names of groups at most.
const MOST_NAME: f32 = 150.0;
/// Names of files are only cut off if this much of them is left.
const LEAST_NAME: f32 = 90.0;
/// Width of a tag at most, and what is left of it when there is not enough space.
const MOST_TAG: f32 = 110.0;
const LEAST_TAG: f32 = 40.0;
const BETWEEN_TAGS: f32 = 4.0;

/// What stands below the content of an entry, in this order.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Fact {
    /// The program it was copied from. Its name is a tip.
    Icon,
    Time,
    /// Shorter than the time, for when there is not enough space for that.
    Day,
    Missing,
    File,
    Extra,
    /// Tells that the text has formatting.
    Mark,
    Tags,
}

impl Fact {
    const ALL: [Self; 8] = [
        Self::Icon,
        Self::Time,
        Self::Day,
        Self::Missing,
        Self::File,
        Self::Extra,
        Self::Mark,
        Self::Tags,
    ];
}

/// Where a fact stands in its line.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Place {
    fact: Fact,
    x: f32,
    width: f32,
    has_dot: bool,
}

/// Places the facts that have a width. Without enough space the details that the preview shows as
/// well are left out, and the time becomes shorter. Then the tags get narrower, down to `least_tags`.
/// The program and the mark always stay, and so does the name of a file that `is_found`.
fn arrange(widths: &[(Fact, f32)], space: f32, is_found: bool, least_tags: f32) -> Vec<Place> {
    use Fact::{Day, Extra, File, Tags, Time};
    let has = |wanted: Fact| {
        let mut widths = widths.iter();
        widths.any(|(fact, width)| *fact == wanted && *width > 0.0)
    };
    let mut steps: Vec<&[Fact]> = vec![&[Day], &[Day, Extra]];
    if has(Tags) && has(Day) {
        steps.push(&[Time, Extra]);
    }
    // In the steps before this one, all tags are there.
    let cuts_tags = steps.len();
    if has(Tags) {
        steps.push(if has(Day) { &[Time, Extra] } else { &[Extra] });
    }
    if has(File) && has(Day) {
        steps.push(&[Time, Extra]);
    }
    if has(File) && is_found {
        steps.push(&[Time, Day, Extra]);
    } else {
        steps.push(&[Day, Extra, File]);
        steps.push(&[Time, Extra, File]);
        steps.push(&[Time, Day, Extra, File]);
    }
    if has(Tags) {
        let nothing_else: &[Fact] = if has(File) && is_found {
            &[Time, Day, Extra, Tags]
        } else {
            &[Time, Day, Extra, File, Tags]
        };
        steps.push(nothing_else);
    }
    let mut places = Vec::new();
    let last = steps.len() - 1;
    for (step, left_out) in steps.into_iter().enumerate() {
        places.clear();
        let mut x = 0.0;
        for &(fact, width) in widths {
            if width == 0.0 || left_out.contains(&fact) {
                continue;
            }
            let before = places.last().map(|place: &Place| place.fact);
            let has_dot = !matches!(
                (before, fact),
                (None | Some(Fact::Icon), _) | (_, Fact::Mark | Fact::Tags)
            );
            x += match before {
                None => 0.0,
                Some(Fact::Icon) => BESIDE_ICON,
                Some(_) if has_dot => BETWEEN_FACTS,
                Some(_) => BESIDE_MARK,
            };
            places.push(Place {
                fact,
                x,
                width,
                has_dot,
            });
            x += width;
        }
        let mut missing = x - space;
        if missing > 0.0
            && step >= cuts_tags
            && let Some(tags) = places.last_mut().filter(|place| place.fact == Tags)
        {
            let less = missing.min(tags.width - least_tags).max(0.0);
            tags.width -= less;
            missing -= less;
        }
        if missing <= 0.0 {
            break;
        }
        // The names of files can be cut off as well, if nothing but the tags stands behind them.
        let before_tags = places.iter().rposition(|place| place.fact != Tags);
        if let Some(index) = before_tags.filter(|index| places[*index].fact == File)
            && (places[index].width - missing >= LEAST_NAME || step == last)
        {
            let less = missing.min(places[index].width - 1.0);
            places[index].width -= less;
            for tags in &mut places[index + 1..] {
                tags.x -= less;
            }
            break;
        }
    }
    places
}

/// A tag below an entry.
struct Label {
    tag: i64,
    /// Its name with the sign before it.
    text: String,
    width: f32,
    hue: Hue,
    is_found: bool,
}

/// Space for the number of tags that are not shown.
fn more_width(hidden: usize) -> f32 {
    11.0 + 7.0 * hidden.to_string().len() as f32
}

/// How wide tags with these widths are side by side.
fn whole_width(widths: &[f32]) -> f32 {
    widths.iter().sum::<f32>() + BETWEEN_TAGS * widths.len().saturating_sub(1) as f32
}

/// How little space they need: for the beginning of the first one and the number of the others.
fn least_width(widths: &[f32]) -> f32 {
    let first = widths.first().map_or(0.0, |width| width.min(LEAST_TAG));
    let others = if widths.len() > 1 {
        BETWEEN_TAGS + more_width(widths.len() - 1)
    } else {
        0.0
    };
    first + others
}

/// The widths of those that fit into `space`. The first one is cut off if even that does not.
fn fit_tags(widths: &[f32], space: f32) -> Vec<f32> {
    for count in (1..=widths.len()).rev() {
        let others = if count < widths.len() {
            BETWEEN_TAGS + more_width(widths.len() - count)
        } else {
            0.0
        };
        // Sums of the same numbers can differ a little.
        if whole_width(&widths[..count]) + others <= space + 0.01 {
            return widths[..count].to_vec();
        }
        if count == 1 {
            return vec![(space - others).max(1.0)];
        }
    }
    Vec::new()
}

/// Height of pictures compared to the width of the list, and its limits. Large panels are for more
/// entries, not for larger ones.
const PICTURE: f32 = 0.22;
const MIN_PICTURE: f32 = 76.0;
const MAX_PICTURE: f32 = 144.0;
/// Icons and other pictures up to this size in pixels are shown like files.
const SMALL_PICTURE: i64 = 320;
/// Height of the part in which long pictures fade out.
const PAGE_END: f32 = 18.0;
/// Several pictures of one entry stand side by side.
const MOST_PICTURES: usize = 4;
const BETWEEN_PICTURES: f32 = 4.0;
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

/// A picture of the list in the size in which it is shown, before there is a bitmap of it.
pub struct Scaled {
    framing: Framing,
    pixels: Pixels,
    /// The thumbnail was too small for this size.
    is_coarse: bool,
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
    /// It is so small that it is only shown beside its name.
    is_tile: bool,
}

fn highest_picture(space: f32) -> f32 {
    (space * PICTURE).clamp(MIN_PICTURE, MAX_PICTURE)
}

impl Framing {
    /// `space` is the width of the list.
    fn new(entry: &Entry, space: f32, scale: f32) -> Self {
        let highest = highest_picture(space);
        if entry.width == 0 {
            // The picture is still being read. Most screenshots get this height.
            return Self {
                height: highest,
                size: (1, 1),
                area: (0, 0, 1, 1),
                floating: true,
                is_tile: false,
            };
        }
        let (width, height) = (
            entry.width.max(1) as f32 / scale,
            entry.height.max(1) as f32 / scale,
        );
        let ratio = width / height;
        let is_long = is_long(entry);
        let pixels = |length: f32| ((length * scale).round() as u32).max(1);
        let is_small = i64::from(entry.width.max(entry.height)) <= SMALL_PICTURE;
        let shown = width * ((highest - 20.0) / height).min(1.0);
        if is_small && (0.66..=1.5).contains(&ratio) && shown < space / 3.0 {
            let factor = (TILE / width.max(height)).min(1.0);
            let size = (pixels(width * factor), pixels(height * factor));
            return Self {
                height: TILE,
                size,
                area: (0, 0, size.0, size.1),
                floating: true,
                is_tile: true,
            };
        }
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
        let size = (pixels(width * factor), pixels(height * factor));
        let part = (pixels(visible.0).min(size.0), pixels(visible.1).min(size.1));
        // Long pictures begin at the top, others show their middle.
        let top = if is_long { 0 } else { (size.1 - part.1) / 2 };
        Self {
            height: frame,
            size,
            area: ((size.0 - part.0) / 2, top, part.0, part.1),
            floating: !fills,
            is_tile: false,
        }
    }

    /// Whether a long picture goes on below what is shown of it.
    fn ends_early(&self, entry: &Entry) -> bool {
        is_long(entry) && self.area.3 < self.size.1
    }
}

impl App {
    fn text_width(&self) -> f32 {
        self.frame.width - 2.0 * LEFT
    }

    fn picture_width(&self) -> f32 {
        self.frame.width - 2.0 * (MARGIN + INSET)
    }

    /// What an entry shows. Pictures that Windows cannot read are shown like other files, and texts
    /// begin near what is searched for if it would not be seen otherwise.
    fn look(&self, canvas: &mut Canvas, entry: &Entry) -> Look {
        let (lines, code_lines) = self.frame.most_lines();
        let terms = self.terms_in(entry.id);
        let hit = self.found.get(&entry.id);
        let passage = hit.and_then(|hit| hit.passage.as_ref());
        let (text, goes_on) = match passage {
            Some(passage) => (passage.text.as_str(), passage.goes_on),
            None => (entry.preview.as_str(), is_cut(entry)),
        };
        let look = match Look::of(entry) {
            // What was found may only be seen in the words. Nothing was if it only comes from a
            // program with such a name.
            Look::Table(table)
                if (passage.is_some() || !find_terms(&entry.preview, terms).is_empty())
                    && !self.table_shows(canvas, &table, terms, self.picture_width()) =>
            {
                Look::Text(words(entry))
            }
            look => look,
        };
        match look {
            Look::Image if entry.kind == Kind::Files && self.unreadable.contains(&entry.id) => {
                Look::File
            }
            Look::Text(whole) => {
                let whole = fold(&whole, lines as usize);
                if terms.is_empty() {
                    return Look::Text(whole);
                }
                let found = find_terms(&whole, terms);
                let width = self.text_width();
                let layout = canvas.layout(&whole, Style::Body, width, lines);
                if found.first().is_some_and(|(_, end)| *end <= layout.shown) {
                    return Look::Text(whole);
                }
                let Some(part) = excerpt(text, terms) else {
                    return Look::Text(whole);
                };
                Look::Text(fold(&with_end(&part, goes_on), lines as usize))
            }
            Look::Code(code) if !terms.is_empty() => {
                let width = self.text_width();
                let mut fits =
                    |text: &str| canvas.layout(text, Style::Code, 9000.0, 1).width <= width;
                if code_shows(&code, terms, code_lines as usize, &mut fits) {
                    return Look::Code(code);
                }
                Look::Code(code_excerpt(&with_end(text, goes_on), terms, fits).unwrap_or(code))
            }
            Look::Link(site, _) if passage.is_some_and(|passage| passage.is_late) => {
                Look::Link(site, format!("/...{text}"))
            }
            look => look,
        }
    }

    /// Height of pictures that stand side by side.
    fn strip_height(&self) -> f32 {
        let gaps = BETWEEN_PICTURES * (MOST_PICTURES - 1) as f32;
        ((self.picture_width() - gaps) / MOST_PICTURES as f32)
            .min(highest_picture(self.picture_width()))
    }

    fn content_height(&self, canvas: &mut Canvas, entry: &Entry) -> f32 {
        match self.look(canvas, entry) {
            Look::Text(text) => {
                let lines = canvas.layout(
                    &text,
                    Style::Body,
                    self.text_width(),
                    self.frame.most_lines().0,
                );
                lines.height + 6.0 + DETAILS
            }
            Look::Code(code) => {
                let lines = (code.lines().count() as u32).min(self.frame.most_lines().1);
                lines as f32 * Style::Code.line_height() + 7.0 + DETAILS
            }
            Look::Image => {
                let framing = Framing::new(entry, self.picture_width(), self.scale);
                if framing.is_tile {
                    return TILE + 7.0;
                }
                framing.height + INSET - PADDING + 7.0 + DETAILS
            }
            Look::Images => self.strip_height() + INSET - PADDING + 7.0 + DETAILS,
            Look::Table(table) => {
                let height = LIST_ROW * self.table_rows(&table) as f32;
                height + INSET - PADDING + 7.0 + DETAILS
            }
            // Two lines need a little more than the tile beside them.
            Look::Color(..) | Look::Link(..) | Look::File | Look::Files => TILE + 7.0,
        }
    }

    /// What stands above the entry with this index, if it is the first one that was found in such a
    /// way.
    fn section_at(&self, index: usize) -> Option<&'static str> {
        let mut sections = self.sections.iter();
        let (_, kind) = sections.find(|(first, _)| *first == index)?;
        Some(match kind {
            Match::Written => return None,
            Match::Spelled => "拼音匹配",
            Match::Source => "来源应用匹配",
        })
    }

    fn measured_end(&self) -> f32 {
        self.rows.last().map_or(2.0 - GAP, |row| row.bottom)
    }

    /// Measures entries from the top up to the one with this index.
    fn measure_up_to(&mut self, canvas: &mut Canvas, index: usize) {
        while self.rows.len() <= index.min(self.shown.len().saturating_sub(1))
            && !self.shown.is_empty()
        {
            self.measure(canvas, self.measured_end() + 1.0);
        }
    }

    /// Entries get other heights when the panel changes; the first visible one stays in place.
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
            let has_heading = self.section_at(index).is_some();
            let top = bottom + GAP + if has_heading { HEADING } else { 0.0 };
            let bottom = top + self.content_height(canvas, entry) + 2.0 * PADDING;
            self.rows.push(Row { top, bottom });
        }
    }

    /// Height of the whole list; entries that were not measured yet count as average ones.
    pub fn estimated_height(&self) -> f32 {
        let measured = self.rows.len();
        let end = self.rows.last().map_or(0.0, |row| row.bottom);
        let average = end / measured.max(1) as f32;
        end + average * (self.shown.len() - measured) as f32 + MARGIN
    }

    /// Index of the entry that Ctrl+1 pastes: the first one that is completely visible.
    fn first_numbered(&self) -> usize {
        self.rows
            .iter()
            .position(|row| row.top >= self.scroll - 4.0)
            .unwrap_or(0)
    }

    pub fn draw_list(&mut self, canvas: &mut Canvas) {
        let header = self.frame.header();
        self.draw_entries(canvas);
        let theme = self.theme;
        let side = header.height;
        // Its icon ends where the buttons of the entries do.
        let settings = rect(header.right() - side - 3.0, header.y, side, side);
        let pin = settings.offset(-side - if theme.glass { 6.0 } else { 2.0 }, 0.0);
        let search = rect(header.x, header.y, pin.x - 4.0 - header.x, side);
        let has_text = !self.search.display().is_empty();
        let right = match has_text {
            // The button to clear it is a drop that has left the glass of the field.
            true if theme.glass => 58.0,
            true => 38.0,
            false => 14.0,
        };
        // Otherwise nothing would tell it while the tray icon is hidden.
        let hint = if self.settings.paused {
            "搜索（已暂停记录）"
        } else {
            "搜索内容、标签或应用"
        };
        self.draw_field(canvas, Focus::Search, search, hint, (37.0, right));
        let glass = rect(search.x + 12.0, search.y, 17.0, search.height);
        canvas.icon(Icon::Search, 17.0, glass, theme.icon);
        if has_text {
            let clear = rect(search.right() - 33.0, search.y + 5.0, 28.0, 28.0);
            let action = Action::ClearSearch;
            self.draw_icon_button(canvas, "clear", clear, Icon::Close, "清除", action);
        }
        self.draw_panel_pin(canvas, pin);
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
        const FILTERS: [(&str, Filter); 6] = [
            ("全部", Filter::All),
            ("文本", Filter::Text),
            ("链接", Filter::Links),
            ("图片", Filter::Images),
            ("文件", Filter::Files),
            ("收藏", Filter::Favorites),
        ];
        let marking = self.motion.toggle("marking", self.is_marking(), SMOOTH);
        if self.is_marking() {
            return self.draw_marked_bar(canvas, marking);
        }
        let row = self.frame.tabs();
        // The last tab stands for all groups and tags and takes the name of the chosen one, or of the
        // program that was chosen.
        let label = match self.filter {
            Filter::Group(group) => self.group_name(group),
            Filter::Tag(tag) => format!("#{}", self.tag_name(tag)),
            Filter::Source(source) => self.source_name(source),
            _ => "分组".to_owned(),
        };
        // It is a little wider when it is chosen.
        let name = canvas
            .layout(&label, Style::LabelMedium, MOST_NAME, 1)
            .width;
        let mut texts = name + OPENS;
        for (label, _) in FILTERS {
            texts += canvas.layout(label, Style::Label, 100.0, 1).width;
        }
        // The groove around the groups ends where the entries do.
        let right = row.right() - if self.theme.glass { GROOVE } else { 0.0 };
        let apart = BEFORE_GROUPS + row.right() - right;
        let padding = self.frame.tab_padding(texts + apart);
        let mut tabs = Vec::new();
        let mut x = row.x;
        for (label, filter) in FILTERS {
            let padding = if filter == Filter::All { SIDE } else { padding };
            let width = canvas.layout(label, Style::Label, 100.0, 1).width + 2.0 * padding;
            tabs.push(Tab {
                label: label.to_owned(),
                area: rect(x, row.y, width, row.height),
                action: Action::Show(filter),
                padding,
                opens: false,
            });
            x += width;
        }
        let chosen = tabs
            .iter()
            .position(|tab| tab.action == Action::Show(self.filter));
        let around = 2.0 * padding + OPENS;
        let width = name.min(right - x - BEFORE_GROUPS - around) + around;
        tabs.push(Tab {
            label,
            area: rect(right - width, row.y, width, row.height),
            action: Action::GroupsMenu,
            padding,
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
            let space = if self.selected == 0 { row.top } else { 14.0 };
            self.scroll = self
                .scroll
                .min(row.top - space)
                .max(row.bottom + 14.0 - area.height);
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
        canvas.clip(area, |canvas| {
            if self.shown.is_empty() {
                self.draw_empty(canvas);
            } else {
                self.draw_visible_entries(canvas, scroll);
            }
        });
        if !self.shown.is_empty() {
            canvas.fade_edge(area, Edge::Top, TOP_FADE, scroll / 12.0);
            let below = height - area.height - scroll;
            canvas.fade_edge(area, Edge::Bottom, BOTTOM_FADE, below / 12.0);
            // Entries make room for a message instead of ending beside it.
            let message = self.motion.toggle("toast", self.toast.is_some(), SMOOTH);
            canvas.fade_edge(area, Edge::Bottom, MESSAGE_FADE, message);
        }
        self.draw_scrollbar(canvas, area, scroll, height);
        self.pictures.end_frame();
        self.prepared.clear();
        self.clip = clip;
    }

    fn draw_empty(&mut self, canvas: &mut Canvas) {
        let searching = self.searching_time();
        if searching.is_some_and(|time| time < SHORT_SEARCH) {
            return;
        }
        let area = self.frame.list();
        let theme = self.theme;
        let (title, text) = if searching.is_some() {
            ("正在搜索", "还有长文本没有查完")
        } else if !self.search.is_empty() {
            let advice = match self.filter {
                Filter::All => "换个词再试试",
                _ => "换个词，或者切换到“全部”再试试",
            };
            ("没有找到", advice)
        } else {
            match self.filter {
                Filter::All if self.settings.paused => {
                    let advice = if self.settings.hide_tray_icon {
                        "可以在设置里继续"
                    } else {
                        "可以在托盘图标或设置里继续"
                    };
                    ("已暂停记录", advice)
                }
                Filter::All => ("还没有内容", "复制文字、图片或文件，就会出现在这里"),
                Filter::Text => ("还没有文本", "复制的文字会出现在这里"),
                Filter::Links => ("还没有链接", "复制的网址会出现在这里"),
                Filter::Images => ("还没有图片", "复制的图片和截图会出现在这里"),
                Filter::Files => ("还没有文件", "复制的文件会出现在这里"),
                Filter::Favorites => ("还没有收藏", "点条目上的星标，就会一直保留"),
                Filter::Group(_) => ("这个分组是空的", "加入这个分组的条目会显示在这里"),
                Filter::Tag(_) => ("没有带这个标签的条目", "选中条目后按 Ctrl+T 打标签"),
                Filter::Source(_) => (
                    "没有来自这个应用的条目",
                    "在这个应用里复制的内容会出现在这里",
                ),
            }
        };
        let is_new = self.search.is_empty() && self.filter == Filter::All && !self.settings.paused;
        let appear = self
            .motion
            .approach(("empty", self.entrance), 0.0, 1.0, GENTLE);
        let opacity = canvas.opacity;
        canvas.opacity *= appear;
        let y = area.y + area.height * 0.34 + 8.0 * (1.0 - appear);
        let middle = self.frame.width / 2.0;
        if is_new {
            let keys = ["Ctrl", "C"];
            let width = keys_width(canvas, &keys, 34.0);
            self.draw_keys(canvas, &keys, middle + width / 2.0, y - 36.0, 34.0);
        } else {
            let icon = match self.filter {
                _ if !self.search.is_empty() => Icon::Search,
                Filter::All => Icon::Pause,
                Filter::Text => Icon::PlainText,
                Filter::Links => Icon::Link,
                Filter::Images => Icon::Image,
                Filter::Files => Icon::File,
                Filter::Favorites => Icon::Star,
                Filter::Group(_) => Icon::Folder,
                Filter::Tag(_) => Icon::Tag,
                Filter::Source(_) => Icon::Copy,
            };
            let tile = rect(middle - 24.0, y - 64.0, 48.0, 48.0);
            canvas.fill(tile, theme.emblem, theme.control);
            canvas.icon(icon, 22.0, tile, theme.icon);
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
        // Without the focus, the panel does not hear when the key is released.
        let has_numbers = is_down(VK_CONTROL) && self.has_focus() && !self.is_marking();
        let first_numbered = self.first_numbered();
        let numbers = has_numbers.then_some(first_numbered);
        let numbered = self.shown.iter().skip(first_numbered).take(9);
        self.numbered = numbered.map(|index| self.entries[*index].id).collect();
        let settled = self
            .motion
            .approach(("entrance", self.entrance), 0.0, 1.0, SMOOTH);
        let opacity = canvas.opacity;

        let first = self.rows.partition_point(|row| row.bottom < scroll - 260.0);
        let list = self.frame.list();
        let slip = |app: &Self, canvas: &Canvas, y: f32, height: f32| {
            let width = app.frame.width - 2.0 * MARGIN;
            canvas.snap(rect(MARGIN, list.y + y - scroll, width, height))
        };
        let mut visible = Vec::new();
        for index in first..self.rows.len() {
            let Row { top, bottom } = self.rows[index];
            if bottom < scroll - 40.0 {
                continue;
            }
            if top > scroll + list.height + 40.0 {
                break;
            }
            let entry = self.entries[self.shown[index]].clone();
            // Entries start a little lower the further down they are, which lets them flow in.
            let distance = (10.0 + 8.0 * visible.len() as f32) * (1.0 - settled);
            let y = self
                .motion
                .follow(("entry", entry.id, self.arrangement), top, SMOOTH);
            let area = slip(self, canvas, y + distance, bottom - top);
            visible.push((index, entry, area));
        }

        canvas.opacity = opacity * settled;
        let theme = self.theme;
        // A mouse that only lies there while keys select entries means nothing.
        let mut under_mouse = visible.iter().map(|(index, _, area)| (index, area));
        let under_mouse = under_mouse
            .find(|(_, area)| self.by_mouse && self.is_over(canvas, **area))
            .map(|(index, _)| *index);
        for (index, entry, area) in &visible {
            let over = under_mouse == Some(*index);
            let hover = self.motion.toggle(("over", entry.id), over, FAST);
            canvas.fill(*area, theme.slip, theme.sheet.mix(theme.sheet_hover, hover));
            let line = theme.edge.mix(theme.outline.fade(2.0), hover);
            canvas.stroke(*area, theme.slip, line, 1.0);
            let is_marked = self.mark_of(entry.id).is_some();
            let marked = self.motion.toggle(("marked", entry.id), is_marked, FAST);
            if marked > 0.0 {
                // White on white would leave it to the line alone.
                let color = if theme.fluent {
                    theme.tinted
                } else {
                    theme.chosen
                };
                canvas.fill(*area, theme.slip, color.fade(marked));
                canvas.stroke(*area, theme.slip, theme.ring.fade(marked), 1.0);
            }
        }
        // One surface for all entries, which glides to the selected one.
        if let Some(row) = self.rows.get(self.selected).filter(|_| !theme.glass) {
            let (top, height) = (row.top, row.bottom - row.top);
            let top = self
                .motion
                .follow(("selection", self.arrangement), top, SMOOTH);
            let height = self
                .motion
                .follow(("selection height", self.arrangement), height, SMOOTH);
            let surface = slip(self, canvas, top + 10.0 * (1.0 - settled), height);
            // Among those that are chosen it only tells where the keys are.
            let marking = self
                .motion
                .toggle("marking list", self.is_marking(), SMOOTH);
            canvas.fill(surface, theme.slip, theme.chosen.fade(1.0 - marking));
            if theme.fluent {
                canvas.stroke(surface, theme.slip, theme.outline.fade(1.5), 1.0);
                fluent::draw_pill(canvas, surface, theme.primary);
            } else {
                let line = canvas.crisp(1.4 + 0.6 * marking);
                canvas.stroke(surface, theme.slip, theme.ring, line);
            }
        }
        // Glass lies below the entry that it rests on, and above those that it passes.
        let slide = self.slide_selection(canvas, list.y - scroll + 10.0 * (1.0 - settled));
        if let Some(slide) = &slide {
            self.draw_selection(canvas, slide, false);
        }
        for (index, entry, area) in visible {
            let number = numbers
                .and_then(|first| index.checked_sub(first))
                .filter(|number| *number < 9)
                .map(|number| number + 1);
            if let Some(text) = self.section_at(index) {
                let line = rect(LEFT, area.y - 21.0, self.text_width(), 18.0);
                canvas.text(text, Style::Caption, line, Align::Start, theme.secondary);
            }
            // One entry at a time has buttons.
            let has_buttons = index == under_mouse.unwrap_or(self.selected) && !self.is_marking();
            let number = number.map(|number| (number, index == self.selected));
            let mark = self.mark_of(entry.id).map(|place| (place + 1, true));
            let number = mark.or(number);
            self.draw_entry(canvas, &entry, area, has_buttons, number);
        }
        if let Some(slide) = &slide {
            self.draw_selection(canvas, slide, true);
        }
        canvas.opacity = opacity;
    }

    /// The glass on the chosen entry. `top` is where the list begins.
    fn slide_selection(&mut self, canvas: &Canvas, top: f32) -> Option<Slide> {
        let row = self.rows.get(self.selected).filter(|_| self.theme.glass)?;
        // Its place is within the list, so that scrolling does not move it.
        let width = self.frame.width - 2.0 * MARGIN;
        let area = rect(MARGIN, row.top, width, row.bottom - row.top);
        let name = ("selection", self.arrangement);
        let mut slide = self.slide(canvas, name, (area, top), false, false);
        slide.area = canvas.snap(slide.area);
        Some(slide)
    }

    fn draw_selection(&mut self, canvas: &mut Canvas, slide: &Slide, above: bool) {
        // Among those that are chosen it only tells where the keys are, in the color of the entry.
        let selected = self.selected_entry().map(|entry| entry.id);
        let is_plain = self.is_marking() && selected.is_some_and(|id| self.mark_of(id).is_none());
        let plain = self.motion.toggle("plain selection", is_plain, SMOOTH);
        let rest = Rest {
            color: self.theme.chosen.mix(self.theme.sheet, plain),
            strength: 0.8,
        };
        let opacity = canvas.opacity;
        if above {
            canvas.opacity *= smooth(0.0, 0.6, slide.press);
            if canvas.opacity > 0.0 {
                self.draw_slide(canvas, slide, rest);
            }
        } else {
            // There is nothing below it to see through it yet.
            canvas.opacity *= 1.0 - smooth(0.6, 1.0, slide.press);
            if canvas.opacity > 0.0 {
                self.draw_resting(canvas, slide, rest);
            }
        }
        canvas.opacity = opacity;
    }

    fn draw_entry(
        &mut self,
        canvas: &mut Canvas,
        entry: &Entry,
        area: Rect,
        has_buttons: bool,
        number: Option<(usize, bool)>,
    ) {
        let theme = self.theme;
        let terms = self.terms_in(entry.id).to_vec();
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
            content.y + 1.0,
            self.text_width() - TILE - 12.0,
            20.0,
        );
        let tile = rect(content.x, content.y + 3.5, TILE, TILE);
        let picture = rect(
            area.x + INSET,
            area.y + INSET,
            area.width - 2.0 * INSET,
            details.y - 7.0 - area.y - INSET,
        );
        let owns_menu = self
            .menu
            .as_ref()
            .is_some_and(|menu| menu.owner == Some(entry.id));
        let has_buttons = has_buttons || owns_menu;
        let active = self.motion.toggle(("buttons", entry.id), has_buttons, FAST);
        let mut line = details;
        let mut extra = String::new();
        let mut gone = if missing { "已失效" } else { "" };
        let mut file = None;
        match self.look(canvas, entry) {
            Look::Text(text) => {
                let found = find_terms(&text, &terms);
                let width = self.text_width();
                let lines = self.frame.most_lines().0;
                let heading = if entry.rich && found.is_empty() {
                    heading_length(&text, width / Style::Body.size())
                } else {
                    None
                };
                let layout = match heading {
                    Some(length) => canvas.headed(&text, Style::Body, width, lines, length),
                    None => canvas.layout_with(&text, Style::Body, width, lines, &found),
                };
                canvas.mark(&layout, content.x, content.y, &found, theme.found);
                canvas.draw_layout(&layout, content.x, content.y, theme.text);
            }
            Look::Code(code) => {
                let lines = (code.lines().count() as u32).min(self.frame.most_lines().1);
                let layout = canvas.code(&code, self.text_width(), lines);
                let count = entry.preview.trim_end().lines().count();
                if is_cut(entry) && count > 1 {
                    // The last one may be the last one of the whole text.
                    extra = format!("{count} 行以上");
                } else if count > lines as usize {
                    extra = format!("{count} 行");
                }
                let found = find_terms(&code, &terms);
                canvas.mark(&layout, content.x, content.y, &found, theme.found);
                canvas.draw_layout(&layout, content.x, content.y, theme.text);
            }
            Look::Table(table) => {
                self.draw_table(canvas, &table, &terms, picture);
                let (rows, columns) = table.size();
                extra = if is_cut(entry) {
                    format!("{columns} 列")
                } else {
                    format!("{rows} 行 × {columns} 列")
                };
            }
            Look::Color(color, text) => {
                canvas.fill(tile, theme.tile, color);
                canvas.stroke(tile, theme.tile, theme.outline.fade(1.6), 1.0);
                self.draw_found(canvas, &terms, &text, Style::Body, name, theme.text);
                line = beside_tile(details);
            }
            Look::Link(site, rest) => {
                self.draw_site(canvas, &entry.preview, tile, (theme.tile, Style::Heading));
                // What was found behind a long site stays visible.
                let room = match found_word(&rest, &terms) {
                    Some(word) if find_terms(&site, &terms).is_empty() => {
                        let part = format!("...{word}…");
                        let needed = canvas.layout(&part, Style::Body, 5000.0, 1).width;
                        name.width - needed.max(LEAST_NAME).min(name.width * 0.6)
                    }
                    _ => name.width,
                };
                let place = rect(name.x, name.y, room, name.height);
                let width = self.draw_found(canvas, &terms, &site, Style::Body, place, theme.text);
                let space = rect(name.x + width, name.y, name.width - width, name.height);
                if space.width > 24.0 {
                    let rest = shorten_link(&rest, &terms, |text| {
                        canvas.layout(text, Style::Body, 5000.0, 1).width <= space.width
                    });
                    // The ellipsis of the site stands for both.
                    let whole = canvas.layout(&site, Style::Body, 5000.0, 1).width;
                    let rest = match rest.strip_prefix("...") {
                        Some(rest) if whole > place.width => rest,
                        _ => &rest,
                    };
                    let faint = if self.mark_of(entry.id).is_some() {
                        theme.secondary
                    } else {
                        theme.tertiary
                    };
                    self.draw_found(canvas, &terms, rest, Style::Body, space, faint);
                }
                line = beside_tile(details);
            }
            Look::Image => {
                let is_tile = Framing::new(entry, self.picture_width(), self.scale).is_tile;
                let opacity = canvas.opacity;
                canvas.opacity *= if missing { 0.45 } else { 1.0 };
                let frame = if is_tile { tile } else { picture };
                self.draw_picture(canvas, entry, frame, active);
                canvas.opacity = opacity;
                if entry.width > 0 {
                    extra = format!("{}×{}", entry.width, entry.height);
                }
                if entry.height > entry.width * 2 {
                    extra = format!("长图 {extra}");
                }
                file = has_files(entry).then(|| file_name(Path::new(entry.preview.trim())));
                if is_tile {
                    let color = if missing { theme.tertiary } else { theme.text };
                    if let Some(file) = file.take() {
                        self.draw_found(canvas, &terms, &file, Style::Body, name, color);
                    } else {
                        let width = canvas.text("图片 ", Style::Body, name, Align::Start, color);
                        let rest = rect(name.x + width + 4.0, name.y, name.width, name.height);
                        let size = std::mem::take(&mut extra);
                        canvas.text(&size, Style::Body, rest, Align::Start, theme.secondary);
                    }
                    line = beside_tile(details);
                }
            }
            Look::Images => {
                let opacity = canvas.opacity;
                canvas.opacity *= if missing { 0.45 } else { 1.0 };
                self.draw_pictures(canvas, entry, picture);
                canvas.opacity = opacity;
                extra = format!("{} 张图片", entry.length);
                file = self.found_files.get(&entry.id).map(|file| file_name(file));
            }
            Look::File | Look::Files => {
                self.draw_files(canvas, entry, tile, name, missing);
                gone = "";
                line = beside_tile(details);
            }
        }
        let buttons = rect(content.right(), details.y, 0.0, DETAILS);
        self.draw_buttons(canvas, entry, buttons, active, number);
        let count = if can_change(entry) { 5.0 } else { 4.0 };
        let kept = content.right() - 20.5 - BUTTON * count;
        let end = match number {
            Some(_) => content.right() - 28.0,
            None if entry.pinned => content.right() - 26.0 - BUTTON,
            None if entry.favorite => content.right() - 26.0,
            None => content.right(),
        };
        self.draw_details(
            canvas,
            entry,
            line,
            (end, kept),
            (&extra, gone, file),
            active,
        );
    }

    /// One line of text in which the words that are searched for are marked. Returns its width.
    fn draw_found(
        &self,
        canvas: &mut Canvas,
        terms: &[String],
        text: &str,
        style: Style,
        area: Rect,
        color: Color,
    ) -> f32 {
        let text = show_found(text, terms, |text| {
            canvas.layout(text, style, 5000.0, 1).width <= area.width
        });
        let found = find_terms(&text, terms);
        let layout = canvas.layout_with(&text, style, area.width, 1, &found);
        let y = area.y + (area.height - layout.height) / 2.0;
        canvas.mark(&layout, area.x, y, &found, self.theme.found);
        canvas.draw_layout(&layout, area.x, y, color);
        layout.width
    }

    fn draw_picture(&mut self, canvas: &mut Canvas, entry: &Entry, frame: Rect, active: f32) {
        let theme = self.theme;
        let framing = Framing::new(entry, self.picture_width(), self.scale);
        let corner = if framing.is_tile {
            self.theme.tile
        } else {
            self.theme.inner
        };
        canvas.fill(frame, corner, theme.well);
        if entry.width == 0 {
            canvas.icon(Icon::Image, 24.0, frame, theme.icon);
            self.examine(entry);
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
        let radius = if framing.floating { 3.0 } else { corner };
        canvas.bitmap(&picture, area, radius);
        if theme.dark {
            // White pages would be the brightest thing in the panel.
            let shade = Color::hex(0x000000).alpha(0.12 * (1.0 - active));
            canvas.fill(frame, corner, shade);
        }
        canvas.stroke(frame, corner, theme.outline, 1.0);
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
            canvas.fill(cell, theme.inner, theme.well);
            match self.file_icon(canvas, file) {
                Some(picture) => canvas.cover(&picture, cell, theme.inner),
                None => canvas.icon(Icon::Image, 20.0, cell, theme.icon),
            }
            canvas.stroke(cell, theme.inner, theme.outline, 1.0);
            let hidden = entry.length - files.len();
            if hidden > 0 && index + 1 == files.len() {
                let corner = (cell.right() - 6.0, cell.bottom() - 6.0);
                draw_label(canvas, &format!("+{hidden}"), corner);
            }
        }
    }

    fn picture(&mut self, canvas: &Canvas, entry: &Entry, framing: &Framing) -> Option<Bitmap> {
        for (ticket, mut pixels) in std::mem::take(&mut self.loaded_pictures) {
            // It may have been changed or drawn in another size since it was asked for.
            let is_awaited = |picture: &ListPicture| picture.awaits == Some(ticket);
            let Some(id) = self.pictures.find(is_awaited).copied() else {
                continue;
            };
            let is_faded = self.entry(id).is_some_and(|entry| {
                Framing::new(entry, self.picture_width(), self.scale).ends_early(entry)
            });
            if is_faded {
                fade_out(&mut pixels, PAGE_END * self.scale);
            }
            if let Ok(bitmap) = canvas.create_bitmap(&pixels) {
                let picture = ListPicture {
                    bitmap: Some(bitmap),
                    awaits: None,
                };
                self.pictures.insert(id, picture);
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

    /// Scales the pictures that the first frame is going to show, while there is nothing to draw with.
    pub fn prepare_pictures(&mut self) {
        if self.view != View::List {
            return;
        }
        let end = self.frame.list().height;
        let mut top = 0.0;
        for index in &self.shown {
            if top >= end {
                break;
            }
            let entry = &self.entries[*index];
            // Every entry takes at least this much.
            top += TILE + 7.0 + 2.0 * PADDING + GAP;
            if entry.width == 0 || Look::of(entry) != Look::Image {
                continue;
            }
            let framing = Framing::new(entry, self.picture_width(), self.scale);
            if !framing.is_tile {
                top += framing.height - TILE + INSET - PADDING + DETAILS;
            }
            if let Some(scaled) = self.scale_picture(entry, &framing) {
                self.prepared.insert(entry.id, scaled);
            }
        }
    }

    fn scale_picture(&self, entry: &Entry, framing: &Framing) -> Option<Scaled> {
        use crate::image::{resize, size_of};
        use crate::store::Format;
        let thumbnail = self.store.payload(entry.id, Format::Thumbnail).ok()??;
        let mut pixels = resize(&thumbnail, framing.size, framing.area).ok()?;
        if framing.ends_early(entry) {
            fade_out(&mut pixels, PAGE_END * self.scale);
        }
        let width = size_of(&thumbnail).map_or(0, |(width, _)| width);
        Some(Scaled {
            framing: *framing,
            pixels,
            is_coarse: width < framing.size.0.min(entry.width) * 9 / 10,
        })
    }

    fn make_picture(
        &mut self,
        canvas: &Canvas,
        entry: &Entry,
        framing: &Framing,
    ) -> Option<ListPicture> {
        let prepared = self.prepared.remove(&entry.id);
        let scaled = match prepared.filter(|scaled| scaled.framing == *framing) {
            Some(scaled) => scaled,
            None => self.scale_picture(entry, framing)?,
        };
        let bitmap = canvas.create_bitmap(&scaled.pixels).ok()?;
        let mut awaits = None;
        // Thumbnails of long pictures are too narrow, so the original replaces them soon.
        if scaled.is_coarse {
            let original = match entry.kind {
                Kind::Files => Original::File(PathBuf::from(&entry.preview)),
                _ => Original::Stored(entry.id),
            };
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
        // The one that is searched for stands for all of them.
        let found = self.found_files.get(&entry.id).cloned();
        let found = found.as_deref();
        let others = entry.preview.lines().map(Path::new);
        let others = others.filter(|file| Some(*file) != found);
        let files: Vec<&Path> = found.into_iter().chain(others).take(2).collect();
        let Some(first) = files.first() else { return };
        self.draw_file_tile(canvas, &files, tile, missing);
        let first = file_name(first);
        // What follows the name stays visible however long that is, and beside the buttons.
        let mut parts = Vec::new();
        if entry.length > 1 {
            let count = format!(" 等 {} 个文件", entry.length);
            parts.push((count, Style::Body, theme.secondary));
        }
        if missing {
            parts.push(("  已失效".to_owned(), Style::Caption, theme.danger));
        }
        let widths = parts
            .iter()
            .map(|(text, style, _)| canvas.layout(text, *style, 200.0, 1).width);
        let widths: Vec<f32> = widths.collect();
        let room = name.width - widths.iter().sum::<f32>();
        let space = rect(name.x, name.y, room, name.height);
        let terms = self.terms_in(entry.id);
        let mut x = name.x + self.draw_found(canvas, terms, &first, Style::Body, space, color);
        for ((text, style, color), width) in parts.iter().zip(widths) {
            let area = rect(x, name.y, width + 2.0, name.height);
            canvas.text(text, *style, area, Align::Start, *color);
            x += width;
        }
    }

    /// The icon of a file on a tile, or those of two files, one behind the other.
    pub fn draw_file_tile(
        &mut self,
        canvas: &mut Canvas,
        files: &[&Path],
        tile: Rect,
        missing: bool,
    ) {
        canvas.fill(tile, self.theme.tile, self.theme.well);
        let opacity = canvas.opacity;
        canvas.opacity *= if missing { 0.45 } else { 1.0 };
        match files {
            [file] => self.draw_file_icon(canvas, file, tile.inset(4.0)),
            [first, second, ..] => {
                let icon = rect(tile.x + 3.0, tile.y + 3.0, 21.0, 21.0);
                self.draw_file_icon(canvas, second, icon.offset(9.0, 0.0));
                self.draw_file_icon(canvas, first, icon.offset(0.0, 9.0));
            }
            [] => {}
        }
        canvas.opacity = opacity;
    }

    /// The icon of the site that a link leads to, or a letter as long as there is none.
    pub fn draw_site(
        &mut self,
        canvas: &mut Canvas,
        link: &str,
        tile: Rect,
        (corner, style): (f32, Style),
    ) {
        let theme = self.theme;
        let Some(icon) = self.site_icon(canvas, link) else {
            canvas.fill(tile, corner, theme.tinted);
            let letter = site_letter(split_link(link).0);
            canvas.text(&letter, style, tile, Align::Center, theme.accent);
            return;
        };
        // A dark sign in the dark could not be seen, nor could a white one on a light panel.
        let back = match icon.light {
            Some(..0.4) if theme.dark => Color::hex(0xffffff).alpha(0.88),
            Some(0.85..) if !theme.dark => Color::hex(0x30343c),
            _ => theme.tinted,
        };
        canvas.fill(tile, corner, back);
        let size = unsafe { icon.bitmap.GetSize() };
        let snap = |value: f32| (value * self.scale).round() / self.scale;
        let factor = snap(tile.width * 0.56) / size.width.max(size.height);
        let (width, height) = (size.width * factor, size.height * factor);
        let area = rect(
            snap(tile.x + (tile.width - width) / 2.0),
            snap(tile.y + (tile.height - height) / 2.0),
            width,
            height,
        );
        let corner = if icon.light.is_none() {
            width * 0.2
        } else {
            0.0
        };
        canvas.bitmap(&icon.bitmap, area, corner);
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

    /// The icon of the source, the time and what is worth knowing, in one quiet line. From `end` on
    /// it is covered by the buttons. `active` is 0 to 1 while the entry has them. The same few names
    /// under all entries would be louder than what was copied, so the source is only an icon
    /// otherwise.
    fn draw_details(
        &mut self,
        canvas: &mut Canvas,
        entry: &Entry,
        area: Rect,
        (end, kept): (f32, f32),
        (extra, missing, file): (&str, &str, Option<String>),
        active: f32,
    ) {
        let theme = self.theme;
        let terms = self.terms_in(entry.id).to_vec();
        // Shown by all entries with a program, so that their texts begin at the same place.
        let icon = entry.source.map(|id| self.source_icon(canvas, id));
        let (copied, now) = (local_time(entry.time), local_time(now_ms()));
        let time = describe_time(copied, now);
        let day = describe_day(copied, now);
        let file = file.unwrap_or_default();
        let text = |fact: Fact| match fact {
            Fact::Icon => "",
            Fact::Time => &time,
            Fact::Day => &day,
            Fact::Missing => missing,
            Fact::File => &file,
            Fact::Extra => extra,
            Fact::Mark if entry.rich => "富文本",
            Fact::Mark | Fact::Tags => "",
        };
        let tags = self.labels(canvas, entry);
        let tag_widths: Vec<f32> = tags.iter().map(|tag| tag.width).collect();
        let least_tags = least_width(&tag_widths);
        let mut width = |fact: Fact| match fact {
            Fact::Icon if icon.is_some() => SOURCE_ICON,
            Fact::Tags => whole_width(&tag_widths),
            _ if text(fact).is_empty() => 0.0,
            Fact::Mark => canvas.layout(text(fact), Style::Caption, 1000.0, 1).width + 10.0,
            _ => canvas.layout(text(fact), Style::Caption, 1000.0, 1).width,
        };
        let widths = Fact::ALL.map(|fact| (fact, width(fact)));
        let is_found = !find_terms(&file, &terms).is_empty();
        let resting = arrange(&widths, end - area.x, is_found, least_tags);
        // Beside the buttons there may be less space.
        let space = (kept - 1.0).min(end) - area.x;
        let beside = arrange(&widths, space, is_found, least_tags);

        // On the color of the selection it needs more strength.
        let is_chosen = self
            .selected_entry()
            .is_some_and(|other| other.id == entry.id);
        let faint = if is_chosen || self.mark_of(entry.id).is_some() {
            theme.secondary
        } else {
            theme.tertiary
        };
        let opacity = canvas.opacity;
        let middle = area.y + area.height / 2.0;
        let both = |place: &Place| beside.contains(place);
        let places = resting
            .iter()
            .map(|place| (place, if both(place) { 1.0 } else { 1.0 - active }))
            .chain(
                beside
                    .iter()
                    .filter(|place| !resting.contains(place))
                    .map(|place| (place, active)),
            );
        for (place, strength) in places.filter(|(_, strength)| *strength > 0.0) {
            canvas.opacity = opacity * strength;
            let x = area.x + place.x;
            if place.has_dot {
                draw_dot(
                    canvas,
                    x - BETWEEN_FACTS / 2.0 - 1.0,
                    middle,
                    theme.tertiary,
                );
            }
            let color = match place.fact {
                Fact::Icon => {
                    let area = rect(x, area.y, SOURCE_ICON, SOURCE_ICON);
                    match icon.iter().flatten().next() {
                        Some(icon) => canvas.bitmap(icon, canvas.snap(area), 0.0),
                        None => canvas.icon(Icon::File, SOURCE_ICON, area, theme.icon),
                    }
                    self.offer_source(canvas, entry, area.inset(-4.0));
                    continue;
                }
                Fact::Mark => {
                    let mark = canvas.snap(rect(x, area.y - 1.0, place.width, 18.0));
                    canvas.fill(mark, 4.0, theme.tinted.fade(1.5));
                    // In the dark, blue on blue is hard to read.
                    let color = if theme.dark { theme.text } else { theme.accent };
                    canvas.text(text(place.fact), Style::Caption, mark, Align::Center, color);
                    continue;
                }
                Fact::Tags => {
                    let line = rect(x, area.y, place.width, area.height);
                    // Those that fade out are not there any more.
                    let can_click = strength > 0.5;
                    self.draw_labels(canvas, entry.id, &tags, line, can_click);
                    continue;
                }
                Fact::Missing => theme.danger,
                Fact::Time | Fact::Day => theme.secondary,
                Fact::File | Fact::Extra => faint,
            };
            let width = place.width + 1.0;
            let mut text = text(place.fact).to_owned();
            let mut found = Vec::new();
            if place.fact == Fact::File {
                text = show_found(&text, &terms, |text| {
                    canvas.layout(text, Style::Caption, 5000.0, 1).width <= width
                });
                found = find_terms(&text, &terms);
            }
            let layout = canvas.layout_with(&text, Style::Caption, width, 1, &found);
            canvas.mark(&layout, x, area.y, &found, theme.found);
            canvas.draw_layout(&layout, x, area.y, color);
        }
        canvas.opacity = opacity;
    }

    /// Tells which program an entry comes from. A click shows what else does.
    pub fn offer_source(&mut self, canvas: &Canvas, entry: &Entry, area: Rect) {
        let Some(id) = entry.source else { return };
        let name = self.source_name(id);
        // On the page where an entry is changed, a click would leave that. While several are being
        // chosen, it means the entry.
        let is_button = match self.view {
            View::List => !self.is_marking(),
            view => view == View::Preview,
        };
        if !is_button {
            return self.explain(canvas, area, name);
        }
        let is_only = self.filter == Filter::Source(id);
        let tip = if is_only {
            "显示全部条目".to_owned()
        } else {
            format!("只看 {name}")
        };
        self.explain(canvas, area, tip);
        self.on_click(canvas, area, Action::OnlySource(id));
    }

    pub fn source_name(&self, id: i64) -> String {
        let source = self.sources.get(&id);
        source.map_or_else(String::new, |source| source.name.clone())
    }

    /// The tags of an entry. Those that were searched for are first, where they are always seen.
    fn labels(&self, canvas: &mut Canvas, entry: &Entry) -> Vec<Label> {
        let mut labels = Vec::new();
        let terms = tag_terms(self.terms_in(entry.id));
        for tag in self.tags.iter().filter(|tag| entry.tags.contains(&tag.id)) {
            let text = format!("#{}", tag.name);
            // A long name ends with a whole letter, which leaves less than there is space for.
            let most = MOST_TAG - 10.0;
            let width = canvas.layout(&text, Style::Caption, most, 1).width + 10.0;
            labels.push(Label {
                tag: tag.id,
                width,
                hue: tag.hue,
                is_found: !find_terms(&text, &terms).is_empty(),
                text,
            });
        }
        labels.sort_by_key(|label| !label.is_found);
        labels
    }

    /// As many tags as fit into `line`, and how many others there are. A click shows what else has
    /// the same tag.
    fn draw_labels(
        &mut self,
        canvas: &mut Canvas,
        entry: i64,
        labels: &[Label],
        line: Rect,
        can_click: bool,
    ) {
        let theme = self.theme;
        let chosen = self.selected_entry().filter(|_| self.view == View::List);
        let is_chosen = chosen.is_some_and(|chosen| chosen.id == entry);
        let widths: Vec<f32> = labels.iter().map(|label| label.width).collect();
        let widths = fit_tags(&widths, line.width);
        let mut x = line.x;
        for (label, width) in labels.iter().zip(&widths) {
            let name = canvas.layout(&label.text, Style::Caption, width - 9.0, 1);
            let width = width.min(name.width + 10.0);
            let area = canvas.snap(rect(x, line.y - 1.0, width, 18.0));
            let mut hover = 0.0;
            if can_click {
                hover = self.hover(canvas, ("tag", entry, label.tag), area);
                let tip = if self.filter == Filter::Tag(label.tag) {
                    "显示全部条目".to_owned()
                } else {
                    format!("只看 {}", label.text)
                };
                self.explain(canvas, area, tip);
                self.on_click(canvas, area, Action::OnlyTag(label.tag));
            }
            let paint = theme.tag(label.hue);
            canvas.fill(area, 4.0, paint.fill.mix(paint.dot, 0.3 * hover));
            if label.is_found {
                canvas.stroke(area, 4.0, paint.ink.fade(0.8), canvas.crisp(1.2));
            } else if is_chosen {
                // Blue on the blue of the selection would have no edge.
                canvas.stroke(area, 4.0, paint.dot.fade(0.45), 1.0);
            }
            let text = rect(area.x + 5.0, area.y, area.width - 9.0, area.height);
            canvas.text(&label.text, Style::Caption, text, Align::Start, paint.ink);
            x += width + BETWEEN_TAGS;
        }
        let hidden = labels.len() - widths.len();
        if hidden > 0 {
            let area = rect(x, line.y, more_width(hidden), line.height);
            let names: Vec<&str> = labels[widths.len()..]
                .iter()
                .map(|label| label.text.as_str())
                .collect();
            let mut color = theme.secondary;
            if can_click {
                let hover = self.hover(canvas, ("tags", entry), area);
                color = color.mix(theme.lit, hover);
                self.explain(canvas, area, names.join("  "));
                self.on_click(canvas, area, Action::TagsMenu(entry));
            }
            let more = format!("+{hidden}");
            canvas.text(&more, Style::Caption, area, Align::Start, color);
        }
    }

    /// The tags of an entry in the header of its page, if there is enough space for them.
    pub fn draw_tags(&mut self, canvas: &mut Canvas, entry: &Entry, line: Rect) {
        let labels = self.labels(canvas, entry);
        if !labels.is_empty() {
            // A click would leave the page on which an entry is changed.
            let can_click = self.view == View::Preview;
            self.draw_labels(canvas, entry.id, &labels, line, can_click);
        }
    }

    /// The least space that the tags of an entry need behind something else, or none without tags.
    pub fn space_for_tags(&self, canvas: &mut Canvas, entry: &Entry) -> f32 {
        let labels = self.labels(canvas, entry);
        let widths: Vec<f32> = labels.iter().map(|label| label.width).collect();
        match least_width(&widths) {
            0.0 => 0.0,
            least => BESIDE_MARK + least,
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
        number: Option<(usize, bool)>,
    ) {
        let theme = self.theme;
        let star = rect(area.x - 20.5, area.y - 6.0, BUTTON, 28.0);
        if let Some((number, selected)) = number {
            let number = number.to_string();
            // In the place of the star, so that nothing moves.
            let key = rect(area.x - 21.0, area.y - 1.0, 21.0, 18.0);
            if selected {
                canvas.fill(key, 4.0, theme.primary);
                let color = theme.on_primary;
                canvas.text(&number, Style::Caption, key, Align::Center, color);
            } else {
                // Together with its edge it is as large as the blue one.
                let middle = key.y + key.height / 2.0;
                self.draw_keys(canvas, &[&number], key.right() - 1.0, middle, 16.0);
            }
            return;
        }
        let pin = star.offset(-BUTTON, 0.0);
        let opacity = canvas.opacity;
        canvas.opacity *= active;
        if active > 0.3 {
            let id = entry.id;
            // Keys always refer to the entry that is chosen.
            let is_chosen = self.selected_entry().is_some_and(|entry| entry.id == id);
            let mut buttons = vec![
                (Icon::More, "更多", Action::EntryMenu(id)),
                (Icon::Delete, "删除\tDelete", Action::Delete(id)),
                (Icon::Preview, "预览\tTab", Action::OpenPreview(id)),
            ];
            if can_change(entry) {
                buttons.push((Icon::Change, "修改\tCtrl+E", Action::Change(id)));
            }
            let mut start = pin.x;
            for (icon, tip, action) in buttons {
                start -= BUTTON;
                let (name, _) = tip.split_once('\t').unwrap_or((tip, ""));
                let tip = if is_chosen { tip } else { name };
                let area = rect(start, star.y, BUTTON, star.height);
                self.draw_icon_button(canvas, id, area, icon, tip, action);
            }
        }
        // These two stay visible while they are on.
        let strength = |on: bool| if on { opacity } else { opacity * active };
        if entry.pinned || active > 0.3 {
            canvas.opacity = strength(entry.pinned);
            self.draw_pin(canvas, pin, entry.id, entry.pinned);
        }
        if entry.favorite || active > 0.3 {
            canvas.opacity = strength(entry.favorite);
            self.draw_star(canvas, star, entry.id, entry.favorite);
        }
        canvas.opacity = opacity;
    }
}

/// Long pictures begin at the top and are cut off below.
fn is_long(entry: &Entry) -> bool {
    (entry.width as f32) < 0.45 * entry.height as f32
}

/// Lets the last rows of a picture turn into the color at its lower edge, so that no line of text
/// is cut in half and the picture is seen to go on.
fn fade_out(pixels: &mut Pixels, rows: f32) {
    let (width, height) = (pixels.width as usize, pixels.height as f32);
    let Some(last) = pixels.data.rchunks_exact(width.max(1) * 4).next() else {
        return;
    };
    // The one in the middle is the color of the page, even where the edge cuts through a text.
    let edge: [f32; 4] = std::array::from_fn(|channel| {
        let mut values: Vec<u8> = last.iter().skip(channel).step_by(4).copied().collect();
        values.sort_unstable();
        f32::from(values[width / 2])
    });
    for (index, row) in pixels.data.chunks_exact_mut(width * 4).enumerate() {
        let left = ((height - index as f32 - 0.5) / rows).min(1.0);
        if left < 1.0 {
            for (index, channel) in row.iter_mut().enumerate() {
                let edge = edge[index % 4];
                *channel = (edge + (f32::from(*channel) - edge) * left).round() as u8;
            }
        }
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
pub fn site_letter(site: &str) -> String {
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

/// The day without the clock, and without the year if that is the current one. Nothing for today.
pub fn describe_day(time: SYSTEMTIME, now: SYSTEMTIME) -> String {
    match day(&now) - day(&time) {
        0 => String::new(),
        1 => "昨天".to_owned(),
        _ if time.wYear == now.wYear => format!("{}月{}日", time.wMonth, time.wDay),
        _ => format!("{}年{}月{}日", time.wYear, time.wMonth, time.wDay),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clipboard::picture_from_pixels;
    use crate::store::Kind;
    use crate::ui::app::tests::{add_text, hidden_canvas, plain_app};
    use crate::win::with_private_clipboard;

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
    fn the_program_and_the_mark_always_stay() {
        use Fact::{Day, Extra, Icon, Mark, Time};
        let widths = |time: f32, day: f32| {
            [
                (Icon, 16.0),
                (Time, time),
                (Day, day),
                (Extra, 25.0),
                (Mark, 46.0),
            ]
        };
        let facts = |widths: &[(Fact, f32)], space: f32| -> Vec<Fact> {
            let places = arrange(widths, space, false, 0.0);
            let end = places.last().map_or(0.0, |place| place.x + place.width);
            assert!(end <= space, "{end} > {space}");
            places.iter().map(|place| place.fact).collect()
        };
        let today = widths(31.0, 0.0);
        assert_eq!(facts(&today, 300.0), [Icon, Time, Extra, Mark]);
        assert_eq!(facts(&today, 120.0), [Icon, Time, Mark]);
        assert_eq!(facts(&today, 80.0), [Icon, Mark]);
        // Beside the buttons there is seldom enough space for a whole date.
        let earlier = widths(127.0, 52.0);
        assert_eq!(facts(&earlier, 203.0), [Icon, Time, Mark]);
        assert_eq!(facts(&earlier, 155.0), [Icon, Day, Mark]);
        assert_eq!(facts(&earlier, 115.0), [Icon, Mark]);
    }

    #[test]
    fn the_size_of_a_picture_makes_room_for_the_name_of_its_file() {
        let widths = |time: f32, day: f32| {
            [
                (Fact::Icon, 16.0),
                (Fact::Time, time),
                (Fact::Day, day),
                (Fact::File, 150.0),
                (Fact::Extra, 62.0),
            ]
        };
        let last = |widths: &[(Fact, f32)], space: f32, is_found: bool| {
            let places = arrange(widths, space, is_found, 0.0);
            let last = places.last().unwrap();
            assert!(last.x + last.width <= space);
            (places.len(), last.fact, last.width)
        };
        let today = widths(31.0, 0.0);
        assert_eq!(last(&today, 300.0, false), (4, Fact::Extra, 62.0));
        assert_eq!(last(&today, 220.0, false), (3, Fact::File, 150.0));
        // The name is cut off as long as enough of it is left.
        assert_eq!(last(&today, 165.0, false), (3, Fact::File, 100.0));
        assert_eq!(last(&today, 150.0, false), (2, Fact::Time, 31.0));
        // What is searched for is worth more than the time.
        assert_eq!(last(&today, 150.0, true), (2, Fact::File, 128.0));
        assert_eq!(last(&today, 90.0, true), (2, Fact::File, 68.0));
        // The name says more than the clock of a day that is over.
        let earlier = widths(127.0, 52.0);
        assert_eq!(last(&earlier, 203.0, false), (3, Fact::File, 117.0));
        let places = arrange(&earlier, 203.0, false, 0.0);
        assert_eq!(places[1].fact, Fact::Day);
        assert_eq!(last(&earlier, 160.0, false), (2, Fact::Time, 127.0));
        assert_eq!(last(&earlier, 160.0, true), (2, Fact::File, 138.0));
    }

    #[test]
    fn tags_get_narrower_before_the_time_is_left_out() {
        use Fact::{Day, Extra, File, Icon, Tags, Time};
        let last = |widths: &[(Fact, f32)], space: f32, is_found: bool| {
            let places = arrange(widths, space, is_found, 62.0);
            let mut end = 0.0;
            for place in &places {
                assert!(place.x >= end && !(place.fact == Tags && place.has_dot));
                end = place.x + place.width;
            }
            assert!(end <= space + 0.01, "{end} > {space}");
            let facts: Vec<_> = places.iter().map(|place| place.fact).collect();
            (facts, places.last().unwrap().width)
        };
        let widths = |time: f32, day: f32, file: f32| {
            [
                (Icon, 16.0),
                (Time, time),
                (Day, day),
                (File, file),
                (Extra, 25.0),
                (Tags, 90.0),
            ]
        };
        let today = widths(31.0, 0.0, 0.0);
        assert_eq!(
            last(&today, 190.0, false),
            (vec![Icon, Time, Extra, Tags], 90.0)
        );
        assert_eq!(last(&today, 180.0, false), (vec![Icon, Time, Tags], 90.0));
        assert_eq!(last(&today, 125.0, false), (vec![Icon, Time, Tags], 65.0));
        assert_eq!(last(&today, 115.0, false), (vec![Icon, Tags], 90.0));
        assert_eq!(last(&today, 88.0, false), (vec![Icon, Tags], 66.0));
        assert_eq!(last(&today, 80.0, false), (vec![Icon], 16.0));
        let earlier = widths(127.0, 52.0, 0.0);
        assert_eq!(last(&earlier, 250.0, false), (vec![Icon, Time, Tags], 90.0));
        assert_eq!(last(&earlier, 200.0, false), (vec![Icon, Day, Tags], 90.0));
        assert_eq!(last(&earlier, 160.0, false), (vec![Icon, Day, Tags], 79.0));
        // The name of a file is cut off first, and is also the first to go.
        let file = widths(31.0, 0.0, 150.0);
        let whole = vec![Icon, Time, File, Tags];
        assert_eq!(last(&file, 320.0, false), (whole.clone(), 90.0));
        assert_eq!(last(&file, 290.0, false), (whole.clone(), 90.0));
        assert_eq!(last(&file, 240.0, false), (whole, 62.0));
        assert_eq!(last(&file, 200.0, false), (vec![Icon, Time, Tags], 90.0));
        assert_eq!(last(&file, 200.0, true), (vec![Icon, File, Tags], 62.0));
    }

    #[test]
    fn tags_that_do_not_fit_are_counted() {
        let widths = [50.0, 60.0, 70.0];
        assert_eq!(whole_width(&widths), 188.0);
        assert_eq!(fit_tags(&widths, 188.0), widths);
        assert_eq!(fit_tags(&widths, 187.0), [50.0, 60.0]);
        assert_eq!(fit_tags(&widths, 100.0), [50.0]);
        assert_eq!(fit_tags(&widths, least_width(&widths)), [LEAST_TAG]);
        assert_eq!(fit_tags(&widths[..1], 45.0), [45.0]);
        assert_eq!(least_width(&[30.0]), 30.0);
        // Two digits need more space than one.
        let many = [50.0; 12];
        assert_eq!(fit_tags(&many, 72.0), [43.0]);
        assert_eq!(fit_tags(&many, least_width(&many)), [LEAST_TAG]);
        assert!(fit_tags(&[], 100.0).is_empty() && least_width(&[]) == 0.0);
    }

    #[test]
    fn long_pictures_end_in_the_color_of_their_page() {
        let (page, letter) = ([250, 250, 250, 255], [10, 10, 10, 255]);
        let row = [page, letter, page, page].concat();
        let mut pixels = Pixels {
            width: 4,
            height: 40,
            data: row.repeat(40),
        };
        fade_out(&mut pixels, 10.0);
        assert_eq!(pixels.data[..16], row);
        assert_eq!(pixels.data[29 * 16..30 * 16], row);
        let end = &pixels.data[39 * 16..];
        assert_eq!(end[..4], page);
        assert!(end[4] > 220 && end[7] == 255);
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
    fn the_pictures_of_the_first_frame_are_made_before_it() {
        with_private_clipboard(|window| {
            let mut app = plain_app("app-prepared", window);
            // The last ones come first: they lie below what is visible.
            let sizes = [(700, 400), (640, 360), (500, 2000), (24, 24), (900, 300)];
            for (time, (width, height)) in (2..).zip(sizes) {
                let pixels = Pixels {
                    width,
                    height,
                    data: vec![200; (width * height * 4) as usize],
                };
                let entry = picture_from_pixels(pixels, app.store.key()).unwrap();
                let limit = app.settings.limit();
                app.store.add(&entry, None, time, limit).unwrap().unwrap();
                add_text(&mut app, &format!("text {time}"), time);
            }
            app.load().unwrap();
            app.prepare_pictures();
            let prepared: Vec<i64> = app.prepared.keys().copied().collect();
            assert!((2..sizes.len()).contains(&prepared.len()), "{prepared:?}");
            app.draw(&mut hidden_canvas()).unwrap();
            assert!(app.prepared.is_empty());
            for entry in &app.entries {
                let is_shown = app.pictures.get(&entry.id).is_some();
                assert_eq!(is_shown, prepared.contains(&entry.id), "{}", entry.id);
            }
        });
    }

    #[test]
    fn what_a_table_hides_is_found_in_its_words() {
        with_private_clipboard(|window| {
            let mut app = plain_app("app-table-search", window);
            let mut canvas = hidden_canvas();
            let rows: Vec<_> = (0..12).map(|row| format!("第{row}行\t值{row}")).collect();
            let id = add_text(&mut app, &rows.join("\r\n"), 2);
            let mut is_table = |term: &str| {
                app.terms = vec![term.to_owned()];
                let entry = app.entry(id).unwrap().clone();
                matches!(app.look(&mut canvas, &entry), Look::Table(_))
            };
            assert!(is_table("第1行") && is_table("excel"));
            assert!(!is_table("值11"));
        });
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
            pinned: false,
            length: 0,
            width,
            height,
            rich: false,
            size: 0,
            preview: String::new(),
            groups: Vec::new(),
            tags: Vec::new(),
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
                assert!((TILE..=MAX_PICTURE).contains(&frame), "{width}x{height}");
                assert!(x + w <= size.0 && y + h <= size.1, "{width}x{height}");
                assert!(w as f32 <= space * scale + 1.0);
                assert!(h as f32 <= frame * scale + 1.0);
            }
        }
        assert!(!framing(1920, 1080, 336.0, 1.0).floating);
        assert!(!framing(720, 5200, 336.0, 1.0).floating);
        assert!(framing(900, 900, 336.0, 1.0).floating);
        // Icons are shown beside their name, but not parts of a screenshot.
        for ((width, height), is_tile) in [
            ((320, 320), true),
            ((16, 16), true),
            ((900, 900), false),
            ((300, 60), false),
            ((480, 300), false),
        ] {
            let framing = framing(width, height, 336.0, 1.0);
            assert_eq!(framing.is_tile, is_tile, "{width}x{height}");
        }
        // Not read yet: as high as a screenshot.
        let unknown = framing(0, 0, 336.0, 1.0).height;
        assert_eq!(unknown, framing(1920, 1080, 336.0, 1.0).height);
    }
}
