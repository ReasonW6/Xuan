//! State of the panel and what happens on input.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, SW_HIDE, ShowWindow};

use super::canvas::{Bitmap, Canvas, Rect, rect};
use super::field::{Edit, Field, Key};
use super::loader::{Done, Loaded, Loader, Request};
use super::motion::{FAST, Motion, SMOOTH};
use super::options::{Choice, Options};
use super::overlay::{Dialog, DialogKind, Menu, MenuItem};
use super::preview::Preview;
use super::theme::Theme;
use super::{Event, HEIGHT, KeyPress, WIDTH, apply_material};
use crate::arguments::Arguments;
use crate::clipboard::{self, Content};
use crate::hint::Hint;
use crate::image::Pixels;
use crate::settings::Settings;
use crate::store::{Entry, Format, Group, Kind, PREVIEW_LENGTH, Source, Store, Usage};
use crate::{image, paste, system, win};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum View {
    List,
    Preview,
    Settings,
    Welcome,
}

#[derive(Clone, Copy, Debug, PartialEq, Hash)]
pub enum Filter {
    All,
    Text,
    Links,
    Images,
    Files,
    Favorites,
    Group(i64),
}

/// Text field that receives the keyboard.
#[derive(Clone, Copy, Debug, PartialEq, Hash)]
pub enum Focus {
    Search,
    Dialog,
    MaxCount,
    MaxSpace,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    Paste(i64),
    PastePlain(i64),
    OpenPreview(i64),
    ToggleFavorite(i64),
    EntryMenu(i64),
    Delete(i64),
    Undo,
    Show(Filter),
    NewGroup(Option<i64>),
    RenameGroup(i64),
    DeleteGroup(i64),
    ToggleMember(i64, i64),
    OpenLink(i64),
    ShowInFolder(i64),
    Back,
    Close,
    OpenSettings,
    CloseMenu,
    Confirm,
    Cancel,
    Edit(Focus),
    Scrollbar,
    Option(Choice),
    /// Swallows clicks, so they do not reach what is below.
    Nothing,
}

pub enum Drag {
    Text(Focus),
    /// Mouse and scroll position when the drag began.
    Scrollbar(f32, f32),
    Tint,
}

pub struct Toast {
    pub text: String,
    pub undo: bool,
    pub until: Instant,
}

pub struct App {
    pub arguments: Arguments,
    pub window: HWND,
    pub scale: f32,
    pub store: Store,
    pub settings: Settings,
    pub theme: Theme,
    pub motion: Motion,
    pub loader: Loader,

    pub entries: Vec<Entry>,
    pub sources: HashMap<i64, Source>,
    pub groups: Vec<Group>,
    pub usage: Usage,

    pub view: View,
    /// The page drawn above the list, also while it moves out.
    pub page: View,
    pub filter: Filter,
    pub search: Field,
    /// Indices into `entries` that match filter and search.
    pub shown: Vec<usize>,
    pub selected: usize,
    pub scroll: f32,
    /// Top of each shown card, measured as far as needed, plus the end of the last one.
    pub tops: Vec<f32>,
    pub chip_scroll: f32,
    pub chips_width: f32,
    /// Counts list changes that should appear with an animation.
    pub entrance: u32,
    /// Lowercase full text of long entries, read on the first search.
    full_text: HashMap<i64, String>,

    pub preview: Option<Preview>,
    pub options: Options,
    pub menu: Option<Menu>,
    pub dialog: Option<Dialog>,
    pub toast: Option<Toast>,
    /// File icons that became a bitmap with the next frame.
    loaded_icons: Vec<(PathBuf, Option<Pixels>)>,
    /// The selection moved with the keyboard and has to be scrolled into view.
    pub reveal_selection: bool,
    /// Entries that disappear for good when the undo message does.
    deleted: Vec<i64>,

    pub source_icons: HashMap<i64, Option<Bitmap>>,
    pub file_icons: HashMap<PathBuf, Option<Bitmap>>,
    pub thumbnails: HashMap<i64, Option<Bitmap>>,
    pub missing: HashMap<i64, bool>,
    pub requested: HashSet<i64>,

    pub mouse: Option<(f32, f32)>,
    pub hits: Vec<(Rect, Action)>,
    pub pressed: Option<Action>,
    pub drag: Option<Drag>,
    pub focus: Option<Focus>,
    pub text_areas: Vec<(Focus, Rect)>,
    /// Horizontal positions of text in the fields, for clicks.
    pub text_layouts: Vec<(Focus, super::canvas::Layout, f32)>,
    pub caret: Option<Rect>,
    pub caret_visible: bool,
    /// Area that can be seen and clicked, in window coordinates.
    pub clip: Rect,
    /// Off while drawing things that are covered by others.
    pub interactive: bool,
    /// A system dialog is open or a slow operation runs, so losing the focus means nothing.
    pub busy: bool,
    dirty: bool,
    closing: bool,
    finished: bool,
}

