//! The settings page.

use std::path::{Path, PathBuf};

use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::*;
use windows::core::w;

use super::app::{Action, App, Focus, View};
use super::canvas::{Align, Canvas, Rect, Style, rect};
use super::field::Field;
use super::loader::{Done, Request};
use super::motion::SMOOTH;
use super::overlay::{Dialog, DialogKind, Menu, MenuItem};
use super::preview::format_size;
use super::{HEIGHT, KeyPress, WIDTH};
use crate::settings::{Material, Settings, Shortcut, Theme};
use crate::store::{self, Store};
use crate::win::{self, Lock, Result};
use crate::{recorder, system};

const MARGIN: f32 = 12.0;
const HEADER: f32 = 48.0;
const ROW: f32 = 46.0;
const INNER: f32 = WIDTH - 2.0 * MARGIN;

#[derive(Clone, Debug, PartialEq)]
pub enum Choice {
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
    Autostart,
    Admin,
    MoveData,
    OpenData,
    Welcome(bool),
}

/// The shortcut that is being changed.
#[derive(Clone, Copy, Debug, PartialEq, Hash)]
pub enum Recording {
    Panel,
    Sequence,
}

pub struct Options {
    pub scroll: f32,
    pub height: f32,
    pub max_count: Field,
    pub max_space: Field,
    pub recording: Option<Recording>,
    /// Track of the tint slider in window coordinates.
    slider: Rect,
}

impl Options {
    pub fn new(settings: &Settings) -> Self {
        Self {
            scroll: 0.0,
            height: 0.0,
            max_count: Field::with_text(&settings.max_count.to_string()),
            max_space: Field::with_text(&format_gigabytes(settings.max_bytes)),
            recording: None,
            slider: Rect::default(),
        }
    }

    pub fn tint_at(&self, x: f32) -> f32 {
        ((x - self.slider.x) / self.slider.width.max(1.0)).clamp(0.0, 1.0)
    }
}

fn format_gigabytes(bytes: i64) -> String {
    let text = format!("{:.2}", bytes as f64 / (1u64 << 30) as f64);
    text.trim_end_matches('0').trim_end_matches('.').to_owned()
}

/// `None` if the text is not a usable amount.
fn parse_gigabytes(text: &str) -> Option<i64> {
    let amount: f64 = text.trim().replace(['，', ','], ".").parse().ok()?;
    (0.01..=1024.0)
        .contains(&amount)
        .then_some((amount * (1u64 << 30) as f64) as i64)
}

pub fn shortcut_name(shortcut: Shortcut) -> String {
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
    parts.join("+")
}

impl App {
    pub fn draw_options(&mut self, canvas: &mut Canvas) {
        let theme = self.theme;
        let area = rect(0.0, HEADER, WIDTH, HEIGHT - HEADER);
        let limit = (self.options.height - area.height).max(0.0);
        self.options.scroll = self.options.scroll.clamp(0.0, limit);
        let scroll = self.motion.follow("options", self.options.scroll, SMOOTH);

        let clip = self.clip;
        self.clip = clip.intersect(&area);
        canvas.clip(area, |canvas| {
            let mut y = area.y + 4.0 - scroll;
            y = self.draw_recording_section(canvas, y);
            y = self.draw_shortcut_section(canvas, y);
            y = self.draw_appearance_section(canvas, y);
            y = self.draw_system_section(canvas, y);
            self.options.height = y + scroll - area.y + 8.0;
        });
        let height = self.options.height;
        self.draw_scrollbar(canvas, area, scroll, height);
        self.clip = clip;

        // Opened from the tray, there is no list to go back to, so the button closes the window.
        let (icon, action) = if self.arguments.settings {
            ('\u{e711}', Action::Close)
        } else {
            ('\u{e72b}', Action::Back)
        };
        self.draw_icon_button(
            canvas,
            rect(8.0, 6.0, 36.0, 36.0),
            icon,
            Style::Icon,
            action,
        );
        let title = rect(52.0, 6.0, 200.0, 36.0);
        canvas.text("设置", Style::Strong, title, Align::Start, theme.text);
    }

    fn section(&self, canvas: &mut Canvas, y: f32, title: &str, height: f32) -> f32 {
        let theme = self.theme;
        let heading = rect(MARGIN + 4.0, y + 6.0, 200.0, 20.0);
        canvas.text(
            title,
            Style::Caption,
            heading,
            Align::Start,
            theme.secondary,
        );
        let area = rect(MARGIN, y + 30.0, INNER, height);
        canvas.fill(area, 8.0, theme.card);
        canvas.stroke(area, 8.0, theme.card_edge, 1.0);
        area.y
    }

