//! Things on top of the pages: menus, dialogs, messages and the welcome page.

use windows::Win32::UI::Input::KeyboardAndMouse::*;

use super::KeyPress;
use super::app::{Action, App, Focus, View};
use super::canvas::{Align, Canvas, Color, Layout, Rect, Style, rect};
use super::field::Field;
use super::fluent;
use super::glass::{Lean, Lens};
use super::icons::Icon;
use super::liquid::{mix, smooth};
use super::motion::{FAST, GENTLE, SMOOTH, Spring};
use super::options::{Choice, shortcut_keys};
use super::tags::name_of;
use super::widgets::{BUTTON, Button, MARGIN, keys_width};
use crate::store::Hue;

const ITEM: f32 = 32.0;
const TITLE: f32 = 27.0;
const SEPARATOR: f32 = 9.0;
/// Height of a line with a text field and of one with colors, and the distance between these.
const FIELD: f32 = 42.0;
const HUES: f32 = 36.0;
const HUE: f32 = 23.0;
/// Space for the dot before the name of a tag.
const DOT: f32 = 15.0;
/// Width of a menu with a field, which does not change with what is found.
const WIDE: f32 = 224.0;
const MENU_PADDING: f32 = 5.0;
const MENU_ROUND: f32 = 8.0;
const MENU_ROUND_GLASS: f32 = 18.0;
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
    /// The color of a tag, before its name.
    dot: Option<Color>,
    /// The color of the icon, if it has one of its own.
    tint: Option<Color>,
    /// Shows what else can be done with it, from a button at its end.
    more: Option<Action>,
    /// A choice of colors for this tag.
    hues: Option<(i64, Hue)>,
    /// The field for the names of tags.
    is_field: bool,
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
            dot: None,
            tint: None,
            more: None,
            hues: None,
            is_field: false,
        }
    }

    pub fn field() -> Self {
        Self {
            is_field: true,
            ..Self::title("")
        }
    }

    pub fn hues(tag: i64, hue: Hue) -> Self {
        Self {
            hues: Some((tag, hue)),
            ..Self::new("", Action::PaintTag(tag, hue.neighbor(1)))
        }
    }

    pub fn dot(self, color: Color) -> Self {
        Self {
            dot: Some(color),
            ..self
        }
    }

    pub fn tint(self, color: Color) -> Self {
        Self {
            tint: Some(color),
            ..self
        }
    }

    pub fn more(self, more: Action) -> Self {
        Self {
            more: Some(more),
            ..self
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

    #[cfg(test)]
    pub fn does(&self, action: &Action) -> bool {
        self.action.as_ref() == Some(action)
    }

    fn height(&self) -> f32 {
        match (&self.action, self.label.is_empty()) {
            _ if self.is_field => FIELD,
            _ if self.hues.is_some() => HUES,
            (Some(_), _) => ITEM,
            (None, true) => SEPARATOR,
            (None, false) => TITLE,
        }
    }
}

/// Stands in the menu of an entry that was cleaned up meanwhile.
pub const LOST: &str = "这个条目已经不在了";
/// The mouse can move this far without a meaning while keys are used in a menu.
const TOUCHED: f32 = 4.0;

/// What is in a menu that changes while it is open.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Contents {
    Entry(i64),
    Groups,
    /// What can be done with several entries that are chosen.
    Marked,
    /// All tags, for this entry.
    Tags(i64),
    /// One of them, and the entry on which it was chosen.
    Tag(i64, Option<i64>),
}

pub struct Menu {
    /// What the menu belongs to, in window coordinates. It never covers that.
    anchor: Rect,
    /// The button that opened it, from which it grows and into which it goes back. The anchor can
    /// be larger, to put the menu in line with something else.
    pub button: Rect,
    /// Which sides of menu and anchor are in line.
    align: Align,
    pub items: Vec<MenuItem>,
    selected: Option<usize>,
    /// The item that the highlight is on or was on last, and how often it appeared.
    lit: (usize, u32),
    /// Where the mouse was. It only selects something when it moves.
    mouse: Option<(f32, f32)>,
    /// Whether a key was used since then in a menu with a field. Whoever types can touch the mouse,
    /// so it has to move a little further at first.
    pub rests: bool,
    pub scroll: f32,
    /// Height of what can be seen of it.
    visible: f32,
    /// The entry whose menu this is.
    pub owner: Option<i64>,
    /// Tells menus apart, so each one opens with an animation.
    serial: u32,
    /// Counts how often it got other items.
    turns: u32,
    pub contents: Option<Contents>,
    /// What was in its place before, to go back to.
    before: Vec<Contents>,
    /// Its height at least, so that it stays where it is while less is found.
    least: f32,
}

impl Menu {
    /// Whether names can be typed in it.
    pub fn has_field(&self) -> bool {
        matches!(self.contents, Some(Contents::Tags(_)))
    }