impl App {
    pub fn new(
        arguments: Arguments,
        window: HWND,
        scale: f32,
        store: Store,
        settings: Settings,
    ) -> win::Result<Self> {
        let view = match (settings.welcomed, arguments.settings) {
            (false, _) => View::Welcome,
            (true, true) => View::Settings,
            (true, false) => View::List,
        };
        let mut app = Self {
            arguments,
            window,
            scale,
            theme: Theme::new(&settings),
            motion: Motion::new(),
            loader: Loader::start(window),
            entries: Vec::new(),
            sources: HashMap::new(),
            groups: Vec::new(),
            usage: Usage::default(),
            view,
            page: view,
            filter: Filter::All,
            search: Field::default(),
            shown: Vec::new(),
            selected: 0,
            scroll: 0.0,
            tops: Vec::new(),
            chip_scroll: 0.0,
            chips_width: 0.0,
            entrance: 0,
            full_text: HashMap::new(),
            preview: None,
            options: Options::new(&settings),
            menu: None,
            dialog: None,
            toast: None,
            loaded_icons: Vec::new(),
            reveal_selection: false,
            deleted: Vec::new(),
            source_icons: HashMap::new(),
            file_icons: HashMap::new(),
            thumbnails: HashMap::new(),
            missing: HashMap::new(),
            requested: HashSet::new(),
            mouse: None,
            hits: Vec::new(),
            pressed: None,
            drag: None,
            focus: (view == View::List).then_some(Focus::Search),
            text_areas: Vec::new(),
            text_layouts: Vec::new(),
            caret: None,
            caret_visible: true,
            clip: rect(0.0, 0.0, WIDTH, HEIGHT),
            interactive: true,
            busy: false,
            dirty: true,
            closing: false,
            finished: false,
            store,
            settings,
        };
        app.load()?;
        Ok(app)
    }

    /// Reads the history again, keeping the selection where it was.
    pub fn load(&mut self) -> win::Result<()> {
        let selected = self.selected_entry().map(|entry| entry.id);
        let was_first = self.selected == 0;
        self.entries = self.store.entries()?;
        self.sources = self.store.sources()?;
        self.groups = self.store.groups()?;
        self.usage = self.store.usage()?;
        self.thumbnails
            .retain(|id, _| self.entries.iter().any(|entry| entry.id == *id));
        self.update_shown();
        self.selected = selected
            .filter(|_| !was_first)
            .and_then(|id| {
                self.shown
                    .iter()
                    .position(|index| self.entries[*index].id == id)
            })
            .unwrap_or(0);
        Ok(())
    }

    pub fn entry(&self, id: i64) -> Option<&Entry> {
        self.entries.iter().find(|entry| entry.id == id)
    }

    pub fn selected_entry(&self) -> Option<&Entry> {
        self.shown
            .get(self.selected)
            .map(|index| &self.entries[*index])
    }

    pub fn update_shown(&mut self) {
        let terms: Vec<String> = self
            .search
            .text()
            .to_lowercase()
            .split_whitespace()
            .map(str::to_owned)
            .collect();
        if !terms.is_empty() {
            self.read_long_texts();
        }
        let matches = |entry: &Entry| {
            let filtered = match self.filter {
                Filter::All => true,
                Filter::Text => entry.kind == Kind::Text,
                Filter::Links => entry.kind == Kind::Link,
                Filter::Images => entry.kind == Kind::Image,
                Filter::Files => entry.kind == Kind::Files,
                Filter::Favorites => entry.favorite,
                Filter::Group(group) => entry.groups.contains(&group),
            };
            if !filtered || self.deleted.contains(&entry.id) {
                return false;
            }
            if terms.is_empty() {
                return true;
            }
            let source = entry.source.and_then(|id| self.sources.get(&id));
            let source = source.map_or_else(String::new, |source| source.name.to_lowercase());
            let text = match self.full_text.get(&entry.id) {
                Some(text) => text.clone(),
                None => entry.preview.to_lowercase(),
            };
            terms
                .iter()
                .all(|term| text.contains(term) || source.contains(term))
        };
        self.shown = (0..self.entries.len())
            .filter(|index| matches(&self.entries[*index]))
            .collect();
        self.selected = self.selected.min(self.shown.len().saturating_sub(1));
        self.tops.clear();
    }

    fn read_long_texts(&mut self) {
        for entry in &self.entries {
            let format = match entry.kind {
                Kind::Text | Kind::Link if entry.length > PREVIEW_LENGTH => Format::Text,
                Kind::Files if entry.length > 20 => Format::Files,
                _ => continue,
            };
            if !self.full_text.contains_key(&entry.id)
                && let Ok(Some(text)) = self.store.payload(entry.id, format)
            {
                let text = String::from_utf8_lossy(&text).to_lowercase();
                self.full_text.insert(entry.id, text);
            }
        }
    }

    pub fn show_filter(&mut self, filter: Filter) {
        self.filter = filter;
        self.selected = 0;
        self.scroll = 0.0;
        self.entrance += 1;
        self.update_shown();
    }

    pub fn filters(&self) -> Vec<Filter> {
        [
            Filter::All,
            Filter::Text,
            Filter::Links,
            Filter::Images,
            Filter::Files,
            Filter::Favorites,
        ]
        .into_iter()
        .chain(self.groups.iter().map(|group| Filter::Group(group.id)))
        .collect()
    }

