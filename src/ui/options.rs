//! The settings page.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;
use windows::core::{HSTRING, Interface, PCWSTR, w};

use super::app::{Action, App, Focus, View};
use super::canvas::{Align, BOTTOM_FADE, Canvas, Color, Edge, Rect, Style, TOP_FADE, rect};
use super::field::Field;
use super::icons::Icon;
use super::liquid::Glass;
use super::list::local_time;
use super::loader::{Done, Request};
use super::motion::SMOOTH;
use super::overlay::{Dialog, DialogKind, MenuItem};
use super::preview::{format_size, shorten_path};
use super::sample;
use super::theme::Theme as Colors;
use super::widgets::{Button, CARET, KNOB, MARGIN, Tab, keys_width};
use super::{KeyPress, LOADED};
use crate::settings::{Material, PanelSize, Settings, Shortcut, Theme};
use crate::store::backup::{self, Restored};
use crate::store::{self, Limit, Store};
use crate::system::WinV;
use crate::win::{self, Lock, Result};
use crate::{recorder, system};

const ROW: f32 = 56.0;
const GAP: f32 = 6.0;
const PADDING: f32 = 14.0;
/// Height of the pictures of choices.
const CARD: f32 = sample::HEIGHT;
/// Height of the rows that explain keys.
const KEY_ROW: f32 = 26.0;
/// Buttons within a row.
const SMALL: f32 = 32.0;
/// Height of the name of the program at the end of the last page.
const NAMEPLATE: f32 = 34.0;
/// The page of the project.
const PROJECT: &str = env!("CARGO_PKG_REPOSITORY");

/// Parts of the settings, one tab each.
#[derive(Clone, Copy, Debug, PartialEq, Hash)]
pub enum Page {
    Appearance,
    Shortcuts,
    History,
    System,
}

const PAGES: [(&str, Page); 4] = [
    ("外观", Page::Appearance),
    ("快捷键", Page::Shortcuts),
    ("记录", Page::History),
    ("系统", Page::System),
];

/// Keys that work in the panel and what they do.
const KEYS: [(&[&str], &str); 13] = [
    (&["↑", "↓"], "选择"),
    (&["←", "→"], "切换类型、分组和标签"),
    (&["Enter"], "粘贴"),
    (&["Shift", "Enter"], "粘贴为纯文本"),
    (&["Ctrl", "1–9"], "按序号粘贴"),
    (&["Shift", "↑↓"], "选择多项"),
    (&["Tab"], "预览"),
    (&["Ctrl", "E"], "修改"),
    (&["Ctrl", "D"], "收藏"),
    (&["Ctrl", "P"], "置顶"),
    (&["Ctrl", "T"], "标签"),
    (&["Ctrl", "G"], "查看前后的条目"),
    (&["Delete"], "删除"),
];

#[derive(Clone, Debug, PartialEq)]
pub enum Choice {
    Page(Page),
    Pause,
    ClearHistory,
    /// Opens the list of programs that can be excluded.
    AddExcluded,
    Exclude(PathBuf),
    BrowseExcluded,
    Include(PathBuf),
    WinV,
    Record(Recording),
    Material(Material),
    Tint,
    Theme(Theme),
    ResetSize,
    AtCaret,
    SiteIcons,
    WebPictures,
    ClearSiteIcons,
    Autostart,
    Admin,
    TrayIcon,
    MoveData,
    OpenData,
    Backup,
    Restore,
    OpenProject,
    Welcome(bool),
}

/// The shortcut that is being changed.
#[derive(Clone, Copy, Debug, PartialEq, Hash)]
pub enum Recording {
    Panel,
    Sequence,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Work {
    BackUp,
    Restore,
}

pub struct Options {
    pub page: Page,
    pub scroll: f32,
    pub height: f32,
    pub max_count: Field,
    pub max_space: Field,
    pub max_icons: Field,
    pub recording: Option<Recording>,
    /// Number of icons of sites and how much space they take.
    site_icons: (i64, i64),
    /// The backup that a password is asked for.
    backup: PathBuf,
    /// While one is written or restored: which of these, and how many percent are done.
    work: Option<(Work, Arc<AtomicU32>)>,
    /// How much of the history should stay after that.
    pub limit: Option<Limit>,
    /// Track of the tint slider in window coordinates.
    slider: Rect,
}

/// Name of the setting with the limits that count again after a restore.
const LIMIT_BEFORE: &str = "limit_before_restore";

impl Options {
    pub fn new(settings: &Settings) -> Self {
        Self {
            page: Page::Appearance,
            scroll: 0.0,
            height: 0.0,
            max_count: Field::with_text(&settings.max_count.to_string()),
            max_space: Field::with_text(&format_amount(settings.max_bytes, GIGABYTE)),
            max_icons: Field::with_text(&format_amount(settings.max_icon_bytes, MEGABYTE)),
            recording: None,
            site_icons: (0, 0),
            backup: PathBuf::new(),
            work: None,
            limit: None,
            slider: Rect::default(),
        }
    }

