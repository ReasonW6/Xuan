//! Things on top of the pages: menus, dialogs, messages and the welcome page.

use windows::Win32::UI::Input::KeyboardAndMouse::*;

use super::app::{Action, App, Focus, View};
use super::canvas::{Align, Canvas, Rect, Style, rect};
use super::field::Field;
use super::icons::Icon;
use super::motion::{FAST, GENTLE, SMOOTH};
use super::options::{Choice, shortcut_keys};
use super::widgets::{BUTTON, Button, MARGIN, ROUND, keys_width};

const ITEM: f32 = 32.0;
const TITLE: f32 = 27.0;
const SEPARATOR: f32 = 9.0;
const MENU_PADDING: f32 = 5.0;
const MENU_ROUND: f32 = 8.0;
/// Space between a menu and what it belongs to, and between it and the edges of the panel.
const MENU_GAP: f32 = 6.0;
const MENU_MARGIN: f32 = MARGIN;

#[derive(Clone)]
pub struct MenuItem {
    label: String,
    hint: String,
    icon: Option<Icon>,
    /// `None` for separators and titles.
    action: Option<Action>,
    danger: bool,
    /// The one that is shown at the moment.
    chosen: bool,
    /// Can be on or off, for items that leave the menu open.
    switch: Option<bool>,
}

impl MenuItem {
    pub fn new(label: &str, action: Action) -> Self {
        Self {
            action: Some(action),
            ..Self::title(label)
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
            icon: None,
            action: None,
            danger: false,
            chosen: false,
            switch: None,
        }
    }