    pub fn notify(&mut self, text: impl Into<String>) {
        let until = Instant::now() + Duration::from_millis(2600);
        self.toast = Some(Toast {
            text: text.into(),
            undo: false,
            until,
        });
    }

    fn report(&mut self, result: win::Result<()>) {
        if let Err(error) = result {
            self.notify(error.to_string());
        }
    }

    // ---- frame loop ----

    pub fn needs_frame(&self) -> bool {
        self.dirty || self.motion.is_moving()
    }

    pub fn is_finished(&self) -> bool {
        self.finished
    }

    pub fn is_movable(&self) -> bool {
        self.view == View::Settings && self.menu.is_none() && self.dialog.is_none()
    }

    pub fn caret_area(&self) -> Option<Rect> {
        self.caret
    }

    pub fn over_text(&self) -> bool {
        let Some(mouse) = self.mouse else {
            return false;
        };
        matches!(
            self.hits
                .iter()
                .rev()
                .find(|(area, _)| area.contains(mouse)),
            Some((_, Action::Edit(_)))
        )
    }

    pub fn draw(&mut self, canvas: &mut Canvas) -> win::Result<()> {
        self.dirty = false;
        self.motion.begin();
        self.hits.clear();
        self.text_areas.clear();
        self.text_layouts.clear();
        self.caret = None;
        self.clip = rect(0.0, 0.0, WIDTH, HEIGHT);
        let background = self.theme.background;
        canvas.frame(background, |canvas| self.draw_content(canvas))
    }

    fn draw_content(&mut self, canvas: &mut Canvas) {
        let open = self
            .motion
            .approach("open", 0.35, f32::from(u8::from(!self.closing)), 20.0);
        if self.closing && open < 0.06 {
            self.finished = true;
        }
        let rise = (1.0 - open) * if self.closing { 6.0 } else { 14.0 };
        let covered = self.menu.is_some() || self.dialog.is_some();

        // The list makes room to the left while another page comes in from the right.
        if self.view != View::List {
            self.page = self.view;
        }
        let page = self.motion.toggle("page", self.view != View::List, SMOOTH);
        if page < 0.995 {
            self.interactive = self.view == View::List && !covered;
            canvas.set_offset(-28.0 * page, rise);
            canvas.opacity = open * (1.0 - page).powi(2);
            self.draw_list(canvas);
        }
        if page > 0.005 {
            self.interactive = self.view != View::List && !covered;
            canvas.set_offset(44.0 * (1.0 - page), rise);
            canvas.opacity = open * page;
            match self.page {
                View::Preview => self.draw_preview(canvas),
                View::Settings => self.draw_options(canvas),
                View::Welcome => self.draw_welcome(canvas),
                View::List => {}
            }
        }
        canvas.set_offset(0.0, 0.0);
        canvas.opacity = open;
        self.interactive = true;
        self.draw_toast(canvas);
        self.draw_menu(canvas);
        self.draw_dialog(canvas);
    }

    /// Whether the mouse is over `area`, given in the current drawing coordinates.
    pub fn is_over(&self, canvas: &Canvas, area: Rect) -> bool {
        let (x, y) = canvas.offset();
        let visible = area.offset(x, y).intersect(&self.clip);
        self.interactive && self.mouse.is_some_and(|mouse| visible.contains(mouse))
    }

    /// Makes `area` clickable.
    pub fn on_click(&mut self, canvas: &Canvas, area: Rect, action: Action) {
        if self.interactive {
            let (x, y) = canvas.offset();
            self.hits
                .push((area.offset(x, y).intersect(&self.clip), action));
        }
    }

    // ---- input ----

    pub fn handle(&mut self, event: Event) {
        let was_dirty = std::mem::replace(&mut self.dirty, true);
        if self.closing {
            return;
        }
        match event {
            Event::MouseMove(x, y) => {
                let before = self.touched();
                self.mouse = Some((x, y));
                self.drag_to(x, y);
                // Most movements change nothing that can be seen.
                self.dirty = was_dirty || self.drag.is_some() || self.touched() != before;
            }
            Event::MouseLeave => self.mouse = None,
            Event::MouseDown(x, y) => self.mouse_down(x, y),
            Event::MouseUp(x, y) => {
                self.mouse = Some((x, y));
                if matches!(self.drag.take(), Some(Drag::Tint)) {
                    self.save_settings();
                }
                let pressed = self.pressed.take();
                if let Some(action) =
                    pressed.filter(|action| self.action_at(x, y).as_ref() == Some(action))
                {
                    self.perform(action);
                }
            }
            Event::RightClick(x, y) => self.right_click(x, y),
            Event::Wheel(notches) => self.wheel(notches),
            Event::Key(press) => self.key(press),
            Event::KeyUp => {}
            Event::Character(unit) => self.edit(|field| field.unit(unit)),
            Event::Committed(text) => self.edit(|field| {
                field.composition.clear();
                field.insert(&text)
            }),
            Event::Composition(text) => self.edit(|field| {
                field.composition = text;
                Edit::Moved
            }),
            Event::Deactivated => {
                let ours = unsafe { GetForegroundWindow() } == self.window;
                // While developing, the panel can stay open next to other windows.
                let stays = self.busy || self.arguments.trace.is_some();
                if !ours && !stays && matches!(self.view, View::List | View::Preview) {
                    self.close();
                }
            }
            Event::Refresh => {
                let result = self.load();
                self.report(result);
            }
            Event::Loaded => self.take_loaded(),
            Event::ThemeChanged => self.apply_appearance(),
            Event::CaretBlink => {
                self.caret_visible = !self.caret_visible;
                self.dirty = was_dirty || self.focus.is_some();
                if self
                    .toast
                    .as_ref()
                    .is_some_and(|toast| toast.until < Instant::now())
                {
                    self.toast = None;
                    self.dirty = true;
                    self.delete_for_good();
                }
            }
            Event::Close => self.close(),
        }
    }