    pub fn tint_at(&self, x: f32) -> f32 {
        ((x - self.slider.x) / self.slider.width.max(1.0)).clamp(0.0, 1.0)
    }
}

const MEGABYTE: i64 = 1 << 20;
const GIGABYTE: i64 = 1 << 30;

/// The next larger amount that is so many times `step`.
fn whole(amount: i64, step: i64) -> i64 {
    (amount + step - 1) / step * step
}

fn format_amount(bytes: i64, unit: i64) -> String {
    let text = format!("{:.2}", bytes as f64 / unit as f64);
    text.trim_end_matches('0').trim_end_matches('.').to_owned()
}

/// `None` if the text is not a usable amount.
fn parse_amount(text: &str, unit: i64) -> Option<i64> {
    let amount: f64 = text.trim().replace(['，', ','], ".").parse().ok()?;
    (0.01..=1024.0)
        .contains(&amount)
        .then_some((amount * unit as f64) as i64)
}

pub fn shortcut_name(shortcut: Shortcut) -> String {
    shortcut_keys(shortcut).join("+")
}

pub fn shortcut_keys(shortcut: Shortcut) -> Vec<String> {
    let modifiers = HOT_KEY_MODIFIERS(shortcut.modifiers);
    let mut parts: Vec<String> = [
        (MOD_CONTROL, "Ctrl"),
        (MOD_ALT, "Alt"),
        (MOD_SHIFT, "Shift"),
    ]
    .into_iter()
    .filter(|(modifier, _)| modifiers.contains(*modifier))
    .map(|(_, name)| name.to_owned())
    .collect();
    parts.push(match shortcut.key as u16 {
        key @ (0x30..=0x39 | 0x41..=0x5a) => char::from(key as u8).to_string(),
        key @ 0x70..=0x87 => format!("F{}", key - 0x6f),
        key => {
            let mut name = [0u16; 32];
            let scan = unsafe { MapVirtualKeyW(key as u32, MAPVK_VK_TO_VSC_EX) };
            let extended = if scan & 0xff00 != 0 { 1 << 24 } else { 0 };
            let code = (scan & 0xff) << 16 | extended;
            let length = unsafe { GetKeyNameTextW(code as i32, &mut name) };
            String::from_utf16_lossy(&name[..length.max(0) as usize])
        }
    });
    parts
}

impl App {
    pub fn draw_options(&mut self, canvas: &mut Canvas) {
        let theme = self.theme;
        let limit = (self.options.height - self.frame.list().height).max(0.0);
        self.options.scroll = self.options.scroll.clamp(0.0, limit);
        let page = self.options.page;
        let scroll = self
            .motion
            .follow(("options", page), self.options.scroll, SMOOTH);
        let appear = self
            .motion
            .approach(("options page", page), 0.0, 1.0, SMOOTH);

        let clip = self.clip;
        self.clip = clip.intersect(&self.frame.list());
        let opacity = canvas.opacity;
        canvas.opacity *= appear;
        canvas.clip(self.frame.list(), |canvas| {
            let y = self.frame.list().y + 2.0 - scroll + 10.0 * (1.0 - appear);
            let end = match page {
                Page::Appearance => self.draw_appearance(canvas, y),
                Page::Shortcuts => self.draw_shortcuts(canvas, y),
                Page::History => self.draw_history(canvas, y),
                Page::System => self.draw_system(canvas, y),
            };
            self.options.height = end - y + 2.0 + MARGIN;
        });
        canvas.opacity = opacity;
        let height = self.options.height;
        canvas.fade_edge(self.frame.list(), Edge::Top, TOP_FADE, scroll / 12.0);
        let below = height - self.frame.list().height - scroll;
        canvas.fade_edge(self.frame.list(), Edge::Bottom, BOTTOM_FADE, below / 12.0);
        self.draw_scrollbar(canvas, self.frame.list(), scroll, height);
        self.clip = clip;

        // Opened from the tray, there is no list to go back to, so the button closes the window.
        let mut title = rect(
            self.frame.header().x + PADDING,
            self.frame.header().y,
            200.0,
            self.frame.header().height,
        );
        if self.arguments.settings {
            let header = self.frame.header();
            let side = header.height;
            let close = rect(header.right() - side - 3.0, header.y, side, side);
            self.draw_header_button(canvas, close, Icon::Close, "关闭", Action::Close);
        } else {
            let back = self.frame.back();
            self.draw_header_button(canvas, back, Icon::Back, "返回\tEsc", Action::Back);
            title.x = back.right() + theme.beside_back();
        }
        canvas.text("设置", Style::Name, title, Align::Start, theme.text);

        let mut tabs = Vec::new();
        let mut x = self.frame.tabs().x;
        for (label, page) in PAGES {
            let width = canvas.layout(label, Style::Label, 100.0, 1).width + 2.0 * PADDING;
            tabs.push(Tab {
                label: label.to_owned(),
                area: rect(x, self.frame.tabs().y, width, self.frame.tabs().height),
                action: Action::Option(Choice::Page(page)),
                padding: PADDING,
                opens: false,
            });
            x += width + 2.0;
        }
        let chosen = PAGES.iter().position(|(_, other)| *other == page);
        self.draw_tabs(canvas, "pages", tabs, chosen.unwrap_or(0));
    }

    /// Shows the page before or after the current one.
    pub fn turn_page(&mut self, forward: bool) {
        let current = PAGES
            .iter()
            .position(|(_, page)| *page == self.options.page)
            .unwrap_or(0);
        let next = if forward {
            Some(current + 1)
        } else {
            current.checked_sub(1)
        };
        if let Some((_, page)) = next.and_then(|index| PAGES.get(index)) {
            self.choose(Choice::Page(*page));
        }
    }

    fn sheet(&self, canvas: &mut Canvas, y: f32, height: f32) -> Rect {
        let area = rect(MARGIN, y, self.frame.width - 2.0 * MARGIN, height);
        let area = canvas.snap(area);
        canvas.fill(area, self.theme.slip, self.theme.sheet);
        canvas.stroke(area, self.theme.slip, self.theme.edge, 1.0);
        area
    }

    /// The row with this index on a sheet.
    fn row(
        &self,
        canvas: &mut Canvas,
        sheet: Rect,
        index: usize,
        label: &str,
        details: &str,
    ) -> Rect {
        let theme = self.theme;
        let row = rect(sheet.x, sheet.y + ROW * index as f32, sheet.width, ROW);
        let inner = rect(row.x + PADDING, row.y, row.width - 2.0 * PADDING, ROW);
        if index > 0 {
            canvas.fill(rect(inner.x, row.y, inner.width, 1.0), 0.0, theme.divider);
        }
        let text = rect(inner.x, row.y, inner.width - 50.0, ROW);
        if details.is_empty() {
            canvas.text(label, Style::Body, text, Align::Start, theme.text);
        } else {
            let line = rect(text.x, row.y + 8.0, text.width, 20.0);
            canvas.text(label, Style::Body, line, Align::Start, theme.text);
            let line = rect(text.x, row.y + 30.0, text.width, 16.0);
            canvas.text(details, Style::Label, line, Align::Start, theme.tertiary);
        }
        row
    }

    fn draw_appearance(&mut self, canvas: &mut Canvas, y: f32) -> f32 {
        let theme = self.theme;
        let title = |canvas: &mut Canvas, y: f32, text: &str| {
            let line = rect(MARGIN + PADDING, y, 200.0, 16.0);
            canvas.text(text, Style::Label, line, Align::Start, theme.tertiary);
            y + 22.0
        };
        let y = title(canvas, y + 6.0, "主题");
        let sheet = self.sheet(canvas, y, 110.0);
        let inner = rect(sheet.x + PADDING, sheet.y, sheet.width - 2.0 * PADDING, 0.0);
        // Three choices side by side, each with a picture of it, and the others below them.
        const BESIDE: usize = 3;
        const BELOW: f32 = CARD + 40.0;
        let card = |index: usize, y: f32| {
            let width = (inner.width - 10.0 * (BESIDE - 1) as f32) / BESIDE as f32;
            let x = inner.x + (width + 10.0) * (index % BESIDE) as f32;
            rect(x, y + BELOW * (index / BESIDE) as f32, width, CARD)
        };
        for (index, (label, choice)) in [
            ("浅色", Theme::Light),
            ("深色", Theme::Dark),
            ("跟随系统", Theme::System),
        ]
        .into_iter()
        .enumerate()
        {
            let area = card(index, sheet.y + 14.0);
            // The third one is half light and half dark.
            let half = (area.width / 2.0).round();
            let (left, right) = match choice {
                Theme::Light => (area.width, 0.0),
                Theme::Dark => (0.0, area.width),
                Theme::System => (half, area.width - half),
            };
            for (x, width, dark) in [(0.0, left, false), (left, right, true)] {
                let part = rect(area.x + x, area.y, width, area.height);
                let blue = Colors::of(&self.settings, self.settings.material, dark).tinted;
                let look = (dark, blue, theme.card);
                canvas.clip(part, |canvas| draw_miniature(canvas, area, look));
            }
            let chosen = self.settings.theme == choice;
            self.draw_card(canvas, area, label, chosen, Choice::Theme(choice));
        }

        let y = title(canvas, sheet.bottom() + 14.0, "背景材质");
        let sheet = self.sheet(canvas, y, BELOW + 204.0);
        for (index, (label, choice)) in [
            ("WinUI", Material::Fluent),
            ("云母", Material::Mica),
            ("云母 Alt", Material::MicaAlt),
            ("亚克力", Material::Acrylic),
            ("液态玻璃", Material::Glass),
        ]
        .into_iter()
        .enumerate()
        {
            let area = card(index, sheet.y + 14.0);
            let samples = &mut self.samples;
            sample::draw(canvas, samples, area, choice, &self.settings, &theme);
            let chosen = self.settings.material == choice;
            self.draw_card(canvas, area, label, chosen, Choice::Material(choice));
        }

        let y = sheet.y + BELOW + 116.0;
        canvas.fill(rect(inner.x, y, inner.width, 1.0), 0.0, theme.divider);
        let y = y + 10.0;
        let tint = self.settings.tint();
        let percent = format!("{:.0}%", tint * 100.0);
        let line = rect(inner.x, y, inner.width, 20.0);
        canvas.text("着色浓度", Style::Body, line, Align::Start, theme.text);
        canvas.text(&percent, Style::Label, line, Align::End, theme.secondary);
        let track = rect(inner.x, y + 24.0, inner.width, 24.0);
        let reach = rect(
            track.x + KNOB,
            track.y,
            track.width - 2.0 * KNOB,
            track.height,
        );
        self.options.slider = reach.offset(canvas.offset().0, 0.0);
        self.draw_slider(canvas, track, tint, Action::Option(Choice::Tint));
        let line = rect(inner.x, y + 51.0, inner.width, 16.0);
        for (text, align) in [("更通透", Align::Start), ("更接近纯色", Align::End)] {
            canvas.text(text, Style::Caption, line, align, theme.tertiary);
        }

        let sheet = self.sheet(canvas, sheet.bottom() + GAP, 2.0 * ROW);
        let row = self.row(canvas, sheet, 0, "窗口大小", "拖动窗口的边或角来调整");
        let area = rect(
            inner.right() - 84.0,
            row.y + (ROW - SMALL) / 2.0,
            84.0,
            SMALL,
        );
        if self.settings.panel_size == PanelSize::default() {
            let PanelSize { width, height } = PanelSize::default();
            let size = format!("{width}×{height}");
            canvas.text(&size, Style::Label, area, Align::End, theme.secondary);
        } else {
            let action = Action::Option(Choice::ResetSize);
            self.draw_button(canvas, area, "恢复默认", Button::Plain, action);
        }
        let details = "否则在鼠标旁打开";
        let row = self.row(canvas, sheet, 1, "在输入光标旁打开", details);
        let action = Action::Option(Choice::AtCaret);
        self.draw_switch(canvas, "at caret", row, self.settings.at_caret, action);
        sheet.bottom()
    }

