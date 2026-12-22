//! Things on top of the pages: menus, dialogs, messages and the welcome page.

use windows::Win32::UI::Input::KeyboardAndMouse::*;

use super::app::{Action, App, Focus, View};
use super::canvas::{Align, Canvas, Color, Style, rect};
use super::field::Field;
use super::icons::Icon;
use super::motion::{FAST, GENTLE, SMOOTH};
use super::options::{Choice, shortcut_keys};
use super::widgets::Button;

const ITEM: f32 = 32.0;
const TITLE: f32 = 26.0;
const SEPARATOR: f32 = 11.0;
const MENU_WIDTH: f32 = 204.0;
const MENU_PADDING: f32 = 5.0;

#[derive(Clone)]
pub struct MenuItem {
    label: String,
    hint: String,
    /// `None` for separators and titles.
    action: Option<Action>,
    danger: bool,
    checked: bool,
}

impl MenuItem {
    pub fn new(label: &str, action: Action) -> Self {
        Self {
            label: label.to_owned(),
            hint: String::new(),
            action: Some(action),
            danger: false,
            checked: false,
        }
    }

    pub fn separator() -> Self {
        Self::title("")
    }

    /// Small text above a part of the menu.
    pub fn title(label: &str) -> Self {
        Self {
            label: label.to_owned(),
            hint: String::new(),
            action: None,
            danger: false,
            checked: false,
        }
    }

    pub fn hint(self, hint: impl Into<String>) -> Self {
        Self {
            hint: hint.into(),
            ..self
        }
    }

    pub fn danger(self) -> Self {
        Self {
            danger: true,
            ..self
        }
    }

    pub fn checked(self, checked: bool) -> Self {
        Self { checked, ..self }
    }

    fn height(&self) -> f32 {
        match (&self.action, self.label.is_empty()) {
            (Some(_), _) => ITEM,
            (None, true) => SEPARATOR,
            (None, false) => TITLE,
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
    /// Something is lost for good.
    danger: bool,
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
            danger: false,
            field: Some(field),
        }
    }

    pub fn confirm(kind: DialogKind, title: &str, message: &str, confirm: &'static str) -> Self {
        Self {
            kind,
            title: title.to_owned(),
            message: message.to_owned(),
            confirm,
            danger: false,
            field: None,
        }
    }

    pub fn danger(self) -> Self {
        Self {
            danger: true,
            ..self
        }
    }
}

impl App {
    pub fn draw_toast(&mut self, canvas: &mut Canvas) {
        let theme = self.theme;
        let shown = self.motion.toggle("toast", self.toast.is_some(), SMOOTH);
        if let Some(toast) = &self.toast {
            self.last_toast = Some((toast.text.clone(), toast.undo));
        }
        // The last message stays until it has moved out.
        let Some((text, undo)) = self.last_toast.clone().filter(|_| shown > 0.01) else {
            return;
        };
        let layout = canvas.layout(&text, Style::Label, self.frame.width - 96.0, 3);
        let button = if undo { 66.0 } else { 0.0 };
        let width = layout.width + 32.0 + button;
        let height = layout.height + 20.0;
        let area = rect(
            (self.frame.width - width) / 2.0,
            self.frame.height - 18.0 - height + 24.0 * (1.0 - shown),
            width,
            height,
        );
        let radius = 10.0;
        let opacity = canvas.opacity;
        canvas.opacity *= shown;
        canvas.shadow(area.offset(0.0, 4.0), radius, 14.0, theme.shade);
        canvas.fill(area, radius, theme.ink);
        canvas.draw_layout(&layout, area.x + 16.0, area.y + 10.0, theme.on_ink);
        self.on_click(canvas, area, Action::Nothing);
        if undo && self.toast.is_some() {
            let undo = rect(area.right() - 66.0, area.y + 5.0, 60.0, height - 10.0);
            let hover = self.hover(canvas, "undo", undo);
            canvas.fill(undo, 7.0, theme.on_ink.alpha(0.12 * hover));
            let blue = Color::hex(0xa9cbf3);
            canvas.text("撤销", Style::LabelMedium, undo, Align::Center, blue);
            self.on_click(canvas, undo, Action::Undo);
        }
        canvas.opacity = opacity;
    }