    pub fn close(&mut self) {
        self.closing = true;
    }

    /// Last work before the process ends.
    pub fn finish(&mut self) {
        unsafe {
            let _ = ShowWindow(self.window, SW_HIDE);
        }
        self.delete_for_good();
        if self.options.recording.is_some() {
            system::reload_daemon();
        }
    }

    fn delete_for_good(&mut self) {
        let deleted = std::mem::take(&mut self.deleted);
        if !deleted.is_empty() {
            let _ = self.store.delete(&deleted);
            let _ = self.load();
        }
    }

    /// Which clickable areas the mouse is in.
    fn touched(&self) -> Vec<usize> {
        let Some(mouse) = self.mouse else {
            return Vec::new();
        };
        (0..self.hits.len())
            .filter(|index| self.hits[*index].0.contains(mouse))
            .collect()
    }

    fn action_at(&self, x: f32, y: f32) -> Option<Action> {
        self.hits
            .iter()
            .rev()
            .find(|(area, _)| area.contains((x, y)))
            .map(|(_, action)| action.clone())
    }

    fn mouse_down(&mut self, x: f32, y: f32) {
        self.mouse = Some((x, y));
        let action = self.action_at(x, y);
        if self.options.recording.is_some()
            && !matches!(action, Some(Action::Option(Choice::Record(_))))
        {
            self.stop_recording();
        }
        match action {
            Some(Action::Edit(focus)) => {
                self.set_focus(Some(focus));
                self.drag = Some(Drag::Text(focus));
                self.place_caret(focus, x, is_down(VK_SHIFT));
            }
            Some(Action::Scrollbar) => self.drag = Some(Drag::Scrollbar(y, self.current_scroll())),
            Some(Action::Option(Choice::Tint)) => {
                self.drag = Some(Drag::Tint);
                self.drag_to(x, y);
            }
            other => {
                if self.view == View::Settings && self.dialog.is_none() {
                    self.set_focus(None);
                }
                self.pressed = other;
            }
        }
    }

    fn drag_to(&mut self, x: f32, y: f32) {
        match self.drag {
            Some(Drag::Text(focus)) => self.place_caret(focus, x, true),
            Some(Drag::Scrollbar(from, scroll)) => {
                let ratio = self.scroll_ratio();
                self.set_scroll(scroll + (y - from) * ratio);
            }
            Some(Drag::Tint) => {
                let tint = self.options.tint_at(x);
                self.change_tint(tint);
            }
            None => {}
        }
    }

    fn place_caret(&mut self, focus: Focus, x: f32, select: bool) {
        self.caret_visible = true;
        let Some((_, layout, left)) = self.text_layouts.iter().find(|(owner, ..)| *owner == focus)
        else {
            return;
        };
        let unit = layout.unit_at(x - left, 1.0);
        if let Some(field) = self.field(focus) {
            field.click(unit, select);
        }
    }

    fn right_click(&mut self, x: f32, y: f32) {
        self.mouse = Some((x, y));
        self.menu = None;
        match self.action_at(x, y) {
            Some(Action::Paste(id) | Action::EntryMenu(id) | Action::ToggleFavorite(id)) => {
                self.open_entry_menu(id, (x, y));
            }
            Some(Action::Show(Filter::Group(group))) => {
                self.menu = Some(Menu::new((x, y), None, self.group_menu(group)));
            }
            _ => {}
        }
    }

    fn wheel(&mut self, notches: f32) {
        if let Some(menu) = &mut self.menu {
            menu.scroll -= notches * 60.0;
            return;
        }
        if self.dialog.is_some() {
            return;
        }
        let over_chips = self.mouse.is_some_and(|(_, y)| (52.0..92.0).contains(&y));
        if self.view == View::List && over_chips {
            self.chip_scroll -= notches * 80.0;
        } else {
            self.set_scroll(self.current_scroll() - notches * 96.0);
        }
    }

    fn current_scroll(&self) -> f32 {
        match (self.view, &self.preview) {
            (View::Preview, Some(preview)) => preview.scroll,
            (View::Settings, _) => self.options.scroll,
            _ => self.scroll,
        }
    }