    fn row(&self, canvas: &mut Canvas, y: f32, label: &str, details: &str, first: bool) -> Rect {
        let theme = self.theme;
        let row = rect(MARGIN, y, INNER, ROW);
        if !first {
            canvas.fill(rect(row.x + 14.0, y, INNER - 28.0, 1.0), 0.0, theme.divider);
        }
        let left = rect(row.x + 14.0, y, INNER - 90.0, ROW);
        if details.is_empty() {
            canvas.text(label, Style::Body, left, Align::Start, theme.text);
        } else {
            let label_area = rect(left.x, y + 5.0, left.width, 20.0);
            canvas.text(label, Style::Body, label_area, Align::Start, theme.text);
            let details_area = rect(left.x, y + 25.0, left.width, 16.0);
            canvas.text(
                details,
                Style::Caption,
                details_area,
                Align::Start,
                theme.tertiary,
            );
        }
        row
    }

    fn draw_recording_section(&mut self, canvas: &mut Canvas, y: f32) -> f32 {
        let theme = self.theme;
        let excluded = self.settings.excluded.clone();
        let height = 6.0 * ROW + 32.0 * excluded.len() as f32;
        let mut y = self.section(canvas, y, "记录", height);

        let row = self.row(canvas, y, "暂停记录", "", true);
        self.draw_switch(
            canvas,
            row,
            self.settings.paused,
            Action::Option(Choice::Pause),
        );
        y += ROW;
        for (label, focus, unit) in [
            ("最多保留", Focus::MaxCount, "条"),
            ("最多占用", Focus::MaxSpace, "GB"),
        ] {
            let row = self.row(canvas, y, label, "", false);
            let field = rect(row.right() - 116.0, y + 7.0, 74.0, 32.0);
            self.draw_field(canvas, focus, field, "", 10.0);
            let unit_area = rect(field.right() + 8.0, y, 30.0, ROW);
            canvas.text(unit, Style::Body, unit_area, Align::Start, theme.secondary);
            y += ROW;
        }
        let usage = self.usage;
        let label = format!("历史 {} 条 · {}", usage.count, format_size(usage.bytes));
        let details = "先达到哪个上限，就从最旧的开始清理";
        self.row(canvas, y, &label, details, false);
        let clear = rect(MARGIN + INNER - 74.0, y + 8.0, 60.0, 30.0);
        self.draw_button(
            canvas,
            clear,
            "清空",
            false,
            Action::Option(Choice::ClearHistory),
        );
        y += ROW;
        let label = format!(
            "收藏和分组 {} 条 · {}",
            usage.kept_count,
            format_size(usage.kept_bytes)
        );
        self.row(canvas, y, &label, "一直保留，不计入上限", false);
        y += ROW;
        let details = if excluded.is_empty() {
            "目前记录所有应用"
        } else {
            "复制的内容不会进入历史"
        };
        self.row(canvas, y, "不记录的应用", details, false);
        let add = rect(MARGIN + INNER - 74.0, y + 8.0, 60.0, 30.0);
        self.draw_button(
            canvas,
            add,
            "添加",
            false,
            Action::Option(Choice::AddExcluded),
        );
        y += ROW;
        for path in excluded {
            let name = win::program_name(&path);
            let label = rect(MARGIN + 14.0, y, INNER - 60.0, 28.0);
            canvas.text(&name, Style::Body, label, Align::Start, theme.secondary);
            let remove = rect(MARGIN + INNER - 40.0, y, 28.0, 28.0);
            let action = Action::Option(Choice::Include(path));
            self.draw_icon_button(canvas, remove, '\u{e711}', Style::SmallIcon, action);
            y += 32.0;
        }
        y + 6.0
    }

    fn draw_shortcut_section(&mut self, canvas: &mut Canvas, y: f32) -> f32 {
        let mut y = self.section(canvas, y, "快捷键", 3.0 * ROW);
        let row = self.row(canvas, y, "用 Win+V 打开面板", "代替系统剪贴板", true);
        self.draw_switch(
            canvas,
            row,
            self.settings.take_win_v,
            Action::Option(Choice::WinV),
        );
        y += ROW;
        for (label, details, recording, shortcut) in [
            (
                "打开面板",
                "",
                Recording::Panel,
                self.settings.panel_shortcut,
            ),
            (
                "顺序粘贴",
                "按复制的顺序，一次粘贴一项",
                Recording::Sequence,
                self.settings.sequence_shortcut,
            ),
        ] {
            self.row(canvas, y, label, details, false);
            let active = self.options.recording == Some(recording);
            let text = if active {
                "按下快捷键…".to_owned()
            } else {
                shortcut_name(shortcut)
            };
            let area = rect(MARGIN + INNER - 124.0, y + 8.0, 110.0, 30.0);
            self.draw_button(
                canvas,
                area,
                &text,
                active,
                Action::Option(Choice::Record(recording)),
            );
            y += ROW;
        }
        y + 6.0
    }