    /// Everything around the picture of a choice: its name and whether it is the chosen one.
    fn draw_card(
        &mut self,
        canvas: &mut Canvas,
        area: Rect,
        label: &str,
        chosen: bool,
        choice: Choice,
    ) {
        let theme = self.theme;
        let target = rect(area.x, area.y, area.width, CARD + 30.0);
        let hover = self.hover(canvas, ("card", label), target);
        let chosen = self.motion.toggle(("card", label), chosen, SMOOTH);
        canvas.stroke(area, theme.card, theme.outline.fade(1.2), 1.0);
        let (ring, round) = (area.inset(-3.0), theme.card + 3.0);
        let resting = theme.text.alpha(0.14 * hover * (1.0 - chosen));
        canvas.stroke(ring, round, resting, 1.5);
        canvas.stroke(ring, round, theme.primary.fade(chosen), 2.0);
        let color = theme
            .secondary
            .mix(theme.text, hover)
            .mix(theme.accent, chosen);
        let line = rect(area.x, area.bottom() + 7.0, area.width, 18.0);
        canvas.text(label, Style::Label, line, Align::Center, color);
        self.on_click(canvas, target, Action::Option(choice));
    }

    fn draw_shortcuts(&mut self, canvas: &mut Canvas, y: f32) -> f32 {
        let theme = self.theme;
        let sheet = self.sheet(canvas, y, 3.0 * ROW);
        let row = self.row(canvas, sheet, 0, "用 Win+V 打开面板", "");
        let action = Action::Option(Choice::WinV);
        self.draw_switch(canvas, "win v", row, self.settings.take_win_v, action);
        for (index, label, details, recording, shortcut) in [
            (
                1,
                "打开面板",
                "",
                Recording::Panel,
                self.settings.panel_shortcut,
            ),
            (
                2,
                "顺序粘贴",
                "按复制的顺序，每次粘贴一项",
                Recording::Sequence,
                self.settings.sequence_shortcut,
            ),
        ] {
            let row = self.row(canvas, sheet, index, label, details);
            let active = self.options.recording == Some(recording);
            let hover = self.hover(canvas, ("shortcut", index), row);
            let right = row.right() - PADDING;
            let middle = row.y + ROW / 2.0;
            if active {
                let text = "请按新的快捷键…";
                let width = canvas.layout(text, Style::Label, 200.0, 1).width + 24.0;
                let area = rect(right - width, middle - 16.0, width, 32.0);
                canvas.fill(area, theme.round, theme.tinted);
                canvas.stroke(area, theme.round, theme.primary, 1.5);
                canvas.text(text, Style::Label, area, Align::Center, theme.accent);
            } else {
                let keys = shortcut_keys(shortcut);
                let keys: Vec<&str> = keys.iter().map(String::as_str).collect();
                // It looks like the fields for numbers, because it can be changed as well.
                let width = keys_width(canvas, &keys, 20.0) + 14.0;
                let area = rect(right - width, middle - 16.0, width, 32.0);
                let line = theme.outline.fade(1.5).mix(theme.primary, hover);
                if theme.fluent {
                    self.draw_fluent_place(canvas, area, hover);
                } else {
                    canvas.fill(area, theme.round, theme.field);
                    canvas.stroke(area, theme.round, line, 1.0);
                }
                self.draw_keys(canvas, &keys, area.right() - 7.0, middle, 20.0);
                self.explain(canvas, row, "单击更换");
            }
            let action = Action::Option(Choice::Record(recording));
            self.on_click(canvas, row, action);
        }

        let line = rect(MARGIN + PADDING, sheet.bottom() + 12.0, 200.0, 16.0);
        let color = theme.tertiary;
        canvas.text("面板里的按键", Style::Label, line, Align::Start, color);
        let height = KEY_ROW * KEYS.len() as f32 + 12.0;
        let sheet = self.sheet(canvas, line.bottom() + 6.0, height);
        for (index, (keys, label)) in KEYS.iter().enumerate() {
            let row = rect(
                sheet.x + PADDING,
                sheet.y + 6.0 + KEY_ROW * index as f32,
                sheet.width - 2.0 * PADDING,
                KEY_ROW,
            );
            canvas.text(label, Style::Label, row, Align::Start, theme.secondary);
            self.draw_keys(canvas, keys, row.right() - 1.0, row.y + KEY_ROW / 2.0, 18.0);
        }
        sheet.bottom()
    }

    /// How many of something there are at the top of `area`, with a button to delete them and a bar
    /// that tells how much of the space is used.
    fn draw_usage(
        &mut self,
        canvas: &mut Canvas,
        area: Rect,
        name: &'static str,
        (count, text, used): (i64, &str, f32),
        (label, action): (&str, Action),
    ) {
        let theme = self.theme;
        let number = rect(area.x, area.y + 9.0, 200.0, 34.0);
        let shown = count.to_string();
        let width = canvas.text(&shown, Style::Title, number, Align::Start, theme.text);
        let button = rect(area.right() - 60.0, area.y + 11.0, 60.0, SMALL);
        // Both stand on the same line.
        let x = area.x + width + 6.0;
        let line = rect(x, area.y + 16.7, button.x - 8.0 - x, 26.0);
        canvas.text(text, Style::Label, line, Align::Start, theme.secondary);
        self.draw_button(canvas, button, label, Button::Plain, action);

        let bar = rect(area.x, area.y + 57.0, area.width, 4.0);
        // In pixels, as a share of so many would change in steps that can be seen.
        let used = bar.width * used.clamp(0.0, 1.0);
        let used = self.motion.approach(name, 0.0, used, SMOOTH);
        canvas.fill(bar, 2.0, theme.text.alpha(0.1));
        if count > 0 {
            let filled = rect(bar.x, bar.y, used.max(10.0), bar.height);
            canvas.fill(filled, 2.0, theme.primary);
        }
    }