    /// The limits are applied while drawing, where the height of the content is known.
    fn set_scroll(&mut self, scroll: f32) {
        match (self.view, &mut self.preview) {
            (View::Preview, Some(preview)) => preview.scroll = scroll,
            (View::Settings, _) => self.options.scroll = scroll,
            _ => self.scroll = scroll,
        }
    }

    /// Content pixels per pixel the scrollbar moves.
    fn scroll_ratio(&self) -> f32 {
        let (content, visible) = match (self.view, &self.preview) {
            (View::Preview, Some(preview)) => (preview.height, HEIGHT - 56.0),
            (View::Settings, _) => (self.options.height, HEIGHT - 48.0),
            _ => (self.estimated_height(), super::list::AREA.height),
        };
        (content / visible.max(1.0)).max(1.0)
    }

    pub fn field(&mut self, focus: Focus) -> Option<&mut Field> {
        match focus {
            Focus::Search => Some(&mut self.search),
            Focus::Dialog => self.dialog.as_mut()?.field.as_mut(),
            Focus::MaxCount => Some(&mut self.options.max_count),
            Focus::MaxSpace => Some(&mut self.options.max_space),
        }
    }

    pub fn set_focus(&mut self, focus: Option<Focus>) {
        if self.focus == focus {
            return;
        }
        if matches!(self.focus, Some(Focus::MaxCount | Focus::MaxSpace)) {
            self.apply_limits();
        }
        self.focus = focus;
        self.caret_visible = true;
    }

    fn edit(&mut self, change: impl FnOnce(&mut Field) -> Edit) {
        let Some(focus) = self.focus else { return };
        // Typing while a menu is open or a shortcut is recorded is not meant for the field.
        if (self.menu.is_some() && focus == Focus::Search) || self.options.recording.is_some() {
            return;
        }
        let Some(field) = self.field(focus) else {
            return;
        };
        let edit = change(field);
        self.caret_visible = true;
        if edit == Edit::Changed && focus == Focus::Search {
            self.selected = 0;
            self.scroll = 0.0;
            self.update_shown();
        }
    }

    fn key(&mut self, press: KeyPress) {
        let KeyPress { key, .. } = press;
        if press.alt && key == VK_F4 {
            return self.close();
        }
        if self.options.recording.is_some() {
            return self.record_shortcut(press);
        }
        if self.menu.is_some() {
            return self.menu_key(key);
        }
        if self.dialog.is_some() {
            match key {
                VK_ESCAPE => return self.perform(Action::Cancel),
                VK_RETURN => return self.perform(Action::Confirm),
                _ => {}
            }
        } else if self.view_key(press) {
            return;
        }
        self.edit_key(press);
    }

    /// Keys of the current page. Returns whether the key was used.
    fn view_key(&mut self, press: KeyPress) -> bool {
        let KeyPress {
            key,
            repeated,
            shift,
            ..
        } = press;
        match (self.view, key) {
            (View::List, _) => self.list_key(press),
            (_, VK_ESCAPE) => {
                let from_list = self.view == View::Preview || !self.arguments.settings;
                if self.view == View::Welcome || !from_list {
                    self.set_focus(None);
                    self.close();
                } else {
                    self.perform(Action::Back);
                }
                true
            }
            (View::Preview, VK_TAB | VK_BACK) => {
                self.perform(Action::Back);
                true
            }
            (View::Preview, VK_RETURN) if !repeated => {
                if let Some(id) = self.preview.as_ref().map(|preview| preview.entry) {
                    self.perform(if shift {
                        Action::PastePlain(id)
                    } else {
                        Action::Paste(id)
                    });
                }
                true
            }
            (View::Preview, VK_DOWN | VK_UP | VK_NEXT | VK_PRIOR | VK_HOME | VK_END) => {
                let scroll = match key {
                    VK_DOWN => self.current_scroll() + 60.0,
                    VK_UP => self.current_scroll() - 60.0,
                    VK_NEXT => self.current_scroll() + 420.0,
                    VK_PRIOR => self.current_scroll() - 420.0,
                    VK_END => f32::MAX,
                    _ => 0.0,
                };
                self.set_scroll(scroll);
                true
            }
            (View::Settings, VK_RETURN | VK_TAB) => {
                self.set_focus(None);
                true
            }
            _ => false,
        }
    }