    /// Whether nothing can be done in it but to read this.
    #[cfg(test)]
    pub fn only_tells(&self, text: &str) -> bool {
        let mut items = self.items.iter();
        items.all(|item| item.action.is_none()) && self.items.last().unwrap().label == text
    }

    #[cfg(test)]
    pub fn chosen(&self) -> Option<usize> {
        self.selected
    }

    fn content_height(&self) -> f32 {
        self.items.iter().map(MenuItem::height).sum::<f32>() + 2.0 * MENU_PADDING
    }

    fn rest(&mut self, mouse: Option<(f32, f32)>) {
        (self.mouse, self.rests) = (mouse, self.has_field());
    }

    /// Scrolls to the chosen item.
    fn reveal(&mut self) {
        if let Some(selected) = self.selected {
            let before = &self.items[..selected];
            let top: f32 = before.iter().map(MenuItem::height).sum();
            // What is above the first item, such as the field, is seen with it.
            let is_first = before.iter().all(|item| item.action.is_none());
            self.scroll = self
                .scroll
                .min(if is_first { 0.0 } else { top })
                .max(top + ITEM + 2.0 * MENU_PADDING - self.visible);
        }
    }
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
    /// Puts all entries that are chosen into it.
    NewGroupOfMarked,
    RenameGroup(i64),
    DeleteGroup(i64),
    RenameTag(i64),
    DeleteTag(i64),
    ClearHistory,
    /// Asks for the password of a backup that is written or restored.
    Backup,
    Restore,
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