    fn draw_history(&mut self, canvas: &mut Canvas, y: f32) -> f32 {
        let theme = self.theme;
        let usage = self.usage;
        // Two parts with a line between them.
        let sheet = self.sheet(canvas, y, 102.0 + 76.0);
        let inner = rect(
            sheet.x + PADDING,
            sheet.y,
            sheet.width - 2.0 * PADDING,
            sheet.height,
        );
        let settings = &self.settings;
        // Whichever limit is closer counts.
        let used = (usage.count as f32 / settings.max_count as f32)
            .max(usage.bytes as f32 / settings.max_bytes as f32);
        let (most, taken) = (settings.max_count, format_size(usage.bytes));
        let text = format!("/ {most} 条，占用 {taken}");
        let action = Action::Option(Choice::ClearHistory);
        let amount = (usage.count, text.as_str(), used);
        self.draw_usage(canvas, inner, "used", amount, ("清空…", action));
        let kept = format!(
            "收藏、置顶和分组里的 {} 条一直保留，共 {}",
            usage.kept_count,
            format_size(usage.kept_bytes)
        );
        let line = rect(inner.x, sheet.y + 74.0, inner.width, 16.0);
        canvas.text(&kept, Style::Label, line, Align::Start, theme.tertiary);

        let line = rect(inner.x, sheet.y + 102.0, inner.width, 1.0);
        canvas.fill(line, 0.0, theme.divider);
        let (count, bytes) = self.options.site_icons;
        let most = self.settings.max_icon_bytes;
        let (taken, limit) = (format_size(bytes), format_amount(most, MEGABYTE));
        let text = format!("个网站图标，占用 {taken} / {limit} MB");
        let action = Action::Option(Choice::ClearSiteIcons);
        let amount = (count, text.as_str(), bytes as f32 / most as f32);
        let part = rect(inner.x, line.y, inner.width, 76.0);
        self.draw_usage(canvas, part, "used by icons", amount, ("清理", action));

        let sheet = self.sheet(canvas, sheet.bottom() + GAP, 3.0 * ROW);
        for (index, label, details, focus, unit) in [
            (
                0,
                "最多保留",
                "超出后从最旧的开始清理",
                Focus::MaxCount,
                "条",
            ),
            (1, "最多占用", "两个上限，先到先算", Focus::MaxSpace, "GB"),
            (2, "图标最多占用", "", Focus::MaxIcons, "MB"),
        ] {
            let row = self.row(canvas, sheet, index, label, details);
            const FIELD: f32 = 82.0;
            let y = row.y + (ROW - 32.0) / 2.0;
            let field = rect(row.right() - PADDING - FIELD, y, FIELD, 32.0);
            // The number ends beside its unit.
            let after = canvas.layout(unit, Style::Label, FIELD, 1).width + 17.0;
            let number = self.field(focus).map(|field| field.display());
            let number = canvas.layout(&number.unwrap_or_default(), Style::Body, 1000.0, 1);
            let before = (FIELD - after - number.width - CARET).max(11.0);
            self.draw_field(canvas, focus, field, "", (before, after));
            let unit_area = rect(field.x, field.y, field.width - 11.0, field.height);
            canvas.text(unit, Style::Label, unit_area, Align::End, theme.tertiary);
        }

        let sheet = self.sheet(canvas, sheet.bottom() + GAP, ROW);
        let row = self.row(canvas, sheet, 0, "暂停记录", "");
        let action = Action::Option(Choice::Pause);
        self.draw_switch(canvas, "pause", row, self.settings.paused, action);

        let sheet = self.sheet(canvas, sheet.bottom() + GAP, 2.0 * ROW);
        let details = "向网站本身获取，不发送完整网址";
        let row = self.row(canvas, sheet, 0, "链接显示网站图标", details);
        let action = Action::Option(Choice::SiteIcons);
        self.draw_switch(canvas, "site icons", row, self.settings.site_icons, action);
        let details = "打开预览时向图片所在的网站获取";
        let row = self.row(canvas, sheet, 1, "预览显示网页图片", details);
        let action = Action::Option(Choice::WebPictures);
        let is_on = self.settings.web_pictures;
        self.draw_switch(canvas, "web pictures", row, is_on, action);

        let excluded = self.settings.excluded.clone();
        const PROGRAM: f32 = 40.0;
        let height = ROW + PROGRAM * excluded.len() as f32;
        let height = height + if excluded.is_empty() { 0.0 } else { 6.0 };
        let sheet = self.sheet(canvas, sheet.bottom() + GAP, height);
        self.row(canvas, sheet, 0, "不记录的应用", "");
        let add = rect(
            inner.right() - 60.0,
            sheet.y + (ROW - SMALL) / 2.0,
            60.0,
            SMALL,
        );
        let action = Action::Option(Choice::AddExcluded);
        self.draw_button(canvas, add, "添加…", Button::Plain, action);
        for (index, path) in excluded.into_iter().enumerate() {
            let y = sheet.y + ROW + PROGRAM * index as f32;
            let icon = rect(inner.x, y + 8.0, 24.0, 24.0);
            self.draw_file_icon(canvas, &path, icon);
            let name = win::program_name(&path);
            let label = rect(icon.right() + 10.0, y, inner.width - 80.0, PROGRAM);
            canvas.text(&name, Style::Label, label, Align::Start, theme.text);
            let remove = rect(inner.right() - 21.0, y + 6.0, 28.0, 28.0);
            let action = Action::Option(Choice::Include(path));
            self.draw_icon_button(canvas, index, remove, Icon::Close, "恢复记录", action);
        }
        sheet.bottom()
    }

    fn draw_system(&mut self, canvas: &mut Canvas, y: f32) -> f32 {
        let sheet = self.sheet(canvas, y, 3.0 * ROW);
        let row = self.row(canvas, sheet, 0, "开机自启动", "");
        let action = Action::Option(Choice::Autostart);
        self.draw_switch(canvas, "autostart", row, self.settings.autostart, action);
        let details = "这样才能粘贴到管理员权限的窗口";
        let row = self.row(canvas, sheet, 1, "以管理员身份运行", details);
        let action = Action::Option(Choice::Admin);
        self.draw_switch(canvas, "admin", row, self.settings.run_as_admin, action);
        let details = "再次运行 Xuan 也能打开面板";
        let row = self.row(canvas, sheet, 2, "隐藏托盘图标", details);
        let action = Action::Option(Choice::TrayIcon);
        let hidden = self.settings.hide_tray_icon;
        self.draw_switch(canvas, "tray icon", row, hidden, action);

        let sheet = self.sheet(canvas, sheet.bottom() + GAP, ROW + SMALL + PADDING);
        let width = self.frame.width - 2.0 * (MARGIN + PADDING);
        let folder = self.arguments.home().data();
        let folder = shorten_path(&folder, |text| {
            canvas.layout(text, Style::Label, 5000.0, 1).width <= width - 50.0
        });
        self.row(canvas, sheet, 0, "数据位置", &folder);
        let half = (sheet.width - 2.0 * PADDING - 8.0) / 2.0;
        let open = rect(sheet.x + PADDING, sheet.y + ROW, half, SMALL);
        let action = Action::Option(Choice::OpenData);
        self.draw_button(canvas, open, "打开文件夹", Button::Plain, action);
        let change = open.offset(half + 8.0, 0.0);
        let action = Action::Option(Choice::MoveData);
        self.draw_button(canvas, change, "更改位置…", Button::Plain, action);

        let sheet = self.sheet(canvas, sheet.bottom() + GAP, ROW + SMALL + PADDING);
        let details = match &self.options.work {
            None => "包括收藏、分组和标签，换电脑后也能恢复".to_owned(),
            Some((Work::BackUp, _)) => "正在备份…".to_owned(),
            Some((Work::Restore, percent)) => {
                format!("正在恢复，已完成 {}%", percent.load(Ordering::Relaxed))
            }
        };
        self.row(canvas, sheet, 0, "备份", &details);
        let left = rect(sheet.x + PADDING, sheet.y + ROW, half, SMALL);
        let right = left.offset(half + 8.0, 0.0);
        for (area, label, choice) in [
            (left, "备份…", Choice::Backup),
            (right, "恢复…", Choice::Restore),
        ] {
            let is_free = self.options.work.is_none();
            let kind = if is_free { Button::Plain } else { Button::Off };
            self.draw_button(canvas, area, label, kind, Action::Option(choice));
        }

        // At the bottom of the panel if there is room, otherwise below everything else.
        let bottom = y + self.frame.list().height - 2.0 - MARGIN;
        let top = (sheet.bottom() + 14.0).max(bottom - NAMEPLATE);
        self.draw_nameplate(canvas, top);
        top + NAMEPLATE
    }