    fn list_key(&mut self, press: KeyPress) -> bool {
        let KeyPress {
            key,
            repeated,
            shift,
            control,
            ..
        } = press;
        let selected = self.selected_entry().map(|entry| entry.id);
        let composing = !self.search.composition.is_empty();
        match key {
            VK_ESCAPE if !composing => self.close(),
            VK_UP => self.select(self.selected.saturating_sub(1)),
            VK_DOWN => self.select(self.selected + 1),
            VK_PRIOR => self.select(self.selected.saturating_sub(5)),
            VK_NEXT => self.select(self.selected + 5),
            VK_HOME if control => self.select(0),
            VK_END if control => self.select(usize::MAX),
            VK_RETURN if !repeated && !composing => {
                if let Some(id) = selected {
                    self.perform(if shift {
                        Action::PastePlain(id)
                    } else {
                        Action::Paste(id)
                    });
                }
            }
            VK_TAB => {
                if let Some(id) = selected {
                    self.perform(Action::OpenPreview(id));
                }
            }
            VK_D if control => {
                if let Some(id) = selected {
                    self.perform(Action::ToggleFavorite(id));
                }
            }
            VK_DELETE if !self.search.can_delete_forward() => {
                if let Some(id) = selected {
                    self.perform(Action::Delete(id));
                }
            }
            VK_LEFT | VK_RIGHT if self.search.is_empty() && !composing => {
                let filters = self.filters();
                let current = filters
                    .iter()
                    .position(|filter| *filter == self.filter)
                    .unwrap_or(0);
                let next = if key == VK_LEFT {
                    current.checked_sub(1)
                } else {
                    Some(current + 1)
                };
                if let Some(filter) = next.and_then(|index| filters.get(index)) {
                    self.show_filter(*filter);
                }
            }
            VIRTUAL_KEY(0x31..=0x39) if control => {
                let index = self.first_numbered() + (key.0 - 0x31) as usize;
                if let Some(index) = self.shown.get(index) {
                    self.perform(Action::Paste(self.entries[*index].id));
                }
            }
            _ => return false,
        }
        true
    }

    fn edit_key(&mut self, press: KeyPress) {
        let KeyPress {
            key,
            shift,
            control,
            ..
        } = press;
        let command = match key {
            VK_LEFT => Key::Left,
            VK_RIGHT => Key::Right,
            VK_HOME => Key::Home,
            VK_END => Key::End,
            VK_BACK => Key::Backspace,
            VK_DELETE => Key::Delete,
            VK_A if control => Key::SelectAll,
            VK_V if control => {
                if let Ok(Content {
                    text: Some(text), ..
                }) = clipboard::read()
                {
                    self.edit(|field| field.insert(&text));
                }
                return;
            }
            VK_C | VK_X if control => {
                let Some(field) = self.focus.and_then(|focus| self.field(focus)) else {
                    return;
                };
                let text = Some(field.selected_text()).filter(|text| !text.is_empty());
                if text.is_some() {
                    let content = Content {
                        text,
                        ..Default::default()
                    };
                    let _ = clipboard::write(self.window, &content);
                    if key == VK_X {
                        self.edit(|field| field.key(Key::Delete, false, false));
                    }
                }
                return;
            }
            _ => return,
        };
        self.edit(|field| field.key(command, shift, control));
    }

    fn select(&mut self, index: usize) {
        self.selected = index.min(self.shown.len().saturating_sub(1));
        self.reveal_selection = true;
    }

    // ---- actions ----

    pub fn perform(&mut self, action: Action) {
        let keep_menu = matches!(action, Action::ToggleMember(..) | Action::Nothing);
        if !keep_menu {
            self.menu = None;
        }
        match action {
            Action::Nothing | Action::CloseMenu | Action::Edit(_) | Action::Scrollbar => {}
            Action::Paste(id) => self.paste(id, false),
            Action::PastePlain(id) => self.paste(id, true),
            Action::OpenPreview(id) => {
                if let Some(entry) = self.entry(id).cloned() {
                    self.preview = Preview::load(&self.store, &entry).ok();
                    if self.preview.is_some() {
                        self.set_focus(None);
                        self.view = View::Preview;
                    }
                }
            }
            Action::ToggleFavorite(id) => {
                let favorite = self.entry(id).is_some_and(|entry| !entry.favorite);
                let result = self
                    .store
                    .set_favorite(id, favorite)
                    .and_then(|()| self.load());
                self.report(result);
            }
            Action::EntryMenu(id) => {
                let at = self.mouse.unwrap_or((WIDTH - 40.0, 120.0));
                self.open_entry_menu(id, at);
            }
            Action::Delete(id) => {
                self.delete_for_good();
                self.deleted.push(id);
                self.view = View::List;
                self.set_focus(Some(Focus::Search));
                self.update_shown();
                let until = Instant::now() + Duration::from_millis(4200);
                self.toast = Some(Toast {
                    text: "已删除".to_owned(),
                    undo: true,
                    until,
                });
            }
            Action::Undo => {
                self.deleted.clear();
                self.toast = None;
                self.update_shown();
            }
            Action::Show(filter) => self.show_filter(filter),
            Action::NewGroup(entry) => {
                self.open_dialog(Dialog::with_field(
                    DialogKind::NewGroup(entry),
                    "新建分组",
                    "",
                ));
            }
            Action::RenameGroup(group) => {
                let name = self.group_name(group);
                self.open_dialog(Dialog::with_field(
                    DialogKind::RenameGroup(group),
                    "重命名分组",
                    &name,
                ));
            }
            Action::DeleteGroup(group) => {
                let message = "里面的条目会留在历史里，之后可能被自动清理。";
                let title = format!("删除分组“{}”？", self.group_name(group));
                self.open_dialog(Dialog::confirm(
                    DialogKind::DeleteGroup(group),
                    &title,
                    message,
                    "删除",
                ));
            }
            Action::ToggleMember(group, id) => {
                let member = self
                    .entry(id)
                    .is_some_and(|entry| entry.groups.contains(&group));
                let result = self
                    .store
                    .set_member(group, id, !member)
                    .and_then(|()| self.load());
                self.report(result);
                let items = self.entry_menu(id);
                if let Some(menu) = &mut self.menu {
                    menu.items = items;
                }
            }
            Action::OpenLink(id) => {
                if let Some(entry) = self.entry(id) {
                    let link = entry.preview.trim();
                    let has_scheme = link.contains("://");
                    system::open(&if has_scheme {
                        link.to_owned()
                    } else {
                        format!("https://{link}")
                    });
                    self.close();
                }
            }
            Action::ShowInFolder(id) => {
                let file = self
                    .entry(id)
                    .and_then(|entry| entry.preview.lines().next().map(PathBuf::from));
                if let Some(file) = file {
                    system::show_in_folder(&file);
                    self.close();
                }
            }
            Action::Back => {
                self.set_focus(Some(Focus::Search));
                self.view = View::List;
                let result = self.load();
                self.report(result);
            }
            Action::OpenSettings => {
                self.options = Options::new(&self.settings);
                self.set_focus(None);
                self.view = View::Settings;
                let result = self.load();
                self.report(result);
            }
            Action::Close => {
                self.set_focus(None);
                self.close();
            }
            Action::Confirm => self.confirm_dialog(),
            Action::Cancel => self.close_dialog(),
            Action::Option(choice) => self.choose(choice),
        }
    }