    fn draw_appearance_section(&mut self, canvas: &mut Canvas, y: f32) -> f32 {
        let theme = self.theme;
        let mut y = self.section(canvas, y, "外观", 142.0);
        let inner = rect(MARGIN + 14.0, y, INNER - 28.0, 0.0);
        let materials = [
            ("云母", Material::Mica),
            ("云母 Alt", Material::MicaAlt),
            ("亚克力", Material::Acrylic),
        ];
        let labels =
            materials.map(|(name, material)| (name, Action::Option(Choice::Material(material))));
        let area = rect(inner.x, y + 12.0, inner.width, 32.0);
        self.draw_segments(canvas, area, &labels, self.settings.material as usize);

        y += 52.0;
        canvas.text(
            "着色浓度",
            Style::Body,
            rect(inner.x, y, 70.0, 32.0),
            Align::Start,
            theme.text,
        );
        let tint = self.settings.tint();
        let track = rect(inner.x + 82.0, y + 14.0, inner.width - 130.0, 4.0);
        let handle_area = rect(track.x - 8.0, y, track.width + 16.0, 32.0);
        let hover = self.hover(canvas, "tint", handle_area);
        canvas.fill(track, 2.0, theme.tertiary.fade(0.6));
        canvas.fill(
            rect(track.x, track.y, track.width * tint, 4.0),
            2.0,
            theme.accent,
        );
        let center = (track.x + track.width * tint, track.y + 2.0);
        canvas.fill(
            rect(center.0 - 9.0, center.1 - 9.0, 18.0, 18.0),
            9.0,
            theme.surface,
        );
        canvas.stroke(
            rect(center.0 - 9.0, center.1 - 9.0, 18.0, 18.0),
            9.0,
            theme.control_edge,
            1.0,
        );
        let dot = 5.0 + hover;
        canvas.fill(
            rect(center.0 - dot, center.1 - dot, 2.0 * dot, 2.0 * dot),
            dot,
            theme.accent,
        );
        self.options.slider = track.offset(canvas.offset().0, 0.0);
        self.on_click(canvas, handle_area, Action::Option(Choice::Tint));
        let percent = format!("{:.0}%", tint * 100.0);
        let percent_area = rect(inner.x, y, inner.width, 32.0);
        canvas.text(
            &percent,
            Style::Body,
            percent_area,
            Align::End,
            theme.secondary,
        );

        y += 40.0;
        let themes = [
            ("跟随系统", Theme::System),
            ("浅色", Theme::Light),
            ("深色", Theme::Dark),
        ];
        let labels = themes.map(|(name, theme)| (name, Action::Option(Choice::Theme(theme))));
        let area = rect(inner.x, y + 4.0, inner.width, 32.0);
        self.draw_segments(canvas, area, &labels, self.settings.theme as usize);
        y + 50.0 + 6.0
    }

    fn draw_system_section(&mut self, canvas: &mut Canvas, y: f32) -> f32 {
        let theme = self.theme;
        let mut y = self.section(canvas, y, "系统", 3.0 * ROW + 38.0);
        let row = self.row(canvas, y, "开机自启动", "", true);
        self.draw_switch(
            canvas,
            row,
            self.settings.autostart,
            Action::Option(Choice::Autostart),
        );
        y += ROW;
        let details = "才能粘贴到以管理员身份运行的窗口";
        let row = self.row(canvas, y, "以管理员身份运行", details, false);
        self.draw_switch(
            canvas,
            row,
            self.settings.run_as_admin,
            Action::Option(Choice::Admin),
        );
        y += ROW;
        let folder = self.arguments.home().data().display().to_string();
        self.row(canvas, y, "数据位置", &folder, false);
        y += ROW - 2.0;
        let open = rect(MARGIN + 14.0, y, 76.0, 30.0);
        self.draw_button(
            canvas,
            open,
            "打开",
            false,
            Action::Option(Choice::OpenData),
        );
        let change = open.offset(84.0, 0.0);
        self.draw_button(
            canvas,
            change,
            "更改…",
            false,
            Action::Option(Choice::MoveData),
        );
        y += 48.0;
        let version = format!("Xuan {}", env!("CARGO_PKG_VERSION"));
        let line = rect(MARGIN, y, INNER, 16.0);
        canvas.text(
            &version,
            Style::Caption,
            line,
            Align::Center,
            theme.tertiary,
        );
        y + 20.0
    }

    // ---- changes ----

    pub fn save_settings(&mut self) {
        if let Err(error) = self.settings.save(&self.store) {
            return self.notify(format!("无法保存设置：{error}"));
        }
        system::reload_daemon();
    }