    pub fn icon(self, icon: Icon) -> Self {
        Self {
            icon: Some(icon),
            ..self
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

    pub fn chosen(self, chosen: bool) -> Self {
        Self { chosen, ..self }
    }

    pub fn switch(self, on: bool) -> Self {
        Self {
            switch: Some(on),
            ..self
        }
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
    /// What the menu belongs to, in window coordinates. It never covers that.
    anchor: Rect,
    /// Which sides of menu and anchor are in line.
    align: Align,
    pub items: Vec<MenuItem>,
    selected: Option<usize>,
    /// The item that the highlight is on or was on last, and how often it appeared.
    lit: (usize, u32),
    /// Where the mouse was. It only selects something when it moves.
    mouse: Option<(f32, f32)>,
    pub scroll: f32,
    /// Height of what can be seen of it.
    visible: f32,
    /// The entry whose menu this is.
    pub owner: Option<i64>,
    /// Tells menus apart, so each one opens with an animation.
    serial: u32,
}

/// Where a menu of this size goes within `page`: below the anchor, above it, or beside it. If it
/// fits nowhere, it gets shorter.
fn place_menu(anchor: Rect, align: Align, (width, height): (f32, f32), page: Rect) -> Rect {
    let x = match align {
        Align::Start => anchor.x,
        Align::Center => anchor.x + (anchor.width - width) / 2.0,
        Align::End => anchor.right() - width,
    };
    let x = x.min(page.right() - width).max(page.x);
    let (below, above) = (anchor.bottom() + MENU_GAP, anchor.y - MENU_GAP);
    let (under, over) = (page.bottom() - below, above - page.y);
    if height <= under {
        return rect(x, below, width, height);
    }
    if height <= over {
        return rect(x, above - height, width, height);
    }
    let middle = anchor.y + anchor.height / 2.0;
    let height = height.min(page.height);
    let y = (middle - height / 2.0)
        .min(page.bottom() - height)
        .max(page.y);
    let (before, after) = (anchor.x - MENU_GAP - width, anchor.right() + MENU_GAP);
    if before >= page.x {
        rect(before, y, width, height)
    } else if after + width <= page.right() {
        rect(after, y, width, height)
    } else if under >= over {
        rect(x, below, width, under)
    } else {
        rect(x, page.y, width, over)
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
    /// Whether the panel closes then.
    DiscardChanges(bool),
}

pub struct Dialog {
    pub kind: DialogKind,
    title: String,
    message: String,
    confirm: &'static str,
    /// Something is lost for good.
    danger: bool,
    /// Enter alone does not confirm it, because it is pressed out of habit.
    needs_control: bool,
    pub field: Option<Field>,
}

impl Dialog {
    pub fn with_field(kind: DialogKind, title: &str, text: &str, confirm: &'static str) -> Self {
        let mut field = Field::with_text(text);
        field.key(super::field::Key::SelectAll, false, false);
        Self {
            kind,
            title: title.to_owned(),
            message: String::new(),
            confirm,
            danger: false,
            needs_control: false,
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
            needs_control: false,
            field: None,
        }
    }

    /// Something that cannot be undone.
    pub fn irrevocable(self) -> Self {
        Self {
            needs_control: true,
            ..self.danger()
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
        let button = if undo { 108.0 } else { 0.0 };
        let width = layout.width + 32.0 + button;
        let height = layout.height + 20.0;
        let area = rect(
            (self.frame.width - width) / 2.0,
            self.frame.height - MARGIN - height + 24.0 * (1.0 - shown),
            width,
            height,
        );
        let radius = ROUND;
        let opacity = canvas.opacity;
        canvas.opacity *= shown;
        canvas.shadow(area.offset(0.0, 4.0), radius, 14.0, theme.shade);
        canvas.fill(area, radius, theme.ink);
        canvas.stroke(area, radius, theme.ink_rim, 1.0);
        canvas.draw_layout(&layout, area.x + 16.0, area.y + 10.0, theme.on_ink);
        self.on_click(canvas, area, Action::Nothing);
        if undo && self.toast.is_some() {
            let undo = rect(area.right() - 108.0, area.y + 5.0, 102.0, height - 10.0);
            let hover = self.hover(canvas, "undo", undo);
            canvas.fill(undo, 6.0, theme.on_ink.alpha(0.12 * hover));
            let line = rect(undo.x + 12.0, undo.y, undo.width - 24.0, undo.height);
            canvas.text(
                "撤销",
                Style::LabelMedium,
                line,
                Align::Start,
                theme.ink_accent,
            );
            let color = theme.on_ink.alpha(0.78);
            canvas.text("Ctrl+Z", Style::Caption, line, Align::End, color);
            self.on_click(canvas, undo, Action::Undo);
        }
        canvas.opacity = opacity;
    }

    // ---- menus ----

    pub fn open_menu(
        &mut self,
        anchor: Rect,
        align: Align,
        owner: Option<i64>,
        items: Vec<MenuItem>,
    ) {
        self.close_menu();
        self.menus += 1;
        self.menu = Some(Menu {
            anchor,
            align,
            items,
            selected: None,
            lit: (0, 0),
            mouse: self.mouse,
            scroll: 0.0,
            visible: f32::MAX,
            owner,
            serial: self.menus,
        });
    }

    /// The menu stays visible while it fades out.
    pub fn close_menu(&mut self) {
        if let Some(menu) = self.menu.take() {
            self.leaving_menu = Some(menu);
        }
    }

    pub fn draw_menu(&mut self, canvas: &mut Canvas) {
        if let Some(mut menu) = self.leaving_menu.take() {
            let name = ("menu", menu.serial);
            let shown = self.motion.approach(name, 0.0, 0.0, 1.3 * FAST);
            if shown > 0.02 {
                self.interactive = false;
                self.draw_menu_at(canvas, &mut menu, shown);
                self.interactive = true;
                self.leaving_menu = Some(menu);
            }
        }
        if let Some(mut menu) = self.menu.take() {
            let name = ("menu", menu.serial);
            let shown = self.motion.approach(name, 0.0, 1.0, SMOOTH);
            // A click anywhere else closes the menu.
            self.on_click(canvas, self.frame.full(), Action::CloseMenu);
            self.draw_menu_at(canvas, &mut menu, shown);
            self.menu = Some(menu);
        }
    }

    /// Where a menu is with all of its items, and whether they have a column for icons.
    fn menu_area(&self, canvas: &mut Canvas, menu: &Menu) -> (Rect, bool) {
        let has_icons = menu
            .items
            .iter()
            .any(|item| item.icon.is_some() || item.switch.is_some());
        let mut width: f32 = 0.0;
        for item in &menu.items {
            let label = canvas.layout(&item.label, Style::Label, 1000.0, 1).width;
            let hint = canvas.layout(&item.hint, Style::Caption, 1000.0, 1).width;
            width = width.max(label + if hint > 0.0 { hint + 28.0 } else { 0.0 });
        }
        let around = 2.0 * (MENU_PADDING + 10.0) + if has_icons { 26.0 } else { 0.0 };
        let width = (width + around).ceil().clamp(156.0, 252.0);
        let height = menu.items.iter().map(MenuItem::height).sum::<f32>() + 2.0 * MENU_PADDING;
        let page = self.frame.full().inset(MENU_MARGIN);
        let area = place_menu(menu.anchor, menu.align, (width, height), page);
        (area, has_icons)
    }

    /// `shown` is 0 to 1 while the menu opens or closes.
    fn draw_menu_at(&mut self, canvas: &mut Canvas, menu: &mut Menu, shown: f32) {
        let theme = self.theme;
        let (area, has_icons) = self.menu_area(canvas, menu);
        let content = menu.items.iter().map(MenuItem::height).sum::<f32>() + 2.0 * MENU_PADDING;
        menu.scroll = menu.scroll.clamp(0.0, (content - area.height).max(0.0));
        menu.visible = area.height;
        self.on_click(canvas, area, Action::Nothing);

        let opacity = canvas.opacity;
        canvas.opacity *= (1.6 * shown).min(1.0);
        let clip = self.clip;
        self.clip = area;
        // It grows out of what it belongs to.
        let middle = |start: f32, length: f32| start + length / 2.0;
        let origin = (
            middle(menu.anchor.x, menu.anchor.width).clamp(area.x, area.right()),
            middle(menu.anchor.y, menu.anchor.height).clamp(area.y, area.bottom()),
        );
        canvas.zoom(0.9 + 0.1 * shown, origin, |canvas| {
            canvas.shadow(area.offset(0.0, 8.0), MENU_ROUND, 24.0, theme.shade * 1.15);
            canvas.fill(area, MENU_ROUND, theme.surface);
            canvas.stroke(area, MENU_ROUND, theme.rim, 1.0);
            canvas.clip(area.inset(1.0), |canvas| {
                self.draw_menu_items(canvas, menu, area, has_icons, shown);
            });
        });
        self.clip = clip;
        canvas.opacity = opacity;
    }

    fn draw_menu_items(
        &mut self,
        canvas: &mut Canvas,
        menu: &mut Menu,
        area: Rect,
        has_icons: bool,
        shown: f32,
    ) {
        let theme = self.theme;
        let mut y = area.y + MENU_PADDING - menu.scroll;
        let mut rows = Vec::new();
        for item in &menu.items {
            let width = area.width - 2.0 * MENU_PADDING;
            rows.push(rect(area.x + MENU_PADDING, y, width, item.height()));
            y += item.height();
        }
        if self.interactive && self.mouse != menu.mouse {
            menu.mouse = self.mouse;
            menu.selected = (0..rows.len()).find(|index| {
                menu.items[*index].action.is_some() && self.is_over(canvas, rows[*index])
            });
        }

        // One highlight for all items, which glides from one to the next.
        let lit = ("menu lit", menu.serial);
        let light = self.motion.toggle(lit, menu.selected.is_some(), FAST);
        if let Some(selected) = menu.selected {
            // It appears where it is needed and does not come from where it was last.
            menu.lit = (selected, menu.lit.1 + u32::from(light < 0.1));
        }
        if let (Some(item), Some(row)) = (menu.items.get(menu.lit.0), rows.get(menu.lit.0)) {
            let name = ("menu highlight", menu.serial, menu.lit.1);
            let top = row.y - area.y + menu.scroll;
            let top = self.motion.follow(name, top, 1.4 * FAST);
            let highlight = rect(row.x, area.y + top - menu.scroll, row.width, row.height);
            let color = if item.danger {
                theme.danger.alpha(0.12)
            } else {
                theme.tinted
            };
            canvas.fill(highlight, 6.0, color.fade(light));
        }

        let opacity = canvas.opacity;
        for (index, (item, row)) in menu.items.iter().zip(rows).enumerate() {
            // Items appear one after another.
            let delay = 0.05 * index.min(8) as f32;
            canvas.opacity = opacity * ((shown - delay) / (1.0 - delay)).clamp(0.0, 1.0);
            let Some(action) = &item.action else {
                if item.label.is_empty() {
                    let line = rect(row.x + 10.0, row.y + 4.0, row.width - 20.0, 1.0);
                    canvas.fill(line, 0.0, theme.divider);
                } else {
                    let text = rect(row.x + 10.0, row.y + 4.0, row.width - 20.0, 20.0);
                    let color = theme.secondary;
                    canvas.text(&item.label, Style::Caption, text, Align::Start, color);
                }
                continue;
            };
            let (color, icon_color) = match (item.danger, item.chosen) {
                (true, _) => (theme.danger, theme.danger),
                (_, true) => (theme.accent, theme.accent),
                _ => (theme.text, theme.icon),
            };
            let mut label = rect(row.x + 10.0, row.y, row.width - 20.0, row.height);
            let column = rect(label.x, row.y + (row.height - 16.0) / 2.0, 16.0, 16.0);
            if let Some(on) = item.switch {
                let on = self
                    .motion
                    .toggle(("menu switch", menu.serial, index), on, FAST);
                self.draw_checkbox(canvas, column, on);
            } else if let Some(icon) = item.icon {
                canvas.icon(icon, 16.0, column, icon_color);
            }
            if has_icons {
                (label.x, label.width) = (label.x + 26.0, label.width - 26.0);
            }
            if !item.hint.is_empty() {
                let color = theme.secondary;
                let hint = canvas.text(&item.hint, Style::Caption, label, Align::End, color);
                label.width -= hint + 10.0;
            }
            canvas.text(&item.label, Style::Label, label, Align::Start, color);
            self.on_click(canvas, row, action.clone());
        }
        canvas.opacity = opacity;
    }

    /// `on` is 0 to 1.
    fn draw_checkbox(&self, canvas: &mut Canvas, area: Rect, on: f32) {
        let theme = self.theme;
        canvas.stroke(area, 4.5, theme.tertiary.fade(1.0 - on), 1.4);
        canvas.fill(area, 4.5, theme.primary.fade(on));
        if on > 0.0 {
            canvas.icon(Icon::Check, 11.0, area, theme.on_primary.fade(on));
        }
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
            VK_ESCAPE | VK_LEFT => self.close_menu(),
            _ => {}
        }
        if let Some(menu) = &mut self.menu
            && let Some(selected) = menu.selected
        {
            let top: f32 = menu.items[..selected].iter().map(MenuItem::height).sum();
            menu.scroll = menu
                .scroll
                .min(top)
                .max(top + ITEM + 2.0 * MENU_PADDING - menu.visible);
        }
    }

    /// Whether the dialog has to be confirmed with Ctrl+Enter.
    pub fn needs_control(&self) -> bool {
        self.dialog
            .as_ref()
            .is_some_and(|dialog| dialog.needs_control)
    }

    pub fn draw_dialog(&mut self, canvas: &mut Canvas) {
        let theme = self.theme;
        let Some(dialog) = &self.dialog else { return };
        let (title, message, confirm) =
            (dialog.title.clone(), dialog.message.clone(), dialog.confirm);
        let (has_field, danger) = (dialog.field.is_some(), dialog.danger);
        let needs_control = dialog.needs_control;

        let open = self.motion.approach(("dialog", &title), 0.0, 1.0, FAST);
        let page = self.frame.full();
        canvas.fill(page, 0.0, theme.veil.fade(open));
        self.on_click(canvas, page, Action::Nothing);

        const PADDING: f32 = 20.0;
        const ROUNDING: f32 = 12.0;
        let width = 308.0;
        let inner = width - 2.0 * PADDING;
        let heading = canvas.layout(&title, Style::Heading, inner, 3);
        let text = canvas.layout(&message, Style::Label, inner, 8);
        let body = if has_field { 38.0 } else { text.height };
        let height = PADDING + heading.height + 8.0 + body + 20.0 + BUTTON + PADDING;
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
            canvas.shadow(area.offset(0.0, 12.0), ROUNDING, 32.0, theme.shade * 1.5);
            canvas.fill(area, ROUNDING, theme.surface);
            canvas.stroke(area, ROUNDING, theme.rim, 1.0);
            let x = area.x + PADDING;
            canvas.draw_layout(&heading, x, area.y + PADDING - 2.0, theme.text);
            let y = area.y + PADDING + heading.height + 8.0;
            if has_field {
                let field = rect(x, y, inner, 38.0);
                self.draw_field(canvas, Focus::Dialog, field, "名称", (12.0, 12.0));
            } else {
                canvas.draw_layout(&text, x, y, theme.secondary);
            }
            let half = (inner - 8.0) / 2.0;
            let button = rect(x, area.bottom() - PADDING - BUTTON, half, BUTTON);
            let kind = if danger {
                Button::Danger
            } else {
                Button::Primary
            };
            let keys = if needs_control { "Ctrl+Enter" } else { "Enter" };
            let confirm = format!("{confirm}\t{keys}");
            self.draw_button(canvas, button, &confirm, kind, Action::Confirm);
            let cancel = button.offset(half + 8.0, 0.0);
            self.draw_button(canvas, cancel, "取消\tEsc", Button::Plain, Action::Cancel);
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

        const LEFT: f32 = MARGIN + 14.0;
        let space = self.frame.width - 2.0 * LEFT;
        let shift = line(self, canvas, 0);
        let program = std::env::current_exe().unwrap_or_default();
        if let Some(icon) = self.file_icon(canvas, &program) {
            // The icon has a transparent edge.
            canvas.bitmap(&icon, rect(LEFT - 2.0, 56.0 + shift, 52.0, 52.0), 0.0);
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
                "代替系统自带的剪贴板。\n\
                 会重启一次资源管理器，打开的文件夹窗口会关闭。",
                110.0,
            ),
            (false, &own, "不改动系统设置，立即可用。", 92.0),
        ] {
            let card = rect(MARGIN, y, self.frame.width - 2.0 * MARGIN, height);
            y += height + 10.0;
            let hover = if self.busy {
                0.0
            } else {
                self.hover(canvas, ("welcome", take), card)
            };
            let fill = theme.sheet.mix(theme.sheet_hover, hover);
            let line = theme.outline.fade(1.5).mix(theme.primary, hover);
            canvas.fill(card, ROUND, fill);
            canvas.stroke(card, ROUND, line, 1.0);
            let inner = rect(LEFT, card.y, space, card.height);
            let middle = card.y + 34.0;
            let width = keys_width(canvas, keys, 32.0);
            self.draw_keys(canvas, keys, inner.x + width, middle, 32.0);
            let arrow = rect(card.right() - 34.0, middle - 9.0, 18.0, 18.0);
            let color = theme.icon.mix(theme.accent, hover);
            canvas.icon(Icon::Next, 18.0, arrow, color);
            if take {
                let mark = rect(inner.x + width + 10.0, middle - 10.0, 40.0, 20.0);
                canvas.fill(mark, 10.0, theme.tinted);
                canvas.text("推荐", Style::Caption, mark, Align::Center, theme.accent);
            }
            for (index, text) in text.lines().enumerate() {
                let y = card.y + 58.0 + 20.0 * index as f32;
                let row = rect(inner.x, y, inner.width, 18.0);
                // What it costs is as important as what it does.
                canvas.text(text, Style::Label, row, Align::Start, theme.text);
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
        canvas.text(text, Style::Label, row, Align::Start, color);
        canvas.opacity = full_opacity;
    }

    pub fn leave_welcome(&mut self) {
        self.view = View::List;
        self.entrance += 1;
        self.set_focus(Some(Focus::Search));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: Rect = rect(10.0, 10.0, 360.0, 540.0);

    fn place(anchor: Rect, height: f32) -> Rect {
        let area = place_menu(anchor, Align::End, (200.0, height), PAGE);
        assert_eq!(area.intersect(&PAGE), area, "{area:?} leaves the panel");
        let shared = area.intersect(&anchor);
        assert_eq!(
            shared.width * shared.height,
            0.0,
            "{area:?} covers {anchor:?}"
        );
        area
    }

    #[test]
    fn only_what_cannot_be_undone_needs_more_than_enter() {
        let dialog = || Dialog::confirm(DialogKind::ClearHistory, "", "", "清空");
        assert!(!dialog().needs_control);
        assert!(!dialog().danger().needs_control);
        assert!(dialog().irrevocable().needs_control && dialog().irrevocable().danger);
    }

    #[test]
    fn menus_never_cover_their_button() {
        let button = |y: f32| rect(300.0, y, 26.0, 26.0);
        assert_eq!(
            place(button(100.0), 200.0),
            rect(126.0, 132.0, 200.0, 200.0)
        );
        assert_eq!(place(button(500.0), 200.0).bottom(), 494.0);
        // Too high for both sides: it goes to the left.
        assert_eq!(place(button(270.0), 400.0).right(), 294.0);
        assert_eq!(place(button(270.0), 2000.0).height, 540.0);
        for y in [0.0, 60.0, 200.0, 280.0, 400.0, 530.0] {
            for x in [14.0, 100.0, 180.0, 300.0, 340.0] {
                for height in [60.0, 250.0, 300.0, 900.0] {
                    place(rect(x, y, 26.0, 26.0), height);
                }
            }
        }
    }
}