    /// The name and version of the program. A click opens the page of the project.
    fn draw_nameplate(&mut self, canvas: &mut Canvas, y: f32) {
        const ICON: f32 = 18.0;
        const OPEN: f32 = 14.0;
        let theme = self.theme;
        let (name, version) = ("Xuan", env!("CARGO_PKG_VERSION"));
        let name_width = canvas.layout(name, Style::LabelMedium, 100.0, 1).width;
        let version_width = canvas.layout(version, Style::Label, 100.0, 1).width;
        let width = 12.0 + ICON + 8.0 + name_width + 6.0 + version_width + 8.0 + OPEN + 12.0;
        let area = rect((self.frame.width - width) / 2.0, y, width, NAMEPLATE);
        let area = canvas.snap(area);
        let action = Action::Option(Choice::OpenProject);
        let hover = self.hover(canvas, "nameplate", area);
        self.explain(canvas, area, "在 GitHub 上查看");
        let part = |x: f32, width: f32| rect(x, area.y, width, area.height);
        let icon = part(area.x + 12.0, ICON);
        let name_area = part(icon.right() + 8.0, name_width + 1.0);
        let version_area = part(name_area.x + name_width + 6.0, version_width + 1.0);
        let open = part(version_area.x + version_width + 8.0, OPEN);
        let picture = rect(icon.x, area.y + (area.height - ICON) / 2.0, ICON, ICON);
        let program = std::env::current_exe().unwrap_or_default();
        let draw = |app: &mut Self, canvas: &mut Canvas| {
            app.draw_file_icon(canvas, &program, picture);
            let color = theme.text.mix(theme.lit, hover);
            canvas.text(name, Style::LabelMedium, name_area, Align::Start, color);
            let color = theme.tertiary.mix(theme.lit, hover);
            canvas.text(version, Style::Label, version_area, Align::Start, color);
            let color = theme.icon.mix(theme.lit, hover);
            canvas.icon(Icon::Open, OPEN, open, color);
        };
        if theme.glass {
            let glass = Glass::Clear(0.6);
            let pose = self.glass_button(canvas, "nameplate", (area, true), glass, &action);
            pose.draw(canvas, |canvas| draw(self, canvas));
        } else {
            let round = if theme.fluent {
                theme.round
            } else {
                NAMEPLATE / 2.0
            };
            canvas.fill(area, round, theme.sheet);
            canvas.fill(area, round, theme.subtle.fade(hover));
            canvas.stroke(area, round, theme.edge, 1.0);
            draw(self, canvas);
        }
        self.on_click(canvas, area, action);
    }

    // ---- changes ----

    fn store_settings(&mut self) -> Result<()> {
        let limit = self.options.limit.as_ref();
        let limit = limit.map(|limit| format!("{} {}", limit.count, limit.bytes));
        let limit = limit.unwrap_or_default();
        let is_same = self.store.setting(LIMIT_BEFORE)?.unwrap_or_default() == limit;
        // To write nothing could still mean to wait for the background process.
        if is_same && self.settings == self.stored {
            return Ok(());
        }
        self.store.together(|| {
            if !is_same {
                self.store.set_setting(LIMIT_BEFORE, &limit)?;
            }
            self.settings.save_changes(&self.stored, &self.store)
        })?;
        self.stored = self.settings.clone();
        Ok(())
    }

    pub fn save_settings(&mut self) {
        let chose_pause = self.settings.paused != self.stored.paused;
        if let Err(error) = self.store_settings() {
            return self.notify(format!("无法保存设置：{error}"));
        }
        if chose_pause {
            system::reload_pause(self.settings.paused);
        } else {
            system::reload_daemon();
        }
    }

    pub fn change_tint(&mut self, tint: f32) {
        // Steps of one percent.
        self.settings.set_tint((tint * 100.0).round() / 100.0);
        self.apply_appearance();
    }

    /// Takes the limits over from their fields, or restores the fields if they make no sense.
    pub fn apply_limits(&mut self) {
        let count = self.options.max_count.text().trim().parse().ok();
        let count = count.filter(|count| (1..=1_000_000).contains(count));
        let bytes = parse_amount(&self.options.max_space.text(), GIGABYTE);
        let icons = parse_amount(&self.options.max_icons.text(), MEGABYTE);
        if count.is_none() || bytes.is_none() || icons.is_none() {
            self.notify("请输入有效的数字");
        }
        let settings = &mut self.settings;
        let old = settings.clone();
        settings.max_count = count.unwrap_or(old.max_count);
        settings.max_bytes = bytes.unwrap_or(old.max_bytes);
        settings.max_icon_bytes = icons.unwrap_or(old.max_icon_bytes);
        let fields = Options::new(settings);
        self.options.max_count = fields.max_count;
        self.options.max_space = fields.max_space;
        self.options.max_icons = fields.max_icons;
        if *settings != old {
            let (limit, icons) = (settings.limit(), settings.max_icon_bytes);
            self.save_settings();
            let _ = self.store.enforce(limit);
            let _ = self.store.limit_site_icons(icons);
            let _ = self.load();
        }
    }

