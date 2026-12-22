//! Things on top of the pages: menus, dialogs, messages and the welcome page.

use windows::Win32::UI::Input::KeyboardAndMouse::*;

use super::app::{Action, App, Focus, View};
use super::canvas::{Align, Canvas, Rect, Style, rect};
use super::field::Field;
use super::motion::{FAST, GENTLE, SMOOTH};
use super::options::{Choice, shortcut_name};
use super::{HEIGHT, WIDTH};

const ITEM: f32 = 32.0;
const SEPARATOR: f32 = 9.0;
const MENU_WIDTH: f32 = 224.0;

#[derive(Clone)]
pub struct MenuItem {
    icon: char,
    label: String,
    hint: &'static str,
    /// `None` for a separator.
    action: Option<Action>,
    danger: bool,
}

impl MenuItem {
    pub fn new(icon: char, label: &str, action: Action) -> Self {
        Self {
            icon,
            label: label.to_owned(),
            hint: "",
            action: Some(action),
            danger: false,
        }
    }

    pub fn separator() -> Self {
        Self {
            icon: ' ',
            label: String::new(),
            hint: "",
            action: None,
            danger: false,
        }
    }

    pub fn hint(self, hint: &'static str) -> Self {
        Self { hint, ..self }
    }

    pub fn danger(self) -> Self {
        Self {
            danger: true,
            ..self
        }
    }

    fn height(&self) -> f32 {
        if self.action.is_some() {
            ITEM
        } else {
            SEPARATOR
        }
    }
}

pub struct Menu {
    at: (f32, f32),
    pub items: Vec<MenuItem>,
    selected: Option<usize>,
    pub scroll: f32,
    /// Tells menus apart, so each one opens with an animation.
    owner: Option<i64>,
}