    pub fn change_tint(&mut self, tint: f32) {
        let value = match self.settings.material {
            Material::Acrylic => &mut self.settings.acrylic_tint,
            _ => &mut self.settings.mica_tint,
        };
        // Steps of one percent.
        *value = (tint * 100.0).round() / 100.0;
        self.apply_appearance();
    }

    /// Takes the limits over from their fields, or restores the fields if they make no sense.
    pub fn apply_limits(&mut self) {
        let count = self.options.max_count.text().trim().parse().ok();
        let count = count.filter(|count| (1..=1_000_000).contains(count));
        let bytes = parse_gigabytes(&self.options.max_space.text());
        if count.is_none() || bytes.is_none() {
            self.notify("请输入有效的数字");
        }
        let old = (self.settings.max_count, self.settings.max_bytes);
        self.settings.max_count = count.unwrap_or(old.0);
        self.settings.max_bytes = bytes.unwrap_or(old.1);
        self.options.max_count = Field::with_text(&self.settings.max_count.to_string());
        self.options.max_space = Field::with_text(&format_gigabytes(self.settings.max_bytes));
        if (self.settings.max_count, self.settings.max_bytes) != old {
            self.save_settings();
            let _ = self.store.enforce(self.settings.limit());
            let _ = self.load();
        }
    }

    pub fn choose(&mut self, choice: Choice) {
        match choice {
            Choice::Tint => {}
            Choice::Pause => {
                self.settings.paused = !self.settings.paused;
                self.save_settings();
            }
            Choice::ClearHistory => {
                let message = "收藏和分组里的条目会保留，其他条目会被永久删除，无法恢复。";
                let dialog =
                    Dialog::confirm(DialogKind::ClearHistory, "清空历史？", message, "清空");
                self.open_dialog(dialog);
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
                        MenuItem::new('\u{ecaa}', &program.name, action)
                    })
                    .collect();
                if !items.is_empty() {
                    items.push(MenuItem::separator());
                }
                let browse = Action::Option(Choice::BrowseExcluded);
                items.push(MenuItem::new('\u{e8b7}', "选择其他程序…", browse));
                self.menu = Some(Menu::new(self.mouse.unwrap_or_default(), None, items));
            }
            Choice::Exclude(path) => {
                self.settings.excluded.push(path);
                self.save_settings();
            }
            Choice::BrowseExcluded => {
                if let Some(path) = self
                    .browse(false)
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
            Choice::Autostart => self.switch_autostart(),
            Choice::Admin => self.switch_admin_mode(),
            Choice::OpenData => system::open(&self.arguments.home().data().to_string_lossy()),
            Choice::MoveData => {
                if let Some(folder) = self.browse(true) {
                    match self.move_data(&folder) {
                        Ok(()) => self.notify("数据已移到新位置"),
                        Err(error) => self.notify(format!("没有移动：{error}")),
                    }
                }
            }
            Choice::Welcome(take) => {
                self.settings.welcomed = true;
                let _ = system::set_autostart(&self.arguments.install, self.settings.autostart);
                self.save_settings();
                if take {
                    self.switch_win_v(true);
                } else {
                    self.leave_welcome();
                }
            }
        }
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
        let saved = self.settings.save(&self.store).is_ok();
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
        self.store.copy_to(&current, &target)?;
        self.store = Store::open(&target)?;
        home.set_data(&target)?;
        store::remove_files(&current);
        Ok(())
    }

    /// Lets the user choose a folder or a program.
    fn browse(&mut self, folder: bool) -> Option<PathBuf> {
        self.busy = true;
        let result = unsafe { browse(self.window, folder) };
        self.busy = false;
        result.ok()
    }
}

unsafe fn browse(owner: windows::Win32::Foundation::HWND, folder: bool) -> Result<PathBuf> {
    unsafe {
        let dialog: IFileOpenDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
        let options = dialog.GetOptions()? | FOS_FORCEFILESYSTEM;
        if folder {
            dialog.SetOptions(options | FOS_PICKFOLDERS)?;
        } else {
            let filter = COMDLG_FILTERSPEC {
                pszName: w!("程序"),
                pszSpec: w!("*.exe"),
            };
            dialog.SetFileTypes(&[filter])?;
            dialog.SetOptions(options)?;
        }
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
    fn space_is_entered_in_gigabytes() {
        assert_eq!(format_gigabytes(1 << 30), "1");
        assert_eq!(format_gigabytes(3 << 29), "1.5");
        assert_eq!(parse_gigabytes("0.5"), Some(1 << 29));
        assert_eq!(parse_gigabytes("2，5"), Some(5 << 29));
        for text in ["", "abc", "0", "-1", "99999"] {
            assert_eq!(parse_gigabytes(text), None, "{text}");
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