    pub fn choose(&mut self, choice: Choice) {
        match choice {
            Choice::Page(page) => {
                self.set_focus(None);
                self.options.page = page;
                self.options.scroll = 0.0;
            }
            Choice::Tint => {}
            Choice::Pause => {
                self.settings.paused = !self.settings.paused;
                self.save_settings();
            }
            Choice::ClearHistory => {
                let (count, kept) = (self.usage.count, self.usage.kept_count);
                let mut message = format!("{count} 条会永久删除，无法恢复。");
                if kept > 0 {
                    message += &format!("\n收藏、置顶和分组里的 {kept} 条会保留。");
                }
                let kind = DialogKind::ClearHistory;
                let dialog = Dialog::confirm(kind, "清空历史？", &message, "清空");
                self.open_dialog(dialog.irrevocable());
            }
            Choice::AddExcluded => {
                let mut programs: Vec<_> = self
                    .sources
                    .values()
                    .filter(|source| !self.settings.excludes(&source.path))
                    .cloned()
                    .collect();
                programs.sort_by(|a, b| a.name.cmp(&b.name));
                let mut items: Vec<_> = programs
                    .iter()
                    .map(|program| {
                        let action = Action::Option(Choice::Exclude(program.path.clone()));
                        MenuItem::new(&program.name, action)
                    })
                    .collect();
                if !items.is_empty() {
                    items.push(MenuItem::separator());
                }
                let browse = Action::Option(Choice::BrowseExcluded);
                items.push(MenuItem::new("选择其他程序…", browse));
                let anchor = self.anchor_of(&Action::Option(Choice::AddExcluded));
                self.open_menu((anchor, anchor), Align::End, None, items);
            }
            Choice::Exclude(path) => {
                self.settings.excluded.push(path);
                self.save_settings();
            }
            Choice::BrowseExcluded => {
                if let Some(path) = self
                    .browse(Browse::Program)
                    .filter(|path| !self.settings.excludes(path))
                {
                    self.settings.excluded.push(path);
                    self.save_settings();
                }
            }
            Choice::Include(path) => {
                self.settings.excluded.retain(|other| *other != path);
                self.save_settings();
            }
            Choice::WinV => {
                let take = !self.settings.take_win_v;
                let title = if take {
                    "用 Win+V 打开 Xuan？"
                } else {
                    "把 Win+V 还给系统？"
                };
                let message = "需要重启资源管理器：任务栏会闪一下，打开的文件夹窗口会关闭。";
                let kind = DialogKind::RestartExplorer(take);
                self.open_dialog(Dialog::confirm(kind, title, message, "重启"));
            }
            Choice::Record(recording) => {
                self.options.recording = Some(recording);
                // Otherwise pressing a shortcut that is in use would trigger it.
                system::tell_daemon(system::SUSPEND, 0, 0);
            }
            Choice::Material(material) => {
                self.settings.material = material;
                self.apply_appearance();
                self.save_settings();
            }
            Choice::Theme(theme) => {
                self.settings.theme = theme;
                self.apply_appearance();
                self.save_settings();
            }
            Choice::ResetSize => self.reset_size(),
            Choice::AtCaret => {
                self.settings.at_caret = !self.settings.at_caret;
                self.save_settings();
            }
            Choice::SiteIcons => {
                self.settings.site_icons = !self.settings.site_icons;
                // Sites are asked again that did not answer before.
                self.forget_site_icons();
                self.save_settings();
            }
            Choice::WebPictures => {
                self.settings.web_pictures = !self.settings.web_pictures;
                self.save_settings();
            }
            Choice::ClearSiteIcons => {
                self.forget_site_icons();
                match self.store.clear_site_icons() {
                    Ok(()) => self.notify("图标缓存已清理"),
                    Err(error) => self.notify(format!("没有清理：{error}")),
                }
                self.count_site_icons();
            }
            Choice::Autostart => self.switch_autostart(),
            Choice::Admin => self.switch_admin_mode(),
            Choice::TrayIcon => {
                self.settings.hide_tray_icon = !self.settings.hide_tray_icon;
                self.save_settings();
            }
            Choice::OpenProject => {
                system::open(PROJECT);
                self.leave();
            }
            Choice::OpenData => system::open(&self.arguments.home().data().to_string_lossy()),
            Choice::Backup => {
                let day = local_time(win::now_ms());
                let name = format!("Xuan 备份 {}-{:02}-{:02}", day.wYear, day.wMonth, day.wDay);
                if let Some(file) = self.browse(Browse::NewBackup(name)) {
                    self.options.backup = file;
                    self.ask_for_password(DialogKind::Backup);
                }
            }
            Choice::Restore => {
                if let Some(file) = self.browse(Browse::Backup) {
                    self.options.backup = file;
                    self.ask_for_password(DialogKind::Restore);
                }
            }
            Choice::MoveData => {
                if let Some(folder) = self.browse(Browse::Folder) {
                    match self.move_data(&folder) {
                        Ok(()) => self.notify("数据已移到新位置"),
                        Err(error) => self.notify(format!("没有移动：{error}")),
                    }
                }
            }
            Choice::Welcome(take) => {
                self.settings.welcomed = true;
                // In administrator mode the task does that, unless the user did not permit to make it.
                let has_task = self.settings.run_as_admin && system::admin_task_exists();
                let registry = self.settings.autostart && !has_task;
                let _ = system::set_autostart(&self.arguments.install, registry);
                self.save_settings();
                if take {
                    self.switch_win_v(true);
                } else {
                    self.leave_welcome();
                    // It was taken before, by a Xuan that was removed or had another history, or by
                    // another program that is gone.
                    let otherwise = match system::win_v() {
                        WinV::Works => return,
                        WinV::Waits => "下次登录后才会恢复",
                        WinV::IsLost => "以后也一样",
                    };
                    let title = "恢复系统的 Win+V？";
                    let message = format!(
                        "现在按下去没有反应，{otherwise}。恢复需要重启资源管理器：任务栏会闪一下，打开的文件夹窗口会关闭。"
                    );
                    let kind = DialogKind::RestartExplorer(false);
                    self.open_dialog(Dialog::confirm(kind, title, &message, "重启"));
                }
            }
        }
    }

    pub fn count_site_icons(&mut self) {
        self.options.site_icons = self.store.site_icons().unwrap_or_default();
    }

    pub fn stop_recording(&mut self) {
        self.options.recording = None;
        system::reload_daemon();
    }

    pub fn record_shortcut(&mut self, press: KeyPress) {
        let KeyPress {
            key,
            shift,
            control,
            alt,
            ..
        } = press;
        if key == VK_ESCAPE {
            return self.stop_recording();
        }
        let modifier_keys = [
            VK_SHIFT,
            VK_CONTROL,
            VK_MENU,
            VK_LWIN,
            VK_RWIN,
            VK_CAPITAL,
            VK_PROCESSKEY,
        ];
        if modifier_keys.contains(&key) {
            return;
        }
        let function_key = (VK_F1.0..=VK_F24.0).contains(&key.0);
        if !control && !alt && !function_key {
            return self.notify("请和 Ctrl 或 Alt 一起按");
        }
        let mut modifiers = HOT_KEY_MODIFIERS(0);
        for (held, modifier) in [(shift, MOD_SHIFT), (control, MOD_CONTROL), (alt, MOD_ALT)] {
            if held {
                modifiers |= modifier;
            }
        }
        if key == VK_V && modifiers == MOD_CONTROL {
            // Xuan presses it itself, and would call itself again and again.
            return self.notify("Ctrl+V 用来粘贴，请换一个");
        }
        let shortcut = Shortcut {
            modifiers: modifiers.0,
            key: key.0 as u32,
        };
        let recording = self.options.recording.take();
        let (target, other, bit) = match recording {
            Some(Recording::Sequence) => (
                &mut self.settings.sequence_shortcut,
                self.settings.panel_shortcut,
                4,
            ),
            _ => (
                &mut self.settings.panel_shortcut,
                self.settings.sequence_shortcut,
                1,
            ),
        };
        if shortcut == other {
            self.notify("另一个功能正在用这个快捷键");
            system::reload_daemon();
            return;
        }
        let old = std::mem::replace(target, shortcut);
        let saved = self.store_settings().is_ok();
        // The background process tells whether Windows accepted the shortcut.
        if saved && system::reload_daemon().is_none_or(|working| working & bit != 0) {
            return;
        }
        match recording {
            Some(Recording::Sequence) => self.settings.sequence_shortcut = old,
            _ => self.settings.panel_shortcut = old,
        }
        self.save_settings();
        self.notify(format!("{} 已被其他程序占用", shortcut_name(shortcut)));
    }