impl Menu {
    pub fn new(at: (f32, f32), owner: Option<i64>, items: Vec<MenuItem>) -> Self {
        Self {
            at,
            items,
            selected: None,
            scroll: 0.0,
            owner,
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
pub enum DialogKind {
    /// Optionally puts an entry into the new group.
    NewGroup(Option<i64>),
    RenameGroup(i64),
    DeleteGroup(i64),
    ClearHistory,
    /// Whether Xuan takes Win+V or gives it back.
    RestartExplorer(bool),
}

pub struct Dialog {
    pub kind: DialogKind,
    title: String,
    message: String,
    confirm: &'static str,
    pub field: Option<Field>,
}

impl Dialog {
    pub fn with_field(kind: DialogKind, title: &str, text: &str) -> Self {
        let mut field = Field::with_text(text);
        field.key(super::field::Key::SelectAll, false, false);
        Self {
            kind,
            title: title.to_owned(),
            message: String::new(),
            confirm: "确定",
            field: Some(field),
        }
    }

    pub fn confirm(kind: DialogKind, title: &str, message: &str, confirm: &'static str) -> Self {
        Self {
            kind,
            title: title.to_owned(),
            message: message.to_owned(),
            confirm,
            field: None,
        }
    }
}

impl App {
    pub fn draw_toast(&mut self, canvas: &mut Canvas) {
        let theme = self.theme;
        let shown = self.motion.toggle("toast", self.toast.is_some(), SMOOTH);
        let Some(toast) = &self.toast else { return };
        let (text, undo) = (toast.text.clone(), toast.undo);
        let layout = canvas.layout(&text, Style::Body, WIDTH - 80.0, 2);
        let button = if undo { 58.0 } else { 0.0 };
        let width = layout.width + 32.0 + button;
        let height = layout.height + 18.0;
        let area = rect(
            (WIDTH - width) / 2.0,
            HEIGHT - 18.0 - height + 14.0 * (1.0 - shown),
            width,
            height,
        );
        let opacity = canvas.opacity;
        canvas.opacity *= shown;
        canvas.shadow(area, 8.0, 0.18);
        canvas.fill(area, 8.0, theme.surface);
        canvas.stroke(area, 8.0, theme.control_edge, 1.0);
        canvas.draw_layout(&layout, area.x + 16.0, area.y + 9.0, theme.text);
        self.on_click(canvas, area, Action::Nothing);
        if undo {
            let undo = rect(area.right() - 62.0, area.y + 5.0, 56.0, height - 10.0);
            let hover = self.hover(canvas, "undo", undo);
            canvas.fill(undo, 5.0, theme.hover.fade(hover * 1.4));
            canvas.text("撤销", Style::Strong, undo, Align::Center, theme.accent);
            self.on_click(canvas, undo, Action::Undo);
        }
        canvas.opacity = opacity;
    }

    pub fn draw_menu(&mut self, canvas: &mut Canvas) {
        let theme = self.theme;
        let Some(menu) = &mut self.menu else { return };
        let content: f32 = menu.items.iter().map(MenuItem::height).sum::<f32>() + 8.0;
        let height = content.min(HEIGHT - 24.0);
        menu.scroll = menu.scroll.clamp(0.0, content - height);
        let (at, scroll, selected, owner) = (menu.at, menu.scroll, menu.selected, menu.owner);
        let items = menu.items.clone();

        let open = self.motion.approach(
            ("menu", owner, at.0.to_bits(), at.1.to_bits()),
            0.0,
            1.0,
            FAST,
        );
        let x = at.0.clamp(10.0, WIDTH - MENU_WIDTH - 10.0);
        let y = at.1.clamp(12.0, HEIGHT - height - 12.0);
        let area = rect(x, y - 6.0 * (1.0 - open), MENU_WIDTH, height);
        // A click anywhere else closes the menu.
        self.on_click(canvas, rect(0.0, 0.0, WIDTH, HEIGHT), Action::CloseMenu);
        self.on_click(canvas, area, Action::Nothing);

        let opacity = canvas.opacity;
        canvas.opacity *= open;
        canvas.shadow(area, 8.0, 0.2);
        canvas.fill(area, 8.0, theme.surface);
        canvas.stroke(area, 8.0, theme.control_edge, 1.0);
        let clip = self.clip;
        self.clip = area;
        canvas.clip(area, |canvas| {
            let mut y = area.y + 4.0 - scroll;
            for (index, item) in items.iter().enumerate() {
                let row = rect(area.x + 4.0, y, area.width - 8.0, item.height());
                y += item.height();
                let Some(action) = &item.action else {
                    let line = rect(area.x + 12.0, row.y + 4.0, area.width - 24.0, 1.0);
                    canvas.fill(line, 0.0, theme.divider);
                    continue;
                };
                let hover = self.hover(canvas, ("menu", index), row);
                let active = hover.max(f32::from(u8::from(selected == Some(index))));
                canvas.fill(row, 5.0, theme.hover.fade(active * 1.3));
                let color = if item.danger {
                    theme.danger
                } else {
                    theme.text
                };
                let icon = rect(row.x + 4.0, row.y, 30.0, row.height);
                canvas.icon(item.icon, Style::SmallIcon, icon, color.fade(0.85));
                let label = rect(row.x + 38.0, row.y, row.width - 48.0, row.height);
                canvas.text(&item.label, Style::Body, label, Align::Start, color);
                canvas.text(item.hint, Style::Caption, label, Align::End, theme.tertiary);
                self.on_click(canvas, row, action.clone());
            }
        });
        self.clip = clip;
        canvas.opacity = opacity;
    }

    pub fn menu_key(&mut self, key: VIRTUAL_KEY) {
        let Some(menu) = &mut self.menu else { return };
        let usable: Vec<usize> = (0..menu.items.len())
            .filter(|index| menu.items[*index].action.is_some())
            .collect();
        let current = menu
            .selected
            .and_then(|index| usable.iter().position(|other| *other == index));
        match key {
            VK_DOWN => {
                let next = current.map_or(0, |index| (index + 1) % usable.len());
                menu.selected = usable.get(next).copied();
            }
            VK_UP => {
                let next = current.map_or(usable.len() - 1, |index| {
                    (index + usable.len() - 1) % usable.len()
                });
                menu.selected = usable.get(next).copied();
            }
            VK_RETURN | VK_SPACE => {
                let action = menu
                    .selected
                    .and_then(|index| menu.items[index].action.clone());
                if let Some(action) = action {
                    self.perform(action);
                }
            }
            VK_ESCAPE | VK_LEFT => self.menu = None,
            _ => {}
        }
        if let Some(menu) = &mut self.menu
            && let Some(selected) = menu.selected
        {
            let top: f32 = menu.items[..selected].iter().map(MenuItem::height).sum();
            menu.scroll = menu.scroll.min(top).max(top + ITEM + 8.0 - (HEIGHT - 24.0));
        }
    }

    pub fn draw_dialog(&mut self, canvas: &mut Canvas) {
        let theme = self.theme;
        let Some(dialog) = &self.dialog else { return };
        let (title, message, confirm) =
            (dialog.title.clone(), dialog.message.clone(), dialog.confirm);
        let has_field = dialog.field.is_some();

        let open = self.motion.approach(("dialog", &title), 0.0, 1.0, FAST);
        let page = rect(0.0, 0.0, WIDTH, HEIGHT);
        canvas.fill(page, 0.0, super::canvas::Color::hex(0).alpha(0.32 * open));
        self.on_click(canvas, page, Action::Nothing);

        let width = WIDTH - 56.0;
        let inner = width - 40.0;
        let heading = canvas.layout(&title, Style::Strong, inner, 3);
        let text = canvas.layout(&message, Style::Body, inner, 8);
        let body = if has_field { 36.0 } else { text.height };
        let height = 20.0 + heading.height + 12.0 + body + 20.0 + 32.0 + 20.0;
        let area = rect(
            28.0,
            (HEIGHT - height) / 2.0 - 10.0 + 12.0 * (1.0 - open),
            width,
            height,
        );

        let opacity = canvas.opacity;
        canvas.opacity *= open;
        canvas.shadow(area, 10.0, 0.3);
        canvas.fill(area, 10.0, theme.surface);
        canvas.stroke(area, 10.0, theme.control_edge, 1.0);
        canvas.draw_layout(&heading, area.x + 20.0, area.y + 20.0, theme.text);
        let y = area.y + 20.0 + heading.height + 12.0;
        if has_field {
            self.draw_field(
                canvas,
                Focus::Dialog,
                rect(area.x + 20.0, y, inner, 36.0),
                "名称",
                12.0,
            );
        } else {
            canvas.draw_layout(&text, area.x + 20.0, y, theme.secondary);
        }
        let half = (inner - 8.0) / 2.0;
        let buttons: Rect = rect(area.x + 20.0, area.bottom() - 52.0, half, 32.0);
        self.draw_button(canvas, buttons, confirm, true, Action::Confirm);
        self.draw_button(
            canvas,
            buttons.offset(half + 8.0, 0.0),
            "取消",
            false,
            Action::Cancel,
        );
        canvas.opacity = opacity;
    }

    /// First start: asks whether Xuan may use Win+V.
    pub fn draw_welcome(&mut self, canvas: &mut Canvas) {
        let theme = self.theme;
        let full_opacity = canvas.opacity;
        let line = |app: &mut Self, canvas: &mut Canvas, order: u32| {
            let speed = GENTLE - 2.2 * order as f32;
            let appear = app.motion.approach(("welcome", order), 0.0, 1.0, speed);
            canvas.opacity = full_opacity * appear;
            10.0 * (1.0 - appear)
        };

        let shift = line(self, canvas, 0);
        let logo = rect(WIDTH / 2.0 - 36.0, 92.0 + shift, 72.0, 72.0);
        let program = std::env::current_exe().unwrap_or_default();
        if let Some(icon) = self.file_icon(canvas, &program) {
            canvas.bitmap(&icon, logo, 0.0);
        }

        let shift = line(self, canvas, 1);
        let title = rect(0.0, 190.0 + shift, WIDTH, 28.0);
        canvas.text(
            "用 Win+V 打开 Xuan？",
            Style::Title,
            title,
            Align::Center,
            theme.text,
        );
        let shortcut = shortcut_name(self.settings.panel_shortcut);
        let text = format!(
            "这个快捷键现在属于系统剪贴板。换过来需要重启资源管理器：任务栏会闪一下，\
             打开的文件夹窗口会关闭。\n不换的话，用 {shortcut} 打开。\n以后可以在设置里更改。"
        );
        let layout = canvas.layout(&text, Style::Body, WIDTH - 72.0, 8);
        canvas.draw_layout(&layout, 36.0, 236.0 + shift, theme.secondary);

        let shift = line(self, canvas, 2);
        let button = rect(36.0, 396.0 + shift, WIDTH - 72.0, 38.0);
        if self.busy {
            canvas.text(
                "正在重启资源管理器…",
                Style::Body,
                button,
                Align::Center,
                theme.secondary,
            );
        } else {
            let choice = Action::Option(Choice::Welcome(true));
            self.draw_button(canvas, button, "使用 Win+V", true, choice);
            let choice = Action::Option(Choice::Welcome(false));
            self.draw_button(canvas, button.offset(0.0, 46.0), "暂时不用", false, choice);
        }
        canvas.opacity = full_opacity;
    }

    pub fn leave_welcome(&mut self) {
        self.view = View::List;
        self.entrance += 1;
        self.set_focus(Some(Focus::Search));
    }
}