    pub fn draw_menu(&mut self, canvas: &mut Canvas) {
        let theme = self.theme;
        let Some(menu) = &mut self.menu else { return };
        let content = menu.items.iter().map(MenuItem::height).sum::<f32>() + 2.0 * MENU_PADDING;
        let height = content.min(self.frame.height - 24.0);
        menu.scroll = menu.scroll.clamp(0.0, content - height);
        let (at, scroll, selected, owner) = (menu.at, menu.scroll, menu.selected, menu.owner);
        let items = menu.items.clone();

        let open = self.motion.approach(
            ("menu", owner, at.0.to_bits(), at.1.to_bits()),
            0.0,
            1.0,
            FAST,
        );
        let x = at.0.clamp(10.0, self.frame.width - MENU_WIDTH - 10.0);
        let y = at.1.clamp(12.0, self.frame.height - height - 12.0);
        let area = rect(x, y, MENU_WIDTH, height);
        // A click anywhere else closes the menu.
        self.on_click(canvas, self.frame.full(), Action::CloseMenu);
        self.on_click(canvas, area, Action::Nothing);

        let opacity = canvas.opacity;
        canvas.opacity *= open;
        let clip = self.clip;
        self.clip = area;
        // It grows out of the place that was clicked.
        let origin = (
            at.0.clamp(area.x, area.right()),
            at.1.clamp(area.y, area.bottom()),
        );
        canvas.zoom(0.96 + 0.04 * open, origin, |canvas| {
            canvas.shadow(area.offset(0.0, 5.0), 11.0, 18.0, theme.shade);
            canvas.fill(area, 11.0, theme.surface);
            canvas.stroke(area, 11.0, theme.outline, 1.0);
            canvas.clip(area.inset(1.0), |canvas| {
                let mut y = area.y + MENU_PADDING - scroll;
                for (index, item) in items.iter().enumerate() {
                    let row = rect(
                        area.x + MENU_PADDING,
                        y,
                        area.width - 2.0 * MENU_PADDING,
                        item.height(),
                    );
                    y += item.height();
                    let Some(action) = &item.action else {
                        if item.label.is_empty() {
                            let line = rect(row.x + 11.0, row.y + 5.0, row.width - 22.0, 1.0);
                            canvas.fill(line, 0.0, theme.divider);
                        } else {
                            let text = rect(row.x + 11.0, row.y + 4.0, row.width - 22.0, 20.0);
                            let color = theme.tertiary;
                            canvas.text(&item.label, Style::Caption, text, Align::Start, color);
                        }
                        continue;
                    };
                    let hover = self.hover(canvas, ("menu", index), row);
                    let active = hover.max(f32::from(u8::from(selected == Some(index))));
                    let (fill, color) = match (item.danger, item.checked) {
                        (true, _) => (theme.danger.alpha(0.1), theme.danger),
                        (_, true) => (theme.tinted, theme.accent),
                        _ => (theme.tinted, theme.text),
                    };
                    canvas.fill(row, 7.0, fill.fade(active));
                    let label = rect(row.x + 11.0, row.y, row.width - 22.0, row.height);
                    let mut hint = 0.0;
                    if !item.hint.is_empty() {
                        let color = theme.tertiary;
                        hint = canvas.text(&item.hint, Style::Caption, label, Align::End, color);
                    } else if item.checked {
                        hint = 14.0;
                        let mark = rect(label.right() - hint, row.y, hint, row.height);
                        canvas.icon(Icon::Check, hint, mark, theme.icon);
                    }
                    let label = rect(label.x, label.y, label.width - hint - 8.0, label.height);
                    canvas.text(&item.label, Style::Label, label, Align::Start, color);
                    self.on_click(canvas, row, action.clone());
                }
            });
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
            menu.scroll = menu
                .scroll
                .min(top)
                .max(top + ITEM + 2.0 * MENU_PADDING - (self.frame.height - 24.0));
        }
    }

    pub fn draw_dialog(&mut self, canvas: &mut Canvas) {
        let theme = self.theme;
        let Some(dialog) = &self.dialog else { return };
        let (title, message, confirm) =
            (dialog.title.clone(), dialog.message.clone(), dialog.confirm);
        let (has_field, danger) = (dialog.field.is_some(), dialog.danger);

        let open = self.motion.approach(("dialog", &title), 0.0, 1.0, FAST);
        let page = self.frame.full();
        let veil = Color::hex(0x0e1217).alpha(if theme.dark { 0.5 } else { 0.24 });
        canvas.fill(page, 0.0, veil.fade(open));
        self.on_click(canvas, page, Action::Nothing);

        const PADDING: f32 = 22.0;
        let width = 312.0;
        let inner = width - 2.0 * PADDING;
        let heading = canvas.layout(&title, Style::Heading, inner, 3);
        let text = canvas.layout(&message, Style::Label, inner, 8);
        let body = if has_field { 40.0 } else { text.height };
        let height = PADDING + heading.height + 10.0 + body + 22.0 + 38.0 + PADDING - 2.0;
        let area = rect(
            (self.frame.width - width) / 2.0,
            (self.frame.height - height) / 2.0 - 14.0,
            width,
            height,
        );

        let opacity = canvas.opacity;
        canvas.opacity *= open;
        let center = (self.frame.width / 2.0, area.y + height / 2.0);
        canvas.zoom(0.96 + 0.04 * open, center, |canvas| {
            canvas.shadow(area.offset(0.0, 8.0), 14.0, 28.0, theme.shade * 1.3);
            canvas.fill(area, 14.0, theme.surface);
            canvas.stroke(area, 14.0, theme.outline, 1.0);
            let x = area.x + PADDING;
            canvas.draw_layout(&heading, x, area.y + PADDING - 2.0, theme.text);
            let y = area.y + PADDING + heading.height + 10.0;
            if has_field {
                let field = rect(x, y, inner, 40.0);
                self.draw_field(canvas, Focus::Dialog, field, "名称", (12.0, 12.0));
            } else {
                canvas.draw_layout(&text, x, y, theme.secondary);
            }
            let half = (inner - 10.0) / 2.0;
            let button = rect(x, area.bottom() - PADDING - 36.0, half, 38.0);
            let kind = if danger {
                Button::Danger
            } else {
                Button::Primary
            };
            self.draw_button(canvas, button, confirm, kind, Action::Confirm);
            let cancel = button.offset(half + 10.0, 0.0);
            self.draw_button(canvas, cancel, "取消", Button::Plain, Action::Cancel);
        });
        canvas.opacity = opacity;
    }

    /// First start: introduces Xuan and asks whether it may use Win+V.
    pub fn draw_welcome(&mut self, canvas: &mut Canvas) {
        let theme = self.theme;
        let full_opacity = canvas.opacity;
        let line = |app: &mut Self, canvas: &mut Canvas, order: u32| {
            let speed = GENTLE - 2.0 * order as f32;
            let appear = app.motion.approach(("welcome", order), 0.0, 1.0, speed);
            canvas.opacity = full_opacity * appear;
            16.0 * (1.0 - appear)
        };

        const LEFT: f32 = 28.0;
        let space = self.frame.width - 2.0 * LEFT;
        let shift = line(self, canvas, 0);
        let program = std::env::current_exe().unwrap_or_default();
        if let Some(icon) = self.file_icon(canvas, &program) {
            canvas.bitmap(&icon, rect(LEFT, 56.0 + shift, 52.0, 52.0), 0.0);
        }

        let shift = line(self, canvas, 1);
        for (text, style, y, height, color) in [
            ("开始使用 Xuan", Style::Title, 124.0, 34.0, theme.text),
            (
                "复制过的文字、图片和文件，都能在这里找回来。",
                Style::Label,
                162.0,
                20.0,
                theme.secondary,
            ),
            ("用哪个快捷键打开？", Style::Medium, 218.0, 21.0, theme.text),
        ] {
            let row = rect(LEFT, y + shift, space, height);
            canvas.text(text, style, row, Align::Start, color);
        }

        let shift = line(self, canvas, 2);
        let own = shortcut_keys(self.settings.panel_shortcut);
        let own: Vec<&str> = own.iter().map(String::as_str).collect();
        let mut y = 250.0 + shift;
        for (take, keys, text, height) in [
            (
                true,
                &["Win", "V"][..],
                "代替系统自带的剪贴板。会重启一次资源管理器：\n\
                 任务栏闪一下，打开的文件夹窗口会关闭。",
                110.0,
            ),
            (false, &own, "不改动系统设置，立即可用。", 92.0),
        ] {
            let card = rect(LEFT, y, space, height);
            y += height + 10.0;
            let hover = if self.busy {
                0.0
            } else {
                self.hover(canvas, ("welcome", take), card)
            };
            canvas.fill(card, 12.0, theme.sheet);
            canvas.fill(card, 12.0, theme.tinted.fade(hover));
            canvas.stroke(card, 12.0, theme.outline.mix(theme.icon, hover), 1.0);
            let inner = rect(card.x + 18.0, card.y, card.width - 36.0, card.height);
            let middle = card.y + 34.0;
            // Drawn once outside of the panel to find out how wide the keys are.
            let width = 2.0 * self.frame.width
                - self.draw_keys(canvas, keys, 2.0 * self.frame.width, middle, 32.0);
            self.draw_keys(canvas, keys, inner.x + width, middle, 32.0);
            if take {
                let mark = rect(inner.x, middle - 10.0, inner.width, 20.0);
                canvas.text("推荐", Style::Label, mark, Align::End, theme.accent);
            }
            for (index, text) in text.lines().enumerate() {
                let y = card.y + 59.0 + 18.0 * index as f32;
                let row = rect(inner.x, y, inner.width, 18.0);
                canvas.text(text, Style::Caption, row, Align::Start, theme.secondary);
            }
            if !self.busy {
                self.on_click(canvas, card, Action::Option(Choice::Welcome(take)));
            }
        }

        let shift = line(self, canvas, 3);
        let (text, color) = if self.busy {
            ("正在重启资源管理器…", theme.accent)
        } else {
            ("选好之后，随时可以在设置里更改。", theme.tertiary)
        };
        let row = rect(LEFT, 474.0 + shift, space, 18.0);
        canvas.text(text, Style::Caption, row, Align::Start, color);
        canvas.opacity = full_opacity;
    }

    pub fn leave_welcome(&mut self) {
        self.view = View::List;
        self.entrance += 1;
        self.set_focus(Some(Focus::Search));
    }
}