    fn paste(&mut self, id: i64, plain: bool) {
        let content = match Content::load(&self.store, id, plain) {
            Ok(Some(content)) => content,
            Ok(None) => return self.notify("这个条目已经不在了"),
            Err(error) => return self.notify(error.to_string()),
        };
        if content.has_missing_files() {
            self.missing.insert(id, true);
            return self.notify("原文件已移动或删除，无法粘贴");
        }
        if let Err(error) = clipboard::write(self.window, &content) {
            return self.notify(format!("无法写入剪贴板：{error}"));
        }
        // Disappear at once: the target must have the focus before it receives the keys.
        unsafe {
            let _ = ShowWindow(self.window, SW_HIDE);
        }
        self.finished = true;
        let target = self.arguments.target();
        if !target.is_invalid() && paste::focus(target) && win::accepts_input_from_us(target) {
            paste::send_paste();
        } else {
            let (wparam, lparam) = Hint::PasteManually.encode();
            system::tell_daemon(system::HINT, wparam, lparam);
        }
    }

    pub fn group_name(&self, id: i64) -> String {
        self.groups
            .iter()
            .find(|group| group.id == id)
            .map_or_else(String::new, |group| group.name.clone())
    }

    fn open_entry_menu(&mut self, id: i64, at: (f32, f32)) {
        if let Some(index) = self
            .shown
            .iter()
            .position(|index| self.entries[*index].id == id)
        {
            self.selected = index;
        }
        self.menu = Some(Menu::new(at, Some(id), self.entry_menu(id)));
    }

    fn entry_menu(&self, id: i64) -> Vec<MenuItem> {
        let Some(entry) = self.entry(id) else {
            return Vec::new();
        };
        let mut items = vec![MenuItem::new('\u{e77f}', "粘贴", Action::Paste(id)).hint("Enter")];
        if entry.rich || entry.kind == Kind::Files {
            let label = if entry.rich {
                "粘贴为纯文本"
            } else {
                "粘贴路径"
            };
            items
                .push(MenuItem::new('\u{e8d2}', label, Action::PastePlain(id)).hint("Shift+Enter"));
        }
        if self.view == View::List {
            items.push(MenuItem::new('\u{e890}', "预览", Action::OpenPreview(id)).hint("Tab"));
        }
        match entry.kind {
            Kind::Link => items.push(MenuItem::new('\u{e8a7}', "打开链接", Action::OpenLink(id))),
            Kind::Files => {
                items.push(MenuItem::new(
                    '\u{e8b7}',
                    "打开所在位置",
                    Action::ShowInFolder(id),
                ));
            }
            _ => {}
        }
        let (icon, label) = if entry.favorite {
            ('\u{e735}', "取消收藏")
        } else {
            ('\u{e734}', "收藏")
        };
        items.push(MenuItem::new(icon, label, Action::ToggleFavorite(id)).hint("Ctrl+D"));
        items.push(MenuItem::separator());
        for group in &self.groups {
            let member = entry.groups.contains(&group.id);
            let icon = if member { '\u{e73e}' } else { ' ' };
            items.push(MenuItem::new(
                icon,
                &group.name,
                Action::ToggleMember(group.id, id),
            ));
        }
        items.push(MenuItem::new(
            '\u{e710}',
            "加入新分组…",
            Action::NewGroup(Some(id)),
        ));
        items.push(MenuItem::separator());
        items.push(
            MenuItem::new('\u{e74d}', "删除", Action::Delete(id))
                .hint("Delete")
                .danger(),
        );
        items
    }

    fn group_menu(&self, group: i64) -> Vec<MenuItem> {
        vec![
            MenuItem::new('\u{e8ac}', "重命名…", Action::RenameGroup(group)),
            MenuItem::new('\u{e74d}', "删除分组…", Action::DeleteGroup(group)).danger(),
        ]
    }