    /// Hands Win+V over and restarts Explorer, which only then notices.
    pub fn switch_win_v(&mut self, take: bool) {
        if let Err(error) = system::release_win_v(take) {
            return self.notify(format!("无法更改 Win+V：{error}"));
        }
        self.settings.take_win_v = take;
        // Given back before Explorer looks for it.
        self.save_settings();
        self.busy = true;
        self.loader.request(Request::Task(Box::new(|| {
            Done::ExplorerRestarted(system::restart_explorer())
        })));
    }

    pub fn explorer_restarted(&mut self, result: Result<()>) {
        self.busy = false;
        let working = system::reload_daemon().unwrap_or(0);
        let message = match (result, self.settings.take_win_v) {
            (Err(error), _) => format!("无法重启资源管理器，重新登录后生效（{error}）"),
            (Ok(()), true) if working & 2 == 0 => "Win+V 还被占用，重新登录后再试".to_owned(),
            (Ok(()), true) => "现在按 Win+V 就能打开 Xuan".to_owned(),
            (Ok(()), false) => "Win+V 已还给系统剪贴板".to_owned(),
        };
        if self.view == View::Welcome {
            self.leave_welcome();
        }
        self.notify(message);
        unsafe {
            use windows::Win32::UI::WindowsAndMessaging::SetForegroundWindow;
            let _ = SetForegroundWindow(self.window);
        }
    }

    fn switch_autostart(&mut self) {
        let enabled = !self.settings.autostart;
        if self.settings.run_as_admin {
            // The task does it, so the task has to change.
            self.settings.autostart = enabled;
            return self.change_admin_mode(true);
        }
        if let Err(error) = system::set_autostart(&self.arguments.install, enabled) {
            return self.notify(format!("无法更改自启动：{error}"));
        }
        self.settings.autostart = enabled;
        self.save_settings();
    }

    fn switch_admin_mode(&mut self) {
        self.change_admin_mode(!self.settings.run_as_admin);
    }

    fn change_admin_mode(&mut self, enabled: bool) {
        let (install, autostart) = (self.arguments.install.clone(), self.settings.autostart);
        self.busy = true;
        self.loader.request(Request::Task(Box::new(move || {
            Done::AdminMode(
                enabled,
                system::set_admin_mode(&install, enabled, autostart),
            )
        })));
    }

    pub fn admin_mode_changed(&mut self, enabled: bool, result: Result<()>) {
        self.busy = false;
        if let Err(error) = result {
            // The stored settings are still those from before.
            if let Ok(settings) = Settings::load(&self.store) {
                self.stored = settings.clone();
                self.settings = settings;
            }
            return self.notify(format!("没有更改：{error}"));
        }
        let switched = enabled != self.settings.run_as_admin;
        self.settings.run_as_admin = enabled;
        let registry = !enabled && self.settings.autostart;
        let _ = system::set_autostart(&self.arguments.install, registry);
        self.save_settings();
        if switched {
            // The background process starts again with its new rights, this window ends.
            system::tell_daemon(system::RESTART, 0, 0);
            self.close();
        }
    }

    fn move_data(&mut self, folder: &Path) -> Result<()> {
        // Files of others stay apart from those of Xuan.
        let is_empty = std::fs::read_dir(folder)?.next().is_none();
        let target = if is_empty {
            folder.to_owned()
        } else {
            folder.join("Xuan")
        };
        let home = self.arguments.home();
        let current = home.data();
        let _lock = Lock::acquire(recorder::STORE_LOCK)?;
        // Files that are open cannot be deleted.
        let mut directory = self.loader.archive.stop();
        self.store.copy_to(&current, &target)?;
        self.store = Store::open(&target)?;
        directory.clone_from(&target);
        home.set_data(&target)?;
        store::remove_files(&current);
        Ok(())
    }

    #[cfg(test)]
    pub fn set_backup(&mut self, file: &Path) {
        self.options.backup = file.to_owned();
    }

    fn ask_for_password(&mut self, kind: DialogKind) {
        let (title, message, confirm) = match kind {
            DialogKind::Backup => (
                "设置备份的密码",
                "备份里有历史的全部内容，恢复时要输入这个密码。忘记密码就无法恢复，请记在别处。",
                "备份",
            ),
            _ => (
                "输入备份的密码",
                "备份中的条目会加入现在的历史，已有的条目不会丢失。",
                "恢复",
            ),
        };
        let dialog = Dialog::with_field(kind, title, "", confirm);
        self.open_dialog(dialog.with_message(message));
    }

    /// Why the panel has to stay, and the history as it is.
    pub fn unfinished_work(&self) -> Option<&'static str> {
        let (work, _) = self.options.work.as_ref()?;
        Some(match work {
            Work::BackUp => "正在备份，请稍候",
            Work::Restore => "正在恢复，请稍候",
        })
    }

    fn begin_work(&mut self, work: Work) -> Arc<AtomicU32> {
        self.busy = true;
        let percent = Arc::new(AtomicU32::new(0));
        self.options.work = Some((work, percent.clone()));
        percent
    }

    fn end_work(&mut self) {
        self.busy = false;
        self.options.work = None;
    }

    pub fn back_up(&mut self, password: String) {
        // What was deleted a moment ago should not come back with it.
        if !self.delete_for_good() {
            return;
        }
        self.begin_work(Work::BackUp);
        let (archive, file) = (self.loader.archive.clone(), self.options.backup.clone());
        self.loader.request(Request::Task(Box::new(move || {
            let result = archive.read(|store| backup::write(store, &file, &password));
            Done::BackedUp(file, result)
        })));
    }

    pub fn backed_up(&mut self, file: &Path, result: Result<()>) {
        self.end_work();
        match result {
            Ok(()) => {
                let size = std::fs::metadata(file).map_or(0, |file| file.len());
                self.notify(format!("已备份，文件大小 {}", format_size(size as i64)));
            }
            Err(error) => self.notify(format!("没有备份：{error}")),
        }
    }

    pub fn open_backup(&mut self, password: String) {
        self.begin_work(Work::Restore);
        let file = self.options.backup.clone();
        self.loader.request(Request::Task(Box::new(move || {
            let backup = backup::open(&file, &password);
            Done::BackupOpened(file, backup)
        })));
    }

    pub fn backup_opened(&mut self, file: PathBuf, backup: Result<Store>) {
        let result = backup.and_then(|backup| {
            self.make_room_for(&backup)?;
            Ok(backup)
        });
        let backup = match result {
            Ok(backup) => backup,
            Err(error) => {
                self.end_work();
                let error = error.to_string();
                if error == backup::WRONG_PASSWORD {
                    self.options.backup = file;
                    self.ask_for_password(DialogKind::Restore);
                }
                return self.notify(error);
            }
        };
        // An entry that waits to be deleted has the same time as the one that is restored.
        self.delete_for_good();
        let percent = self.begin_work(Work::Restore);
        let archive = self.loader.archive.clone();
        let window = self.window.0 as isize;
        self.loader.request(Request::Task(Box::new(move || {
            let progress = |part: f32| {
                let now = (part * 100.0) as u32;
                if percent.swap(now, Ordering::Relaxed) != now {
                    let window = HWND(window as *mut _);
                    unsafe {
                        let _ = PostMessageW(Some(window), LOADED, WPARAM(0), LPARAM(0));
                    }
                }
            };
            // What the background process writes now may still go by the old limits.
            let waited = Lock::acquire(recorder::STORE_LOCK).map(drop);
            let result = waited
                .and_then(|()| archive.change(|store| backup::restore(&backup, store, progress)));
            Done::Restored(result)
        })));
    }