    /// What has to be known before something is typed.
    pub fn with_message(self, message: &str) -> Self {
        Self {
            message: message.to_owned(),
            ..self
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
        if self.theme.glass {
            return self.draw_glass_toast(canvas);
        }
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
        let radius = theme.round;
        let opacity = canvas.opacity;
        canvas.opacity *= shown;
        canvas.shadow(area.offset(0.0, 4.0), radius, 14.0, theme.shade);
        canvas.fill(area, radius, theme.ink);
        canvas.stroke(area, radius, theme.ink_rim, 1.0);
        self.draw_message(
            canvas,
            &layout,
            area,
            undo,
            [theme.on_ink, theme.ink_accent],
        );
        canvas.opacity = opacity;
    }

    /// What is written on a message, in the colors of the text and of its button.
    fn draw_message(
        &mut self,
        canvas: &mut Canvas,
        layout: &Layout,
        area: Rect,
        undo: bool,
        [ink, accent]: [Color; 2],
    ) {
        canvas.draw_layout(layout, area.x + 16.0, area.y + 10.0, ink);
        self.on_click(canvas, area, Action::Nothing);
        if undo && self.toast.is_some() {
            let undo = rect(
                area.right() - 108.0,
                area.y + 5.0,
                102.0,
                area.height - 10.0,
            );
            let hover = self.hover(canvas, "undo", undo);
            let round = self.theme.round_icon(false);
            canvas.fill(undo, round, ink.alpha(0.12 * hover));
            let line = rect(undo.x + 12.0, undo.y, undo.width - 24.0, undo.height);
            canvas.text("撤销", Style::LabelMedium, line, Align::Start, accent);
            let color = ink.alpha(0.78);
            canvas.text("Ctrl+Z", Style::Caption, line, Align::End, color);
            self.on_click(canvas, undo, Action::Undo);
        }
    }

    /// A message on glass. The panel leans in to the place where it is about to appear, and a
    /// ripple runs across it as it lets go.
    fn draw_glass_toast(&mut self, canvas: &mut Canvas) {
        const LEAN: f32 = 0.36;
        const RIPPLE: f32 = 1.1;
        const RELEASE: f32 = 0.22;
        let theme = self.theme;
        let time = self.motion.time();
        if let Some(toast) = &self.toast {
            // Another message takes the place of the last one without a stir, even while that one
            // fades out.
            let stirs = self.last_toast.is_none() && self.motion.is_enabled();
            self.last_toast = Some((toast.text.clone(), toast.undo));
            self.toast_time
                .get_or_insert(if stirs { 0.0 } else { 10.0 });
        }
        let is_shown = self.toast.is_some();
        let Some((text, undo)) = self.last_toast.clone() else {
            return;
        };
        let layout = canvas.layout(&text, Style::Label, self.frame.width - 96.0, 3);
        let button = if undo { 108.0 } else { 0.0 };
        let (width, height) = (layout.width + 32.0 + button, layout.height + 20.0);
        let area = rect(
            (self.frame.width - width) / 2.0,
            self.frame.height - MARGIN - height,
            width,
            height,
        );
        let middle = (area.x + width / 2.0, area.y + height / 2.0);

        if let Some(at) = self.toast_time {
            let ease = |part: f32| smooth(0.0, 1.0, part);
            let since = at - LEAN;
            let (pull, crest) = if since < 0.0 {
                let part = at / LEAN;
                (ease(part) * part, (0.0, 0.0))
            } else {
                let part = (since / RIPPLE).min(1.0);
                let reach = 420.0 * 1.15;
                let front = (0.08 + 0.92 * (1.0 - (1.0 - part).powf(2.4))) * reach;
                let strength = (1.0 - part).powf(1.2) * ease(since / 0.14) * ease(since / 0.12);
                ((1.0 - since / RELEASE).max(0.0).powi(2), (front, strength))
            };
            if since < RIPPLE {
                canvas.lean(&Lean {
                    point: middle,
                    span: 420.0,
                    pull,
                    haze: 24.0 * pull,
                    crest: (crest.0, 28.0, crest.1),
                    corner: theme.corner,
                    surface: theme.pane,
                });
            }
            let ends = since >= RIPPLE && !is_shown;
            self.toast_time = Some(at + time.min(10.0)).filter(|_| !ends);
            self.motion.go_on(since < RIPPLE);
        }
        // It grows once the panel is halfway in.
        let is_due = is_shown && self.toast_time.is_none_or(|at| at >= LEAN / 2.0);
        let shown = self.motion.toggle("message", is_due, 24.0);
        if shown <= 0.01 {
            if !is_shown {
                self.toast_time = self.toast_time.filter(|at| *at < LEAN + RIPPLE);
                if self.toast_time.is_none() {
                    self.last_toast = None;
                }
            }
            return;
        }
        let growth = self
            .motion
            .swing("toast size", 0.0, 1.0, Spring::new(16.0, 0.6));
        // It leaves out of focus and slightly larger.
        let (factor, blur) = if is_shown {
            (0.8 + 0.2 * growth, 0.0)
        } else {
            (1.03 - 0.03 * shown, 10.0 * (1.0 - shown))
        };
        let opacity = canvas.opacity;
        canvas.opacity *= shown;
        canvas.zoom(factor, middle, |canvas| {
            let radius = 22.0f32.min(height / 2.0);
            theme.float_shadow(canvas, area, radius, 1.0);
            canvas.glass(&theme.floating(area, radius, self.frame.full()));
            canvas.blurred(blur, |canvas| {
                self.draw_message(canvas, &layout, area, undo, [theme.text, theme.accent]);
            });
        });
        canvas.opacity = opacity;
    }

    // ---- menus ----

    pub fn open_menu(
        &mut self,
        (anchor, button): (Rect, Rect),
        align: Align,
        owner: Option<i64>,
        items: Vec<MenuItem>,
    ) {
        self.close_menu();
        self.stop_composing();
        self.menus += 1;
        self.menu = Some(Menu {
            anchor,
            button,
            align,
            items,
            selected: None,
            lit: (0, 0),
            mouse: self.mouse,
            rests: false,
            scroll: 0.0,
            visible: f32::MAX,
            owner,
            serial: self.menus,
            turns: 0,
            contents: None,
            before: Vec::new(),
            least: 0.0,
        });
    }

    /// Opens a menu that changes with what is done in it.
    pub fn open_contents(&mut self, contents: Contents, place: (Rect, Rect), align: Align) {
        let owner = match contents {
            Contents::Entry(id) | Contents::Tags(id) => Some(id),
            Contents::Tag(_, entry) => entry,
            Contents::Groups | Contents::Marked => None,
        };
        self.open_menu(place, align, owner, Vec::new());
        self.fill_menu(contents);
    }

    /// Shows something else in the place of the open menu, from where it goes back again.
    pub fn turn_menu(&mut self, contents: Contents) {
        if let Some(menu) = &mut self.menu {
            menu.before.extend(menu.contents);
            self.fill_menu(contents);
        }
    }

    fn fill_menu(&mut self, contents: Contents) {
        self.tag_search = Field::default();
        if let Some(menu) = &mut self.menu {
            (menu.contents, menu.least, menu.selected) = (Some(contents), 0.0, None);
        }
        self.focus_menu();
        self.refresh_menu();
        if matches!(contents, Contents::Tags(_)) {
            self.choose_first_item();
        }
    }

    /// The field of a menu has the focus as long as it is there.
    pub fn focus_menu(&mut self) {
        if self.menu.as_ref().is_some_and(Menu::has_field) {
            self.set_focus(Some(Focus::Tag));
        } else if self.focus == Some(Focus::Tag) {
            self.set_focus(self.page_focus());
        }
    }

    /// Shows what has changed since the menu was opened.
    pub fn refresh_menu(&mut self) {
        let contents = self.menu.as_ref().and_then(|menu| menu.contents);
        let items = match contents {
            Some(Contents::Entry(id)) => self.entry_menu(id),
            Some(Contents::Groups) => self.groups_menu(),
            Some(Contents::Marked) => self.marked_menu(),
            Some(Contents::Tags(id)) => self.tags_menu(id),
            Some(Contents::Tag(tag, entry)) => self.tag_menu(tag, entry),
            None => return,
        };
        if let Some(menu) = &mut self.menu {
            let can_choose = |index: &usize| {
                let item: Option<&MenuItem> = items.get(*index);
                item.is_some_and(|item| item.action.is_some())
            };
            menu.selected = menu.selected.filter(can_choose);
            menu.items = items;
        }
    }

    /// The entry whose menu is open can be cleaned up meanwhile. The menu stays, because the next
    /// key would be for another entry without it.
    pub fn tell_lost_entry(&mut self) {
        let contents = self.menu.as_ref().and_then(|menu| menu.contents);
        if let Some(Contents::Entry(id) | Contents::Tags(id)) = contents
            && self.entry(id).is_none()
        {
            self.refresh_menu();
        }
        if contents == Some(Contents::Marked) {
            self.refresh_menu();
        }
    }

    /// The items are not the same as before.
    pub fn choose_first_item(&mut self) {
        if let Some(menu) = &mut self.menu {
            let mut items = menu.items.iter();
            menu.selected = items.position(|item| item.action.is_some());
            menu.scroll = 0.0;
            menu.turns += 1;
            menu.rest(self.mouse);
        }
    }

    pub fn choose_tag(&mut self, tag: i64) {
        let is_wanted = |item: &MenuItem| matches!(&item.more, Some(Action::TagMenu(other, _)) if *other == tag);
        if let Some(menu) = &mut self.menu
            && let Some(index) = menu.items.iter().position(is_wanted)
        {
            menu.selected = Some(index);
            menu.reveal();
        }
    }

    /// Goes back to what was in the menu before, or closes it.
    fn leave_menu(&mut self) {
        let Some(menu) = &mut self.menu else { return };
        let left = menu.contents;
        let Some(before) = menu.before.pop() else {
            return self.close_menu();
        };
        menu.turns += 1;
        self.fill_menu(before);
        match left {
            Some(Contents::Tag(tag, _)) => self.choose_tag(tag),
            _ => self.choose_first_item(),
        }
    }

    /// The menu stays visible while it fades out.
    pub fn close_menu(&mut self) {
        if let Some(menu) = self.menu.take() {
            self.leaving_menu = Some(menu);
        }
        self.focus_menu();
    }

    pub fn draw_menu(&mut self, canvas: &mut Canvas) {
        if self.theme.glass {
            return self.draw_glass_menus(canvas);
        }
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

    fn draw_glass_menus(&mut self, canvas: &mut Canvas) {
        if let Some(mut menu) = self.leaving_menu.take() {
            self.interactive = false;
            let stays = self.draw_glass_menu(canvas, &mut menu, false);
            self.interactive = true;
            if stays {
                self.leaving_menu = Some(menu);
            }
        }
        if let Some(mut menu) = self.menu.take() {
            self.on_click(canvas, self.frame.full(), Action::CloseMenu);
            self.draw_glass_menu(canvas, &mut menu, true);
            self.menu = Some(menu);
        }
    }

    /// The button that a menu belongs to grows into the menu, thrown towards the side on which it
    /// lies. Returns whether there is still something to see.
    fn draw_glass_menu(&mut self, canvas: &mut Canvas, menu: &mut Menu, is_open: bool) -> bool {
        const CLOSE: Spring = Spring::lasting(0.56, 0.1);
        let theme = self.theme;
        let (area, has_icons) = self.menu_area(canvas, menu);

        let goal = f32::from(u8::from(is_open));
        let serial = menu.serial;
        let mut swing = |part: &str, period: f32, bounce: f32| {
            let spring = if is_open {
                Spring::lasting(period, bounce)
            } else {
                CLOSE
            };
            self.motion.swing((part, serial), 0.0, goal, spring)
        };
        let open = swing("menu", 0.94, 0.18);
        // The side it is thrown to and its size, along the way to the button and across it.
        let along = (swing("edge", 0.43, 0.47), swing("size", 0.33, 0.0));
        let across = (
            swing("edge across", 0.54, 0.28),
            swing("size across", 0.58, 0.2),
        );
        if !is_open && open < 0.012 {
            return false;
        }
        let far = open.clamp(0.0, 1.0);

        let from = menu.button;
        let apart = |start: f32, end: f32, other: f32, other_end: f32| {
            start >= other_end - 0.5 || end <= other + 0.5
        };
        let is_apart_down = apart(area.y, area.bottom(), from.y, from.bottom());
        let is_apart_across = apart(area.x, area.right(), from.x, from.right());
        let is_down = is_apart_down || !is_apart_across;
        let axis = |from: (f32, f32), to: (f32, f32), (edge, size): (f32, f32)| {
            let half = |(_, length): (f32, f32)| length / 2.0;
            let middle = |(start, length): (f32, f32)| start + length / 2.0;
            let growth = half(to) - half(from);
            let way = middle(to) - middle(from);
            let one_sided = (way.abs() / growth.abs().max(1.0)).min(1.0);
            let sized = mix(edge, size, one_sided);
            let half = (half(from) + growth * sized).max(0.5);
            let side = if way == 0.0 { 0.0 } else { way.signum() };
            let middle = middle(from) + way * edge + one_sided * side * growth * (edge - sized);
            (middle - half, 2.0 * half)
        };
        let (x, width) = axis(
            (from.x, from.width),
            (area.x, area.width),
            if is_down { across } else { along },
        );
        let (y, height) = axis(
            (from.y, from.height),
            (area.y, area.height),
            if is_down { along } else { across },
        );
        let body = rect(x, y, width, height);
        // Round like a drop for most of the way.
        let half = width.min(height) / 2.0;
        let own = MENU_ROUND_GLASS.min(half);
        let radius = mix(half, own, smooth(0.55, 0.85, far));

        self.on_click(canvas, area, Action::Nothing);
        let shown = smooth(0.0, 0.1, far);
        let opacity = canvas.opacity;
        canvas.opacity *= shown;
        theme.float_shadow(canvas, body, radius, smooth(0.1, 0.7, far));
        let frost = smooth(0.0, 0.3, far);
        let lens = theme.floating(body, radius, self.frame.full());
        canvas.glass(&Lens {
            tint: lens.tint * frost,
            frost_mix: lens.frost_mix * frost,
            ..lens
        });
        // What is written on it comes into focus as the glass settles.
        let text = if is_open {
            smooth(0.3, 0.7, far)
        } else {
            smooth(0.55, 0.95, far)
        };
        if text > 0.0 {
            canvas.opacity = opacity * text;
            let clip = self.clip;
            self.clip = area;
            let size = 1.0 - 0.22 * (1.0 - far).powf(1.5) * (1.0 - text);
            let origin = (x + width / 2.0, y + height / 2.0);
            let inside = body.intersect(&area).inset(1.0);
            let blur = 8.0 * (1.0 - text);
            // There can be glass on it once it is in focus, and it comes up from then on.
            let caps = smooth(if is_open { 0.85 } else { 0.95 }, 1.0, far);
            let draw = |canvas: &mut Canvas| {
                canvas.zoom(size, origin, |canvas| {
                    self.draw_menu_items(canvas, menu, area, has_icons, (1.0, caps));
                });
            };
            if radius > own + 0.5 {
                canvas.masked(body.inset(1.0), radius - 1.0, blur, draw);
            } else {
                canvas.clip(inside, |canvas| canvas.blurred(blur, draw));
            }
            self.clip = clip;
        }
        canvas.opacity = opacity;
        true
    }

    /// Where a menu is with all of its items, and whether they have a column for icons.
    fn menu_area(&mut self, canvas: &mut Canvas, menu: &mut Menu) -> (Rect, bool) {
        let has_icons = menu
            .items
            .iter()
            .any(|item| item.icon.is_some() || item.switch.is_some());
        let mut width: f32 = 0.0;
        for item in &menu.items {
            let label = canvas.layout(&item.label, Style::Label, 1000.0, 1).width;
            let hint = canvas.layout(&item.hint, Style::Caption, 1000.0, 1).width;
            let hint = if hint > 0.0 { hint + 28.0 } else { 0.0 };
            let dot = if item.dot.is_some() { DOT } else { 0.0 };
            width = width.max(label + hint + dot);
        }
        let around = 2.0 * (MENU_PADDING + 10.0) + if has_icons { 26.0 } else { 0.0 };
        let mut width = (width + around).ceil().clamp(156.0, 252.0);
        let content = menu.content_height();
        if menu.has_field() {
            width = WIDE;
            menu.least = menu.least.max(content);
        } else if menu.items.iter().any(|item| item.hues.is_some()) {
            let hues = HUE * Hue::ALL.len() as f32;
            width = width.max(hues + 2.0 * (MENU_PADDING + 6.0));
        }
        let height = content.max(menu.least);
        let page = self.frame.full().inset(MENU_MARGIN);
        let mut area = place_menu(menu.anchor, menu.align, (width, height), page);
        // Its upper end stays where it is anyway.
        if area.y >= menu.anchor.bottom() {
            area.height = area.height.min(content);
        }
        menu.scroll = menu.scroll.clamp(0.0, (content - area.height).max(0.0));
        menu.visible = area.height;
        // It becomes another menu without a jump.
        let mut follow = |side: &str, target: f32| {
            let name = ("menu area", menu.serial, side);
            self.motion.follow(name, target, 1.4 * FAST)
        };
        let area = rect(
            follow("x", area.x),
            follow("y", area.y),
            follow("width", area.width),
            follow("height", area.height),
        );
        (area, has_icons)
    }

    /// `shown` is 0 to 1 while the menu opens or closes.
    fn draw_menu_at(&mut self, canvas: &mut Canvas, menu: &mut Menu, shown: f32) {
        let theme = self.theme;
        let (area, has_icons) = self.menu_area(canvas, menu);
        self.on_click(canvas, area, Action::Nothing);

        let opacity = canvas.opacity;
        canvas.opacity *= (1.6 * shown).min(1.0);
        let clip = self.clip;
        self.clip = area;
        // It grows out of what it belongs to.
        let middle = |start: f32, length: f32| start + length / 2.0;
        let origin = (
            middle(menu.button.x, menu.button.width).clamp(area.x, area.right()),
            middle(menu.button.y, menu.button.height).clamp(area.y, area.bottom()),
        );
        // Those of Windows slide instead.
        let (size, slide) = if theme.fluent {
            (1.0, fluent::slide_in(area, menu.button, shown))
        } else {
            (0.9 + 0.1 * shown, 0.0)
        };
        canvas.deform((size, size), origin, (0.0, slide), |canvas| {
            canvas.shadow(area.offset(0.0, 8.0), MENU_ROUND, 24.0, theme.shade * 1.15);
            canvas.fill(area, MENU_ROUND, theme.surface);
            canvas.stroke(area, MENU_ROUND, theme.rim, 1.0);
            canvas.clip(area.inset(1.0), |canvas| {
                self.draw_menu_items(canvas, menu, area, has_icons, (shown, 1.0));
            });
        });
        self.clip = clip;
        canvas.opacity = opacity;
    }

    /// `shown` and `caps` are 0 to 1, the latter for the glass of checkboxes.
    fn draw_menu_items(
        &mut self,
        canvas: &mut Canvas,
        menu: &mut Menu,
        area: Rect,
        has_icons: bool,
        (shown, caps): (f32, f32),
    ) {
        let theme = self.theme;
        let mut y = area.y + MENU_PADDING - menu.scroll;
        let mut rows = Vec::new();
        for item in &menu.items {
            let width = area.width - 2.0 * MENU_PADDING;
            rows.push(rect(area.x + MENU_PADDING, y, width, item.height()));
            y += item.height();
        }
        let has_moved = match (menu.mouse, self.mouse) {
            (Some(from), Some(to)) if menu.rests => (to.0 - from.0).hypot(to.1 - from.1) > TOUCHED,
            (from, to) => from != to,
        };
        if self.interactive && has_moved {
            (menu.mouse, menu.rests) = (self.mouse, false);
            let under = (0..rows.len()).find(|index| {
                // Each color has its own light.
                let item = &menu.items[*index];
                let is_item = item.action.is_some() && item.hues.is_none();
                is_item && self.is_over(canvas, rows[*index])
            });
            // What is typed is for the chosen item, wherever the mouse is.
            menu.selected = under.or(menu.selected.filter(|_| menu.has_field()));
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
            let color = if item.danger && !theme.fluent {
                theme.danger.alpha(0.12)
            } else {
                theme.subtle
            };
            let round = if theme.glass {
                13.0
            } else {
                theme.round.min(6.0)
            };
            canvas.fill(highlight, round, color.fade(light));
        }

        let opacity = canvas.opacity;
        for (index, (item, row)) in menu.items.iter().zip(rows).enumerate() {
            // Items appear one after another.
            let delay = 0.05 * index.min(8) as f32;
            canvas.opacity = opacity * ((shown - delay) / (1.0 - delay)).clamp(0.0, 1.0);
            if item.is_field {
                let field = rect(row.x + 3.0, row.y + 3.0, row.width - 6.0, FIELD - 10.0);
                self.draw_field(canvas, Focus::Tag, field, "查找或新建标签", (10.0, 10.0));
                continue;
            }
            if let Some((tag, hue)) = item.hues {
                self.draw_hues(canvas, row, (tag, hue), menu.serial);
                continue;
            }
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
                let name = ("menu switch", menu.serial, menu.turns, index);
                let on = self.motion.toggle(name, on, FAST);
                self.draw_checkbox(canvas, column, on, caps);
            } else if let Some(icon) = item.icon {
                canvas.icon(icon, 16.0, column, item.tint.unwrap_or(icon_color));
            }
            if has_icons {
                (label.x, label.width) = (label.x + 26.0, label.width - 26.0);
            }
            if let Some(color) = item.dot {
                let middle = row.y + row.height / 2.0;
                let dot = canvas.snap(rect(label.x, middle - 4.5, 9.0, 9.0));
                canvas.fill(dot, 4.5, color);
                (label.x, label.width) = (label.x + DOT, label.width - DOT);
            }
            // The button takes the place of the hint.
            let is_lit = menu.selected == Some(index);
            let more = item.more.as_ref().filter(|_| is_lit);
            if more.is_some() {
                label.width -= 24.0;
            } else if !item.hint.is_empty() {
                let color = theme.secondary;
                let hint = canvas.text(&item.hint, Style::Caption, label, Align::End, color);
                label.width -= hint + 10.0;
            }
            canvas.text(&item.label, Style::Label, label, Align::Start, color);
            self.on_click(canvas, row, action.clone());
            if let Some(more) = more {
                let button = rect(row.right() - 29.0, row.y + 3.0, 26.0, 26.0);
                let hover = self.hover(canvas, ("menu more", menu.serial, index), button);
                let round = if theme.glass {
                    13.0
                } else {
                    theme.round_icon(true)
                };
                canvas.fill(button, round, theme.subtle.fade(hover));
                let color = theme.icon.mix(theme.lit, hover);
                canvas.icon(Icon::More, 16.0, button, color);
                self.explain(canvas, button, "颜色和名称\t→");
                self.on_click(canvas, button, more.clone());
            }
        }
        canvas.opacity = opacity;
    }

    /// The colors that a tag can have. A click changes it at once.
    fn draw_hues(&mut self, canvas: &mut Canvas, row: Rect, (tag, chosen): (i64, Hue), menu: u32) {
        let theme = self.theme;
        let width = HUE * Hue::ALL.len() as f32;
        let (start, middle) = (row.x + (row.width - width) / 2.0, row.y + row.height / 2.0);
        for (index, hue) in Hue::ALL.into_iter().enumerate() {
            let x = start + HUE * index as f32;
            let area = rect(x, middle - HUE / 2.0, HUE, HUE);
            let hover = self.hover(canvas, ("hue", menu, hue), area);
            let is_chosen = hue == chosen;
            let on = self
                .motion
                .toggle(("hue chosen", menu, hue), is_chosen, FAST);
            let radius = 7.0 + 1.0 * hover.max(on);
            let circle = |radius: f32| {
                let (x, y) = (area.x + HUE / 2.0, area.y + HUE / 2.0);
                rect(x - radius, y - radius, 2.0 * radius, 2.0 * radius)
            };
            let paint = theme.tag(hue);
            canvas.fill(circle(radius), radius, paint.dot);
            let ring = circle(radius + 2.5);
            canvas.stroke(ring, radius + 2.5, paint.dot.fade(on), 1.5);
            self.explain(canvas, area, name_of(hue));
            self.on_click(canvas, area, Action::PaintTag(tag, hue));
        }
    }

    /// `on` is 0 to 1, and so is `cap`, which is for glass.
    fn draw_checkbox(&mut self, canvas: &mut Canvas, area: Rect, on: f32, cap: f32) {
        let theme = self.theme;
        if theme.glass {
            return self.draw_glass_checkbox(canvas, area, on, cap);
        }
        if theme.fluent {
            return self.draw_fluent_checkbox(canvas, area, on);
        }
        canvas.stroke(area, 4.5, theme.tertiary.fade(1.0 - on), 1.4);
        canvas.fill(area, 4.5, theme.primary.fade(on));
        if on > 0.0 {
            canvas.icon(Icon::Check, 11.0, area, theme.on_primary.fade(on));
        }
    }

    /// A key while a menu is open. What means nothing to it is for its field.
    pub fn menu_press(&mut self, press: KeyPress) {
        let Some(menu) = &self.menu else { return };
        let item = menu.selected.and_then(|index| menu.items.get(index));
        let more = item.and_then(|item| item.more.clone());
        let hues = item.and_then(|item| item.hues);
        let has_field = menu.has_field();
        if has_field && !self.tag_search.composition.is_empty() {
            return;
        }
        let is_at_end = !self.tag_search.can_delete_forward();
        match (press.key, hues, more) {
            // The key that has opened it.
            (VK_T, ..) if has_field && press.control => {
                if !press.repeated {
                    self.close_menu();
                }
            }
            // A key that is held would undo what it has just done, or go on in the next menu.
            (VK_RETURN, ..) | (VK_LEFT | VK_RIGHT, Some(_), _) if press.repeated => {}
            (VK_SPACE, ..) if press.repeated && !has_field => {}
            (VK_LEFT, Some((tag, hue)), _) => {
                self.perform(Action::PaintTag(tag, hue.neighbor(-1)));
            }
            (VK_RIGHT, Some((tag, hue)), _) => {
                self.perform(Action::PaintTag(tag, hue.neighbor(1)));
            }
            (VK_RIGHT, _, Some(more)) if is_at_end => {
                if !press.repeated {
                    self.perform(more);
                    self.choose_first_item();
                }
            }
            (VK_UP | VK_DOWN | VK_RETURN | VK_ESCAPE, ..) => self.menu_key(press.key),
            _ if has_field => self.edit_key(press),
            _ => self.menu_key(press.key),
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
        if usable.is_empty() && key != VK_ESCAPE {
            return;
        }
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
                    // The keys go on in what has taken its place.
                    let menu = self.menu.as_ref();
                    if menu.is_some_and(|menu| menu.selected.is_none()) {
                        self.menu_key(VK_DOWN);
                    }
                }
            }
            VK_ESCAPE | VK_LEFT => self.leave_menu(),
            _ => {}
        }
        if let Some(menu) = &mut self.menu {
            menu.rest(self.mouse);
            menu.reveal();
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
        let is_open = self.dialog.is_some();
        // On glass it leaves as softly as it came.
        if theme.glass && !is_open && self.leaving_dialog.is_some() {
            self.interactive = false;
            std::mem::swap(&mut self.dialog, &mut self.leaving_dialog);
        }
        let Some(dialog) = &self.dialog else { return };
        let (title, message, confirm) =
            (dialog.title.clone(), dialog.message.clone(), dialog.confirm);
        let (has_field, danger) = (dialog.field.is_some(), dialog.danger);
        let name = match dialog.kind {
            DialogKind::Backup | DialogKind::Restore => "密码",
            _ => "名称",
        };
        let needs_control = dialog.needs_control;

        let goal = f32::from(u8::from(is_open));
        let open = self.motion.approach(
            ("dialog", &title),
            0.0,
            goal,
            if is_open { FAST } else { 34.0 },
        );
        if !is_open && open < 0.02 {
            (self.dialog, self.interactive) = (None, true);
            return;
        }
        let page = self.frame.full();
        canvas.fill(page, 0.0, theme.veil.fade(open));
        self.on_click(canvas, page, Action::Nothing);

        const PADDING: f32 = 20.0;
        let rounding = if theme.glass { 30.0 } else { 12.0 };
        let width = 308.0;
        let inner = width - 2.0 * PADDING;
        let heading = canvas.layout(&title, Style::Heading, inner, 3);
        let text = canvas.layout(&message, Style::Label, inner, 8);
        let above = if message.is_empty() {
            0.0
        } else {
            text.height + 12.0
        };
        let body = if has_field { above + 38.0 } else { text.height };
        // On a part of their own, the buttons have the same space above them as below.
        let above_buttons = if theme.fluent { 2.0 * PADDING } else { 20.0 };
        let height = PADDING + heading.height + 8.0 + body + above_buttons + BUTTON + PADDING;
        let area = rect(
            (self.frame.width - width) / 2.0,
            (self.frame.height - height) / 2.0 - 14.0,
            width,
            height,
        );

        let opacity = canvas.opacity;
        canvas.opacity *= open;
        let center = (self.frame.width / 2.0, area.y + height / 2.0);
        let size = if theme.glass {
            let spring = Spring::new(16.0, 0.6);
            let start = if is_open { 0.92 } else { 0.97 };
            let goal = if is_open { 1.0 } else { 0.97 };
            self.motion
                .swing(("dialog size", &title), start, goal, spring)
        } else {
            0.96 + 0.04 * open
        };
        canvas.zoom(size, center, |canvas| {
            if theme.glass {
                theme.float_shadow(canvas, area, rounding, 1.4);
                canvas.glass(&theme.floating(area, rounding, page));
            } else if theme.fluent {
                let buttons = area.bottom() - 2.0 * PADDING - BUTTON;
                fluent::draw_dialog_surface(canvas, &theme, area, buttons);
            } else {
                canvas.shadow(area.offset(0.0, 12.0), rounding, 32.0, theme.shade * 1.5);
                canvas.fill(area, rounding, theme.surface);
                canvas.stroke(area, rounding, theme.rim, 1.0);
            }
            let x = area.x + PADDING;
            canvas.draw_layout(&heading, x, area.y + PADDING - 2.0, theme.text);
            let y = area.y + PADDING + heading.height + 8.0;
            canvas.draw_layout(&text, x, y, theme.secondary);
            if has_field {
                let field = rect(x, y + above, inner, 38.0);
                self.draw_field(canvas, Focus::Dialog, field, name, (12.0, 12.0));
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
        if !is_open {
            std::mem::swap(&mut self.dialog, &mut self.leaving_dialog);
            self.interactive = true;
        }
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
            // In Windows the mouse alone never brings the accent color.
            let lit = if theme.fluent {
                theme.outline.fade(3.0)
            } else {
                theme.primary
            };
            let line = theme.outline.fade(1.5).mix(lit, hover);
            canvas.fill(card, theme.slip, fill);
            canvas.stroke(card, theme.slip, line, 1.0);
            let inner = rect(LEFT, card.y, space, card.height);
            let middle = card.y + 34.0;
            let width = keys_width(canvas, keys, 32.0);
            self.draw_keys(canvas, keys, inner.x + width, middle, 32.0);
            let arrow = rect(card.right() - 34.0, middle - 9.0, 18.0, 18.0);
            let color = theme.icon.mix(theme.lit, hover);
            canvas.icon(Icon::Next, 18.0, arrow, color);
            if take {
                let mark = rect(inner.x + width + 10.0, middle - 10.0, 40.0, 20.0);
                let round = if theme.fluent { theme.round } else { 10.0 };
                canvas.fill(mark, round, theme.tinted);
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