    pub fn open_dialog(&mut self, dialog: Dialog) {
        let has_field = dialog.field.is_some();
        self.dialog = Some(dialog);
        self.set_focus(has_field.then_some(Focus::Dialog));
    }

    pub fn close_dialog(&mut self) {
        self.dialog = None;
        self.set_focus((self.view == View::List).then_some(Focus::Search));
    }

    fn confirm_dialog(&mut self) {
        let Some(dialog) = &self.dialog else { return };
        let name = dialog
            .field
            .as_ref()
            .map(|field| field.text().trim().to_owned());
        if name.as_ref().is_some_and(String::is_empty) {
            return;
        }
        let (kind, name) = (dialog.kind, name.unwrap_or_default());
        self.close_dialog();
        let result = match kind {
            DialogKind::NewGroup(entry) => {
                self.store.add_group(&name).and_then(|group| match entry {
                    Some(entry) => self.store.set_member(group, entry, true),
                    None => {
                        self.filter = Filter::Group(group);
                        Ok(())
                    }
                })
            }
            DialogKind::RenameGroup(group) => self.store.rename_group(group, &name),
            DialogKind::DeleteGroup(group) => {
                if self.filter == Filter::Group(group) {
                    self.filter = Filter::All;
                }
                self.store.delete_group(group)
            }
            DialogKind::ClearHistory => self.store.clear(),
            DialogKind::RestartExplorer(take) => return self.switch_win_v(take),
        };
        let result = result.and_then(|()| self.load());
        self.report(result);
    }

    fn take_loaded(&mut self) {
        while let Some(loaded) = self.loader.next() {
            match loaded {
                Loaded::SourceIcon(id, icon) => {
                    if let Some((_, file)) = icon {
                        let _ = self.store.set_source_icon(id, &file);
                        if let Some(source) = self.sources.get_mut(&id) {
                            source.icon = Some(file);
                        }
                        // Decoded from the stored file with the next frame.
                        self.source_icons.remove(&id);
                    }
                }
                Loaded::FileIcon(path, pixels) => {
                    self.loaded_icons.push((path, pixels));
                }
                Loaded::MissingFiles(id, missing) => {
                    self.missing.insert(id, missing);
                }
                Loaded::Task(Done::ExplorerRestarted(result)) => self.explorer_restarted(result),
                Loaded::Task(Done::AdminMode(enabled, result)) => {
                    self.admin_mode_changed(enabled, result)
                }
            }
        }
    }

    pub fn source_icon(&mut self, canvas: &Canvas, id: i64) -> Option<Bitmap> {
        if let Some(icon) = self.source_icons.get(&id) {
            return icon.clone();
        }
        let source = self.sources.get(&id)?;
        let icon = match &source.icon {
            Some(file) => image::decode_premultiplied(file)
                .and_then(|pixels| canvas.create_bitmap(&pixels))
                .ok(),
            None => {
                self.loader
                    .request(Request::SourceIcon(id, source.path.clone()));
                None
            }
        };
        self.source_icons.insert(id, icon.clone());
        icon
    }

    pub fn file_icon(&mut self, canvas: &Canvas, path: &std::path::Path) -> Option<Bitmap> {
        for (path, pixels) in std::mem::take(&mut self.loaded_icons) {
            let icon = pixels.and_then(|pixels| canvas.create_bitmap(&pixels).ok());
            self.file_icons.insert(path, icon);
        }
        if let Some(icon) = self.file_icons.get(path) {
            return icon.clone();
        }
        self.loader.request(Request::FileIcon(path.to_owned()));
        self.file_icons.insert(path.to_owned(), None);
        None
    }

    pub fn thumbnail(&mut self, canvas: &Canvas, id: i64) -> Option<Bitmap> {
        if let Some(bitmap) = self.thumbnails.get(&id) {
            return bitmap.clone();
        }
        let bitmap = self
            .store
            .payload(id, Format::Thumbnail)
            .ok()
            .flatten()
            .and_then(|file| image::decode_premultiplied(&file).ok())
            .and_then(|pixels| canvas.create_bitmap(&pixels).ok());
        self.thumbnails.insert(id, bitmap.clone());
        bitmap
    }

    pub fn files_missing(&mut self, entry: &Entry) -> bool {
        if entry.kind == Kind::Files && self.requested.insert(entry.id) {
            let files = entry.preview.lines().map(PathBuf::from).collect();
            self.loader.request(Request::MissingFiles(entry.id, files));
        }
        self.missing.get(&entry.id).copied().unwrap_or(false)
    }

    pub fn apply_appearance(&mut self) {
        self.theme = Theme::new(&self.settings);
        apply_material(self.window, &self.settings, self.theme.dark);
    }

    /// 0 to 1 while the mouse moves over something.
    pub fn hover(&mut self, canvas: &Canvas, name: impl std::hash::Hash, area: Rect) -> f32 {
        let over = self.is_over(canvas, area);
        self.motion.toggle(("hover", name), over, FAST)
    }
}

pub fn is_down(key: VIRTUAL_KEY) -> bool {
    unsafe { GetKeyState(key.0 as i32) < 0 }
}