    /// Nothing may be cleaned up while there are more entries than the history had before, neither
    /// here nor in the background process.
    pub fn make_room_for(&mut self, backup: &Store) -> Result<()> {
        let (here, there) = (self.store.usage()?, backup.usage()?);
        let limit = self.settings.limit();
        let settings = &mut self.settings;
        // What is copied meanwhile needs some room as well.
        settings.max_count = limit.count.max(here.count + there.count + 1000);
        settings.max_bytes = limit.bytes.max(here.bytes + there.bytes + 4 * GIGABYTE);
        self.options.limit = Some(limit);
        if let Err(error) = self.store_settings() {
            (self.settings.max_count, self.settings.max_bytes) = (limit.count, limit.bytes);
            self.options.limit = None;
            return Err(error);
        }
        system::reload_daemon();
        Ok(())
    }

    /// Ends what a restore began that was interrupted, for example because the computer was shut
    /// down.
    pub fn settle_interrupted_restore(&mut self) -> Result<()> {
        let limit = self.store.setting(LIMIT_BEFORE)?.unwrap_or_default();
        let mut numbers = limit.split(' ').map(str::parse);
        if let (Some(Ok(count)), Some(Ok(bytes))) = (numbers.next(), numbers.next()) {
            self.options.limit = Some(Limit { count, bytes });
            self.settle_limits();
        }
        Ok(())
    }

    /// As much as before the restore, but at least enough for all that is there now. Returns whether
    /// it is more.
    fn settle_limits(&mut self) -> bool {
        let Some(limit) = self.options.limit.take() else {
            return false;
        };
        let usage = self.store.usage().unwrap_or_default();
        let count = whole(usage.count, 100);
        let bytes = whole(usage.bytes, GIGABYTE / 2);
        let room = |used: i64, limit: i64, enough: i64| if used > limit { enough } else { limit };
        self.settings.max_count = room(usage.count, limit.count, count);
        self.settings.max_bytes = room(usage.bytes, limit.bytes, bytes);
        let fields = Options::new(&self.settings);
        (self.options.max_count, self.options.max_space) = (fields.max_count, fields.max_space);
        self.save_settings();
        usage.count > limit.count || usage.bytes > limit.bytes
    }

    pub fn restored(&mut self, result: Result<Restored>) {
        self.end_work();
        let has_grown = self.settle_limits();
        let loaded = self.load();
        let result = result.and_then(|restored| loaded.map(|()| restored));
        let restored = match result {
            Ok(restored) => restored,
            Err(error) => return self.notify(format!("没有全部恢复：{error}")),
        };
        let mut message = match (restored.added, restored.known) {
            (0, 0) if restored.damaged > 0 => "没有可以恢复的条目".to_owned(),
            (0, 0) => "备份里没有条目".to_owned(),
            (0, _) => "备份里的条目都已经在历史中".to_owned(),
            (added, _) => format!("已恢复 {added} 条"),
        };
        if restored.damaged > 0 {
            message += &format!("，{} 条已损坏", restored.damaged);
        }
        if has_grown {
            message += "，历史上限已相应调高";
        }
        self.notify(message);
    }

    /// Lets the user choose a file or a folder.
    fn browse(&mut self, what: Browse) -> Option<PathBuf> {
        self.busy = true;
        let result = unsafe { browse(self.window, &what) };
        self.busy = false;
        result.ok()
    }
}

/// A tiny panel in light or dark colors.
/// `blue` is the one that stands for what is chosen, and `round` belongs to the corners.
fn draw_miniature(canvas: &mut Canvas, area: Rect, (dark, blue, round): (bool, Color, f32)) {
    let (white, black) = (Color::hex(0xffffff), Color::hex(0x1d232b));
    let (back, slip, chosen, line) = if dark {
        (
            Color::hex(0x23272d),
            white.alpha(0.08),
            blue.alpha(0.34),
            white.alpha(0.34),
        )
    } else {
        (
            Color::hex(0xe9edf2),
            white,
            blue.alpha(0.34),
            black.alpha(0.24),
        )
    };
    canvas.fill(area, round, back);
    let (x, width) = (area.x + 8.0, area.width - 16.0);
    canvas.fill(rect(x, area.y + 7.0, width, 8.0), 2.5, slip);
    for (y, height, fill) in [(19.0, 14.0, chosen), (36.0, 9.0, slip), (48.0, 9.0, slip)] {
        canvas.fill(rect(x, area.y + y, width, height), 2.5, fill);
    }
    for (y, part) in [(23.0, 0.66), (27.5, 0.36), (39.5, 0.74), (51.5, 0.5)] {
        let bar = rect(x + 5.0, area.y + y, (width - 10.0) * part, 2.0);
        canvas.fill(bar, 1.0, line);
    }
}

/// What a dialog of the system asks for.
enum Browse {
    Folder,
    Program,
    Backup,
    /// Where to write one, with this name if the user does not choose another.
    NewBackup(String),
}

unsafe fn browse(owner: HWND, what: &Browse) -> Result<PathBuf> {
    unsafe {
        let dialog: IFileDialog = if let Browse::NewBackup(name) = what {
            let dialog: IFileSaveDialog =
                CoCreateInstance(&FileSaveDialog, None, CLSCTX_INPROC_SERVER)?;
            dialog.SetFileName(&HSTRING::from(name))?;
            dialog.cast()?
        } else {
            let dialog: IFileOpenDialog =
                CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
            dialog.cast()?
        };
        let mut options = dialog.GetOptions()? | FOS_FORCEFILESYSTEM;
        let backup = HSTRING::from(format!("*.{}", backup::ENDING));
        let filter = match what {
            Browse::Folder => None,
            Browse::Program => Some((w!("程序"), w!("*.exe"))),
            _ => Some((w!("Xuan 备份"), PCWSTR(backup.as_ptr()))),
        };
        if let Some((name, pattern)) = filter {
            let filter = COMDLG_FILTERSPEC {
                pszName: name,
                pszSpec: pattern,
            };
            dialog.SetFileTypes(&[filter])?;
        } else {
            options |= FOS_PICKFOLDERS;
        }
        if matches!(what, Browse::NewBackup(_)) {
            dialog.SetDefaultExtension(&HSTRING::from(backup::ENDING))?;
        }
        dialog.SetOptions(options)?;
        dialog.Show(Some(owner))?;
        let name = dialog.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
        let path = PathBuf::from(name.to_string()?);
        CoTaskMemFree(Some(name.0.cast()));
        Ok(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn space_is_entered_in_large_units() {
        assert_eq!(format_amount(1 << 30, GIGABYTE), "1");
        assert_eq!(format_amount(3 << 29, GIGABYTE), "1.5");
        assert_eq!(format_amount(10 << 20, MEGABYTE), "10");
        assert_eq!(parse_amount("0.5", GIGABYTE), Some(1 << 29));
        assert_eq!(parse_amount("2，5", GIGABYTE), Some(5 << 29));
        assert_eq!(parse_amount("20", MEGABYTE), Some(20 << 20));
        for text in ["", "abc", "0", "-1", "99999"] {
            assert_eq!(parse_amount(text, GIGABYTE), None, "{text}");
        }
    }

    #[test]
    fn shortcuts_are_readable() {
        let settings = Settings::default();
        assert_eq!(shortcut_name(settings.panel_shortcut), "Ctrl+Alt+V");
        assert_eq!(
            shortcut_name(Shortcut {
                modifiers: 4,
                key: 0x7b
            }),
            "Shift+F12"
        );
    }
}
