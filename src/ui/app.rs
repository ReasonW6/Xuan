//! State of the panel and what happens on input.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetSystemMetrics, IsWindowVisible, KillTimer, SM_SWAPBUTTON, SW_HIDE,
    SW_SHOW, SetForegroundWindow, SetTimer, ShowWindow,
};

use super::canvas::{Align, Backdrop, Bitmap, Canvas, Rect, rect};
use super::desktop::{SMALLEST, Shadow};
use super::edit::{Command, Editor, Opening};
use super::field::{Edit, Field, Key};
use super::frame::{Frame, WindowDrag};
use super::glass::Lens;
use super::icons::Icon;
use super::liquid::{TabRow, Touch};
use super::list::{ListPicture, Row, Scaled};
use super::live::{Painter, Watch, Wish};
use super::loader::{Done, Loaded, Loader, PictureFile, Request};
use super::look::{Look, has_files, is_picture, lowercase};
use super::motion::{FAST, Motion, SMOOTH, Spring};
use super::options::{Choice, Options};
use super::overlay::{Contents, Dialog, DialogKind, LOST, Menu, MenuItem};
use super::pinyin::{self, is_spelled};
use super::preview::Preview;
use super::recent::Recent;
use super::sample::Samples;
use super::scene::{Begun, Place, Scene};
use super::search::{self, Hit, Searcher};
use super::several::Gathered;
use super::sites::{self, Emblem, Interest};
use super::tags::{clean_name, tag_terms};
use super::theme::Theme;
use super::widgets::{MARGIN, Tip};
use super::{CARET_BLINK, Event, KeyPress, TIMER_CARET, TIMER_TIP, apply_material};
use crate::arguments::Arguments;
use crate::clipboard::{self, Content, Dropped};
use crate::hint::Hint;
use crate::image::Pixels;
use crate::settings::Settings;
use crate::store::backup;
use crate::store::{Entry, Format, Group, Hue, Kind, Source, Store, Tag, Usage};
use crate::trail::Marks;
use crate::win::now_ms;
use crate::{image, paste, system, win};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum View {
    List,
    Preview,
    Edit,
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
    Tag(i64),
    /// What was copied from this program.
    Source(i64),
}

/// How an entry was found. The best ones are first in the list, and the others have a line above
/// them that tells why they are there.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Match {
    Written,
    /// Some of what was typed is Pinyin.
    Spelled,
    /// Only the program it comes from has such a name.
    Source,
}

/// So many decoded pictures of the list are kept while others are visible.
const MOST_PICTURES: usize = 48;
/// How long a frame waits for what is found in long texts. All of a usual history is searched
/// within that time.
const PATIENCE: Duration = Duration::from_millis(8);

/// Text field that receives the keyboard.
#[derive(Clone, Copy, Debug, PartialEq, Hash)]
pub enum Focus {
    Search,
    /// The name of a tag, in the menu of all tags.
    Tag,
    Dialog,
    /// The text of an entry that is being changed.
    Content,
    MaxCount,
    MaxSpace,
    MaxIcons,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    Paste(i64),
    PastePlain(i64),
    /// Puts a text on the clipboard without pasting it.
    Copy(String),
    OpenPreview(i64),
    /// Opens the page on which an entry can be changed.
    Change(i64),
    Editor(Command),
    ToggleFavorite(i64),
    /// Keeps an entry above all others, or not any more.
    TogglePin(i64),
    /// Keeps the panel open next to other windows, or not any more.
    PinPanel,
    EntryMenu(i64),
    Delete(i64),
    Undo,
    Show(Filter),
    GroupsMenu,
    ClearSearch,
    NewGroup(Option<i64>),
    RenameGroup(i64),
    DeleteGroup(i64),
    ToggleMember(i64, i64),
    /// The tags that an entry can have.
    TagsMenu(i64),
    /// What can be done with a tag, and with the entry on which it was chosen.
    TagMenu(i64, Option<i64>),
    /// Shows only what has this tag, or everything again.
    OnlyTag(i64),
    /// Shows only what comes from this program, or everything again.
    OnlySource(i64),
    /// Shows an entry among all others, with what was copied before and after it.
    Locate(i64),
    /// Chooses an entry together with others, or not any more.
    Mark(i64),
    /// The same for everything from the selected entry up to this one.
    MarkTo(i64),
    UnmarkAll,
    /// Pastes all that are chosen at once, as plain text or not.
    PasteMarked(bool),
    DeleteMarked,
    FavoriteMarked,
    /// What else can be done with them.
    MarkedMenu,
    GroupMarked(i64),
    NewGroupOfMarked,
    TagMarked(i64),
    /// Makes the tag whose name was typed, for an entry.
    NewTag(i64),
    PaintTag(i64, Hue),
    RenameTag(i64),
    DeleteTag(i64),
    /// Gives a tag to an entry, or takes it away.
    ToggleTag(i64, i64),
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
    /// The same for what is wider than the page.
    Across,
    Option(Choice),
    /// Moves the panel.
    Move,
    /// Swallows clicks, so they do not reach what is below.
    Nothing,
}

pub enum Drag {
    Text(Focus),
    /// Mouse and scroll position when the drag began.
    Scrollbar(f32, f32),
    Across(f32, f32),
    Tint,
    /// Draws on a picture or crops it.
    Sketch,
    Window(WindowDrag),
}

/// What the rim of a panel of glass was asked for.
type Watched = (RECT, f32, Theme, f32, Option<HWND>);

pub struct Toast {
    pub text: String,
    pub undo: bool,
    pub until: Instant,
}

pub struct App {
    pub arguments: Arguments,
    pub window: HWND,
    pub scale: f32,
    /// Of the window, in device pixels.
    pub size: (u32, u32),
    pub frame: Frame,
    /// The size changed since the last frame.
    pub resized: bool,
    pub store: Store,
    pub settings: Settings,
    /// The settings as this process last read or wrote them.
    pub stored: Settings,
    pub theme: Theme,
    /// Paints the rim of a panel of glass as what is below it changes, and what it was asked for.
    watch: Option<Watch>,
    watched: Option<Watched>,
    /// What has painted the first rim, and where that was.
    painter: Option<(Painter, RECT)>,
    /// Paints all of the glass instead of that, if this is possible.
    scene: Option<Scene>,
    pub paints_glass: bool,
    cannot_paint: bool,
    pub shadow: Option<Shadow>,
    pub motion: Motion,
    pub loader: Loader,

    pub entries: Vec<Entry>,
    pub sources: HashMap<i64, Source>,
    pub groups: Vec<Group>,
    pub tags: Vec<Tag>,
    pub usage: Usage,

    pub view: View,
    /// The page drawn above the list, also while it moves out.
    pub page: View,
    pub filter: Filter,
    pub search: Field,
    /// What was typed in the menu of tags.
    pub tag_search: Field,
    /// Whether the input method is working on something.
    composes: bool,
    /// A menu has used the space key, whose characters still follow.
    drops_space: bool,
    /// The words in it, in lower case.
    pub terms: Vec<String>,
    /// The first of `shown` for each way in which entries were found but for the best one.
    pub sections: Vec<(usize, Match)>,
    /// The previews of `entries` in lower case, from the first search on.
    lowered: Vec<String>,
    /// What stands in an entry instead of the terms, if some of them were found as Pinyin.
    spelled: HashMap<i64, Vec<String>>,
    /// Indices into `entries` that match filter and search.
    pub shown: Vec<usize>,
    pub selected: usize,
    /// Several entries that the user has chosen, in this order. They stay while others are shown.
    pub marked: Vec<i64>,
    pub scroll: f32,
    /// Places of the shown entries, measured as far as needed.
    pub rows: Vec<Row>,
    /// The entries that had a number when they were drawn. Empty after the user has changed the list.
    pub numbered: Vec<i64>,
    /// Entry that keeps its distance to the top once the rows are measured again.
    pub anchor: Option<(usize, f32)>,
    /// Counts list changes that should appear with an animation.
    pub entrance: u32,
    /// Counts lists that have nothing to do with the one before. Within one, entries glide to
    /// their new places.
    pub arrangement: u32,
    /// Searches long texts. Started with the first search.
    searcher: Option<Searcher>,
    /// The ticket of the search that is not finished, and since when it runs.
    awaited: Option<(u64, Instant)>,
    /// What was found in long texts.
    pub found: HashMap<i64, Hit>,
    /// The file that is searched for, of entries with several ones.
    pub found_files: HashMap<i64, PathBuf>,

    pub preview: Option<Preview>,
    /// Also while its page moves out.
    pub editor: Option<Editor>,
    pub options: Options,
    /// Pictures of the materials, made when the settings are opened.
    pub samples: Option<Samples>,
    pub menu: Option<Menu>,
    /// The last menu while it fades out.
    pub leaving_menu: Option<Menu>,
    /// Counts all menus.
    pub menus: u32,
    pub dialog: Option<Dialog>,
    /// The last one while it fades out, which it only does on glass.
    pub leaving_dialog: Option<Dialog>,
    pub toast: Option<Toast>,
    /// Seconds since the panel began to lean in to a message.
    pub toast_time: Option<f32>,
    /// Text of the last message and whether it could be undone, while it moves out.
    pub last_toast: Option<(String, bool)>,
    /// The button below the mouse that has an explanation.
    pub tip: Option<Tip>,
    pub tip_visible: bool,
    /// File icons that became a bitmap with the next frame.
    loaded_icons: Vec<(u64, PathBuf, Option<Pixels>)>,
    /// The same for pictures in the list.
    pub loaded_pictures: Vec<(u64, Pixels)>,
    /// Picture files that have been read, for their entries.
    read_pictures: Vec<(u64, i64, PictureFile)>,
    pub opening: Option<Opening>,
    /// Number of the last request about a picture.
    last_ticket: u64,
    /// The selection moved with the keyboard and has to be scrolled into view.
    pub reveal_selection: bool,
    /// Entries that disappear for good when the undo message does, and when they were copied.
    deleted: Vec<(i64, i64)>,

    pub source_icons: HashMap<i64, Option<Bitmap>>,
    /// Icons of sites, `None` for those without one that is known.
    site_icons: HashMap<String, Option<Emblem>>,
    loaded_site_icons: Vec<(String, Vec<u8>)>,
    site_interest: Interest,
    /// With the ticket of the request for each.
    file_icons: HashMap<PathBuf, (u64, Option<Bitmap>)>,
    pub pictures: Recent<i64, ListPicture>,
    /// Those that were made before the first frame, until that is drawn.
    pub prepared: HashMap<i64, Scaled>,
    pub missing: HashMap<i64, bool>,
    /// Entries whose files are looked for or were, and the ticket of that request.
    requested: HashMap<i64, u64>,
    /// Entries whose picture file is being read, with the ticket of that request, and those where
    /// that failed.
    examined: HashMap<i64, u64>,
    pub unreadable: HashSet<i64>,

    pub mouse: Option<(f32, f32)>,
    /// Where it was before it left the panel, and where a button was pressed last.
    pub last_mouse: Option<(f32, f32)>,
    pub pressed_at: (f32, f32),
    /// The entry that is dragged out as soon as it is loaded, if the button is still held then, with
    /// the number of that request.
    pulled: Option<(u64, i64)>,
    /// A key that was for all that were chosen. While it is held, it is not for a single entry.
    spent_key: Option<VIRTUAL_KEY>,
    /// What the pieces of glass are doing, by their names.
    pub touches: HashMap<u64, Touch>,
    /// How far the page scrolls when its scrollbar moves by one pixel, as it was drawn last.
    pub scroll_ratio: f32,
    pub scroll_ratio_across: f32,
    pub tab_row: TabRow,
    pub tab_drag: bool,
    /// Whether the mouse was used more recently than the keys that select entries.
    pub by_mouse: bool,
    pub hits: Vec<(Rect, Action)>,
    /// Where a tip explains something. Not all of it can be clicked.
    pub explained: Vec<Rect>,
    pub pressed: Option<Action>,
    pub drag: Option<Drag>,
    pub focus: Option<Focus>,
    pub text_areas: Vec<(Focus, Rect)>,
    /// Text in the fields and where it begins, for clicks.
    pub text_layouts: Vec<(Focus, super::canvas::Layout, (f32, f32))>,
    pub caret: Option<Rect>,
    pub caret_visible: bool,
    /// Whether the caret does so, and whether the timer for that runs.
    pub blinks: bool,
    timer_runs: bool,
    /// Area that can be seen and clicked, in window coordinates.
    pub clip: Rect,
    /// Off while drawing things that are covered by others.
    pub interactive: bool,
    /// A system dialog is open or a slow operation runs, so losing the focus means nothing.
    pub busy: bool,
    /// The panel stays open when the user goes on to another window or pastes something.
    pub is_pinned: bool,
    /// Windows that the user went on to while the panel was open, the last one at the end. An
    /// earlier one takes its place when it is closed.
    went_to: Vec<HWND>,
    dirty: bool,
    closing: bool,
    finished: bool,
}

impl App {
    pub fn new(
        arguments: Arguments,
        window: HWND,
        size: (u32, u32),
        scale: f32,
        store: Store,
        settings: Settings,
    ) -> win::Result<Self> {
        let view = match (settings.welcomed, arguments.settings) {
            (false, _) => View::Welcome,
            (true, true) => View::Settings,
            (true, false) => View::List,
        };
        let frame = Frame::new(size, scale);
        let mut app = Self {
            arguments,
            window,
            scale,
            size,
            frame,
            resized: false,
            theme: Theme::new(&settings),
            watch: None,
            watched: None,
            painter: None,
            scene: None,
            paints_glass: Scene::is_possible(),
            cannot_paint: false,
            shadow: None,
            motion: Motion::new(),
            loader: Loader::start(window, &store),
            entries: Vec::new(),
            sources: HashMap::new(),
            groups: Vec::new(),
            tags: Vec::new(),
            usage: Usage::default(),
            view,
            page: view,
            filter: Filter::All,
            search: Field::default(),
            tag_search: Field::default(),
            composes: false,
            drops_space: false,
            terms: Vec::new(),
            sections: Vec::new(),
            lowered: Vec::new(),
            spelled: HashMap::new(),
            shown: Vec::new(),
            selected: 0,
            marked: Vec::new(),
            scroll: 0.0,
            rows: Vec::new(),
            numbered: Vec::new(),
            anchor: None,
            entrance: 0,
            arrangement: 0,
            searcher: None,
            awaited: None,
            found: HashMap::new(),
            found_files: HashMap::new(),
            preview: None,
            editor: None,
            options: Options::new(&settings),
            samples: None,
            menu: None,
            leaving_menu: None,
            menus: 0,
            dialog: None,
            leaving_dialog: None,
            toast: None,
            toast_time: None,
            last_toast: None,
            tip: None,
            tip_visible: false,
            loaded_icons: Vec::new(),
            loaded_pictures: Vec::new(),
            read_pictures: Vec::new(),
            opening: None,
            last_ticket: 0,
            reveal_selection: false,
            deleted: Vec::new(),
            source_icons: HashMap::new(),
            site_icons: HashMap::new(),
            loaded_site_icons: Vec::new(),
            site_interest: Interest::default(),
            file_icons: HashMap::new(),
            pictures: Recent::new(MOST_PICTURES),
            prepared: HashMap::new(),
            missing: HashMap::new(),
            requested: HashMap::new(),
            examined: HashMap::new(),
            unreadable: HashSet::new(),
            mouse: None,
            last_mouse: None,
            pressed_at: (0.0, 0.0),
            pulled: None,
            spent_key: None,
            touches: HashMap::new(),
            scroll_ratio: 1.0,
            scroll_ratio_across: 1.0,
            tab_row: TabRow::default(),
            tab_drag: false,
            by_mouse: false,
            hits: Vec::new(),
            explained: Vec::new(),
            pressed: None,
            drag: None,
            focus: (view == View::List).then_some(Focus::Search),
            text_areas: Vec::new(),
            text_layouts: Vec::new(),
            caret: None,
            caret_visible: true,
            blinks: true,
            timer_runs: false,
            clip: frame.full(),
            interactive: true,
            busy: false,
            is_pinned: false,
            went_to: Vec::new(),
            dirty: true,
            closing: false,
            finished: false,
            store,
            stored: settings.clone(),
            settings,
        };
        app.settle_interrupted_restore()?;
        app.load()?;
        Ok(app)
    }

    /// Reads the history again, keeping the selection where it was.
    pub fn load(&mut self) -> win::Result<()> {
        let selected = self.chosen_entry();
        let entries = self.store.entries()?;
        let before = std::mem::replace(&mut self.entries, entries);
        self.lowered.clear();
        self.forget_copied_again(&before);
        self.keep_copied_again();
        if self.is_marking() {
            let there: HashSet<i64> = self.entries.iter().map(|entry| entry.id).collect();
            self.marked.retain(|id| there.contains(id));
        }
        self.sources = self.store.sources()?;
        self.groups = self.store.groups()?;
        self.tags = self.store.tags()?;
        self.usage = self.store.usage()?;
        if self.view == View::Settings {
            self.count_site_icons();
        }
        self.pictures
            .retain(|id| self.entries.iter().any(|entry| entry.id == *id));
        self.update_shown();
        self.select_again(selected);
        self.tell_lost_entry();
        Ok(())
    }

    /// The entry that is selected, unless that is only because it is the first one.
    fn chosen_entry(&self) -> Option<i64> {
        let selected = self.selected_entry().filter(|_| self.selected > 0);
        selected.map(|entry| entry.id)
    }

    fn select_again(&mut self, chosen: Option<i64>) {
        let place = chosen.and_then(|id| {
            let mut shown = self.shown.iter();
            shown.position(|index| self.entries[*index].id == id)
        });
        self.selected = place.unwrap_or(0);
    }

    /// A file may be back or have changed since the last copy.
    fn forget_copied_again(&mut self, before: &[Entry]) {
        // Its formatting can follow later, one format after the other.
        let state = |entry: &Entry| (entry.time, entry.rich, entry.size);
        let before: HashMap<_, _> = before
            .iter()
            .map(|entry| (entry.id, state(entry)))
            .collect();
        let is_new = |entry: &&Entry| {
            let before = before.get(&entry.id);
            before.is_some_and(|before| *before != state(entry))
        };
        let copied: Vec<i64> = self
            .entries
            .iter()
            .filter(is_new)
            .map(|entry| entry.id)
            .collect();
        for id in copied {
            // Not only files: a text can have come with another format this time.
            self.look_again(id);
        }
    }

    /// Finds out everything about an entry once more.
    fn look_again(&mut self, id: i64) {
        self.forget(id);
        let file_entry = self.entry(id).filter(|entry| entry.kind == Kind::Files);
        if let Some(entry) = file_entry.cloned() {
            for path in self.files(&entry) {
                self.file_icons.remove(&path);
            }
        }
        self.refresh_preview(id);
    }

    /// Loads the preview again if it shows this entry, of which something else is known now.
    fn refresh_preview(&mut self, id: i64) {
        let Some(entry) = self.entry(id).filter(|_| self.is_previewed(id)).cloned() else {
            return;
        };
        let preview = self.preview.as_ref();
        let is_missing = self.missing.get(&id) == Some(&true);
        let shows_picture = preview.is_some_and(Preview::shows_picture) && !is_missing;
        if self.is_unread(&entry) && shows_picture {
            // Until the file has been read, nothing better can be shown than what is there.
            self.examine(&entry);
        } else {
            self.load_preview(&entry);
        }
    }

    fn is_previewed(&self, id: i64) -> bool {
        let preview = self.preview.as_ref();
        self.view == View::Preview && preview.is_some_and(|preview| preview.entry == id)
    }

    /// Whether the list or the preview tells that files of an entry are missing. The preview looks
    /// for several files itself, and later than the list.
    fn seems_missing(&self, id: i64) -> bool {
        let preview = self.preview.as_ref().filter(|_| self.is_previewed(id));
        self.missing.get(&id) == Some(&true) || preview.is_some_and(Preview::shows_missing_files)
    }

    /// All files of an entry. It keeps only some of them with it for the list.
    fn files(&self, entry: &Entry) -> Vec<PathBuf> {
        let paths = |list: &str| list.lines().map(PathBuf::from).collect::<Vec<_>>();
        let listed = paths(&entry.preview);
        if listed.len() >= entry.length {
            return listed;
        }
        let all = self.store.payload(entry.id, Format::Files).ok().flatten();
        all.map_or(listed, |all| paths(&String::from_utf8_lossy(&all)))
    }

    /// Whether an entry is a picture file of which nothing is known yet.
    fn is_unread(&self, entry: &Entry) -> bool {
        let is_file = entry.kind == Kind::Files && entry.width == 0;
        is_file && Look::of(entry) == Look::Image && !self.unreadable.contains(&entry.id)
    }

    /// Has the picture file read that an entry consists of.
    pub fn examine(&mut self, entry: &Entry) {
        if !self.examined.contains_key(&entry.id) {
            let ticket = self.ticket();
            self.examined.insert(entry.id, ticket);
            let (file, limit) = (PathBuf::from(&entry.preview), self.settings.limit());
            let request = Request::PictureFile(ticket, entry.id, file, limit);
            self.loader.request(request);
        }
    }

    /// Shows an entry in the preview, at the same place if it was there already. What is found out
    /// about its file later loads it again.
    pub fn load_preview(&mut self, entry: &Entry) -> bool {
        if self.is_unread(entry) {
            self.examine(entry);
        }
        let missing = self.files_missing(entry);
        let Ok(mut preview) = Preview::load(&self.store, entry, missing) else {
            return false;
        };
        if let Some(before) = self.preview.take_if(|open| open.entry == entry.id) {
            preview.go_on_from(before);
        }
        if let Some(request) = preview.request(entry, self.ticket()) {
            self.loader.request(request);
        }
        self.preview = Some(preview);
        true
    }

    /// What was copied again after it had been deleted is there again.
    fn keep_copied_again(&mut self) {
        let entries = &self.entries;
        self.deleted.retain(|deleted| {
            let mut entries = entries.iter().map(|entry| (entry.id, entry.time));
            entries.any(|entry| entry == *deleted)
        });
        if self.deleted.is_empty() {
            self.toast.take_if(|toast| toast.undo);
        }
    }

    /// Drops what is known about an entry whose content has changed.
    pub fn forget(&mut self, id: i64) {
        self.forget_look(id);
        self.missing.remove(&id);
        self.requested.remove(&id);
    }

    /// The same if its files are as they were.
    fn forget_look(&mut self, id: i64) {
        self.pictures.remove(&id);
        self.found.remove(&id);
        if let Some(searcher) = &self.searcher {
            searcher.forget(id);
        }
        self.found_files.remove(&id);
        self.examined.remove(&id);
        self.unreadable.remove(&id);
    }

    /// Identifies a request to the loader, whose answer may come when it is not wanted any more.
    pub fn ticket(&mut self) -> u64 {
        self.last_ticket += 1;
        self.last_ticket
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
        if terms != self.terms {
            for hit in self.found.values_mut() {
                hit.carry_over(&self.terms, &terms);
            }
            self.terms = terms;
        }
        self.search_long_texts();
        self.choose_shown();
    }

    /// Has the texts searched of which nothing is known yet. That usually takes less than a moment,
    /// and then the list changes only once.
    fn search_long_texts(&mut self) {
        self.awaited = None;
        if self.terms.is_empty() {
            if !self.found.is_empty() {
                self.found.clear();
                self.searcher.iter().for_each(Searcher::rest);
            }
            return;
        }
        let unknown = self.entries.iter().filter(|entry| self.is_unknown(entry));
        let unknown = unknown.filter_map(|entry| Some((entry.id, search::long_format(entry)?)));
        let unknown: Vec<_> = unknown.collect();
        if unknown.is_empty() {
            return;
        }
        let number = self.ticket();
        let (window, archive) = (self.window, &self.loader.archive);
        self.searcher
            .get_or_insert_with(|| Searcher::start(window, archive.clone()))
            .search(number, self.terms.clone(), unknown);
        self.awaited = Some((number, Instant::now()));
        self.await_found(PATIENCE, |app| app.awaited.is_some());
    }

    /// Whether the text of an entry still has to be searched.
    fn is_unknown(&self, entry: &Entry) -> bool {
        let hit = self.found.get(&entry.id);
        search::long_format(entry).is_some() && hit.is_none_or(|hit| hit.is_guess)
    }

    /// Takes over what is found within this time, as long as it is needed. Returns whether there was
    /// something.
    fn await_found(&mut self, time: Duration, is_needed: impl Fn(&Self) -> bool) -> bool {
        let until = Instant::now() + time;
        let mut has_changed = false;
        while is_needed(self) {
            let searcher = self.searcher.as_ref();
            let Some(found) = searcher.and_then(|searcher| searcher.next(until)) else {
                break;
            };
            if self
                .awaited
                .is_some_and(|(number, _)| number == found.number)
            {
                self.awaited.take_if(|_| found.is_complete);
                self.found.extend(found.hits);
                has_changed = true;
            }
        }
        has_changed
    }

    /// Shows what was found in long texts meanwhile.
    fn take_found(&mut self) {
        if self.await_found(Duration::ZERO, |app| app.awaited.is_some()) {
            self.anchor_scroll();
            let selected = self.chosen_entry();
            self.choose_shown();
            self.select_again(selected);
        }
    }

    /// Lets a key act on the first entry only when it is known which one that is.
    fn find_first(&mut self) {
        let is_open = |app: &Self| {
            let is_written = !app.sections.iter().any(|(first, _)| *first == 0);
            let first = app.shown.first().filter(|_| is_written);
            let before = first.map_or(app.entries.len(), |first| first + 1);
            let mut before = app.entries[..before].iter();
            app.awaited.is_some() && before.any(|entry| app.is_unknown(entry))
        };
        while self.selected == 0 && is_open(self) {
            let number = self.awaited;
            let is_same = |app: &Self| app.awaited == number;
            if !self.await_found(Duration::from_secs(10), |app| is_same(app) && is_open(app)) {
                return;
            }
            self.choose_shown();
        }
    }

    /// How long the search runs that is not finished.
    pub fn searching_time(&self) -> Option<Duration> {
        self.awaited.map(|(_, since)| since.elapsed())
    }

    fn choose_shown(&mut self) {
        let deleted: HashSet<(i64, i64)> = self.deleted.iter().copied().collect();
        let is_visible = |entry: &Entry| {
            let filtered = match self.filter {
                Filter::All => true,
                Filter::Text => entry.kind == Kind::Text,
                Filter::Links => entry.kind == Kind::Link,
                Filter::Images => is_picture(entry),
                Filter::Files => entry.kind == Kind::Files && !is_picture(entry),
                Filter::Favorites => entry.favorite,
                Filter::Group(group) => entry.groups.contains(&group),
                Filter::Tag(tag) => entry.tags.contains(&tag),
                Filter::Source(source) => entry.source == Some(source),
            };
            filtered && !deleted.contains(&(entry.id, entry.time))
        };
        // With the sign before them, so that it finds only tags.
        let tags = self.tags.iter();
        let tags: HashMap<i64, String> = tags
            .map(|tag| (tag.id, format!("#{}", tag.name.to_lowercase())))
            .collect();
        let tag_terms = tag_terms(&self.terms);
        let can_be_spelled: Vec<bool> = tag_terms.iter().map(|term| is_spelled(term)).collect();
        let names = self.sources.iter();
        let has_term = |name: &str, place: usize| {
            let term = &self.terms[place];
            name.contains(term) || can_be_spelled[place] && pinyin::find(name, term).is_some()
        };
        // Which of the terms are in the names of the programs.
        let sources: HashMap<i64, Vec<bool>> = names
            .map(|(id, source)| {
                let name = source.name.to_lowercase();
                let places = 0..self.terms.len();
                (*id, places.map(|place| has_term(&name, place)).collect())
            })
            .collect();
        // Most panels are closed without a search.
        if self.lowered.is_empty() && !self.terms.is_empty() {
            let previews = self.entries.iter();
            self.lowered = previews.map(|entry| lowercase(&entry.preview)).collect();
        }
        let mut found: Vec<(Match, usize)> = Vec::new();
        let mut spelled = HashMap::new();
        for (index, entry) in self.entries.iter().enumerate() {
            if !is_visible(entry) {
                continue;
            }
            if self.terms.is_empty() {
                found.push((Match::Written, index));
                continue;
            }
            let preview = &self.lowered[index];
            let hit = self.found.get(&entry.id);
            let names = || entry.tags.iter().filter_map(|tag| tags.get(tag));
            let source = entry.source.and_then(|source| sources.get(&source));
            let mut kind = Match::Written;
            // What stands in the entry for each term, as long as all of them are found.
            let mut words = Vec::new();
            for (place, term) in self.terms.iter().enumerate() {
                if preview.contains(term)
                    || hit.is_some_and(|hit| hit.words[place])
                    || names().any(|name| name.contains(&tag_terms[place]))
                {
                    words.push(term.clone());
                    continue;
                }
                let word = Some(&tag_terms[place]).filter(|_| can_be_spelled[place]);
                let word = word.and_then(|term| {
                    // The list shows the name of a file, so it should be found there before the
                    // folders.
                    let files = preview.lines().filter(|_| has_files(entry));
                    let mut files = files.map(|file| super::list::file_name(Path::new(file)));
                    let found = files.find_map(|name| pinyin::find(&name, term).map(str::to_owned));
                    let found = found.or_else(|| pinyin::find(preview, term).map(str::to_owned));
                    found.or_else(|| {
                        names().find_map(|name| pinyin::find(name, term).map(str::to_owned))
                    })
                });
                if let Some(word) = word {
                    kind = kind.max(Match::Spelled);
                    words.push(word);
                } else if source.is_some_and(|has| has[place]) {
                    kind = Match::Source;
                    words.push(term.clone());
                } else {
                    break;
                }
            }
            if words.len() < self.terms.len() {
                continue;
            }
            if words != self.terms {
                spelled.insert(entry.id, words);
            }
            found.push((kind, index));
        }
        found.sort_by_key(|(kind, _)| *kind);
        self.sections = [Match::Spelled, Match::Source]
            .into_iter()
            .filter_map(|kind| {
                let first = found.iter().position(|(other, _)| *other == kind)?;
                Some((first, kind))
            })
            .collect();
        self.shown = found.into_iter().map(|(_, index)| index).collect();
        self.spelled = spelled;
        self.locate_found();
        self.selected = self.selected.min(self.shown.len().saturating_sub(1));
        self.rows.clear();
        self.numbered.clear();
    }

    /// What is searched for as it stands in this entry, where that can be read like Pinyin.
    pub fn terms_in(&self, entry: i64) -> &[String] {
        self.spelled.get(&entry).unwrap_or(&self.terms)
    }

    /// Changes the list without the user, for whom the numbers stay those on the screen.
    fn change_unasked(&mut self, change: impl FnOnce(&mut Self)) {
        let numbered = std::mem::take(&mut self.numbered);
        change(self);
        self.numbered = numbered;
    }

    /// Notes which of several files was found, so that the list can show it.
    fn locate_found(&mut self) {
        self.found_files.clear();
        if self.terms.is_empty() {
            return;
        }
        for index in &self.shown {
            let entry = &self.entries[*index];
            if entry.kind != Kind::Files || entry.length < 2 {
                continue;
            }
            let file = self.found.get(&entry.id).and_then(|hit| hit.file.clone());
            let terms = self.spelled.get(&entry.id).unwrap_or(&self.terms);
            let file = file.or_else(|| search::find_file(&entry.preview, terms));
            self.found_files.extend(file.map(|file| (entry.id, file)));
        }
    }

    pub fn show_filter(&mut self, filter: Filter) {
        self.filter = filter;
        self.selected = 0;
        self.scroll = 0.0;
        self.entrance += 1;
        self.arrangement += 1;
        self.update_shown();
    }

    /// Shows only this part of the history, or all of it again.
    pub fn show_only(&mut self, filter: Filter) {
        let is_shown = self.filter == filter;
        self.perform(Action::Show(if is_shown { Filter::All } else { filter }));
    }

    /// Ends the search and shows where an entry is among all others.
    fn locate(&mut self, id: i64) {
        self.search = Field::default();
        self.perform(Action::Show(Filter::All));
        self.select_entry(id);
        // In the middle, because what is around it is what the user looks for.
        let above = 0.35 * self.frame.list().height;
        self.anchor = Some((self.selected, -above));
        self.by_mouse = false;
    }

    /// Whether the list does not show everything around an entry.
    fn is_narrowed(&self) -> bool {
        self.filter != Filter::All || !self.search.is_empty()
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
        .chain(self.tags.iter().map(|tag| Filter::Tag(tag.id)))
        // The way back is the same as from a tag.
        .chain(Some(self.filter).filter(|filter| matches!(filter, Filter::Source(_))))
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

    pub fn report(&mut self, result: win::Result<()>) {
        if let Err(error) = result {
            self.notify(error.to_string());
        }
    }

    // ---- frame loop ----

    /// The window is visible from now on, so its shadow can be as well.
    pub fn appear(&mut self) {
        self.dirty |= self.theme.glass;
    }

    /// Asks for another frame.
    pub fn redraw(&mut self) {
        self.dirty = true;
    }

    pub fn needs_frame(&self) -> bool {
        self.dirty || self.motion.is_moving()
    }

    pub fn is_finished(&self) -> bool {
        self.finished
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
        if self.view != View::Preview {
            // What it was waiting for is not loaded any more.
            self.preview = None;
        }
        self.keep_time(self.has_focus());
        self.dirty = false;
        canvas.resize(self.size, self.scale)?;
        self.motion.begin();
        self.motion.rigid = std::mem::take(&mut self.resized);
        self.hits.clear();
        self.explained.clear();
        self.text_areas.clear();
        self.text_layouts.clear();
        self.tab_row = TabRow::default();
        self.caret = None;
        self.clip = self.frame.full();
        let tip = self.tip.take();
        canvas.set_inks(&self.theme);
        canvas.set_fluent(self.theme.fluent)?;
        self.make_glass(canvas)?;
        let backdrop = if self.theme.glass {
            Backdrop::Glass(self.theme.corner)
        } else {
            Backdrop::Color(self.theme.backdrop)
        };
        let watch = self.watch.take();
        let forget = || watch.iter().for_each(Watch::forget_page);
        let result = canvas.frame_after(backdrop, |canvas| self.draw_content(canvas), forget);
        self.watch = watch;
        result?;
        self.set_stance(canvas)?;
        self.retain_touches();
        self.schedule_tip(tip);
        Ok(())
    }

    /// Takes over what has painted the first rim of the panel, so that it is not done again.
    pub fn begin_on(&mut self, painter: Painter) {
        self.painter = Some((painter, self.window_area()));
    }

    /// Makes the panel a piece of glass where it is now, if it should be one.
    fn make_glass(&mut self, canvas: &mut Canvas) -> win::Result<()> {
        if !self.theme.glass {
            if let Some(watch) = self.watch.take() {
                // Its end waits for what Windows is doing for it.
                std::thread::spawn(move || drop(watch));
            }
            let scene = self.scene.take();
            if self.shadow.take().is_some() || self.watched.take().is_some() || scene.is_some() {
                canvas.set_panel(None, false)?;
            }
            if let Some(scene) = scene {
                std::thread::spawn(move || drop(scene));
            }
            return Ok(());
        }
        let tint = self.settings.glass_tint;
        let lens = self.theme.panel(self.frame.full(), tint);
        canvas.set_panel(Some(&lens), self.paints_glass)?;
        if self.paints_glass {
            return self.paint_glass(canvas, lens);
        }
        if let Some(scene) = self.scene.take() {
            std::thread::spawn(move || drop(scene));
        }
        // Coming up is enough work, unless it is moved at once. A panel that goes away keeps its rim.
        let is_there = self.openness() == 1.0 || matches!(self.drag, Some(Drag::Window(_)));
        let is_shown = is_there && unsafe { IsWindowVisible(self.window) }.as_bool();
        if self.closing || !is_shown || !canvas.is_see_through() {
            self.stop_watching();
            return Ok(());
        }
        let area = self.window_area();
        let shadow = self.shadow.as_ref().map(|shadow| shadow.window);
        let wanted = (area, self.scale, self.theme, tint, shadow);
        if self.watched != Some(wanted) {
            let painter = &mut self.painter;
            let watch = self
                .watch
                .get_or_insert_with(|| Watch::start(painter.take()));
            watch.follow(Wish {
                panel: self.window,
                shadow,
                area,
                lens,
                scale: self.scale,
            });
            self.watched = Some(wanted);
        }
        Ok(())
    }

    /// The same without the compositor: all of the glass is painted.
    fn paint_glass(&mut self, canvas: &mut Canvas, lens: Lens) -> win::Result<()> {
        if let Some(watch) = self.watch.take() {
            self.watched = None;
            std::thread::spawn(move || drop(watch));
        }
        let place = self.glass_place(lens);
        let is_there = !self.closing && unsafe { IsWindowVisible(self.window) }.as_bool();
        let scene = self.scene.get_or_insert_with(Scene::new);
        if let Some(glass) = scene.follow(place, is_there) {
            scene.reuse(canvas.show_rim(glass)?);
        }
        Ok(())
    }

    fn glass_place(&self, lens: Lens) -> Place {
        Place {
            panel: self.window,
            shadow: self.shadow.as_ref().map(|shadow| shadow.window),
            area: self.window_area(),
            lens,
            scale: self.scale,
        }
    }

    /// Takes over what was painted before there was a panel.
    pub fn begin_scene(&mut self, begun: Begun) {
        let lens = self
            .theme
            .panel(self.frame.full(), self.settings.glass_tint);
        let place = self.glass_place(lens);
        self.scene
            .get_or_insert_with(Scene::new)
            .go_on(begun, place);
    }

    /// The panel keeps the rim that it has, until it is watched again.
    fn stop_watching(&mut self) {
        if self.watched.take().is_some()
            && let Some(watch) = &self.watch
        {
            watch.stop();
        }
        if let Some(scene) = &mut self.scene {
            scene.stop();
        }
    }

    /// Has to be called before the panel is moved.
    pub fn forget_page(&self) {
        if let Some(watch) = &self.watch {
            watch.forget_page();
        }
    }

    /// Shows the rim that was painted meanwhile. Nothing else has to be drawn for that.
    pub fn show_rim(&mut self, canvas: &mut Canvas) -> win::Result<()> {
        if let Some(scene) = &mut self.scene {
            if scene.has_failed() {
                // The compositor has to do.
                (self.paints_glass, self.cannot_paint, self.dirty) = (false, true, true);
            }
            if let Some(glass) = scene.next() {
                scene.reuse(canvas.show_rim(glass)?);
            }
            return Ok(());
        }
        match self.watch.as_ref().and_then(Watch::next) {
            Some(rim) => canvas.show_rim(rim).map(|_| ()),
            None => Ok(()),
        }
    }

    /// Nothing is drawn for a while, so what the panel lets through can be found out.
    pub fn show_page(&self, canvas: &mut Canvas) {
        if let Some(watch) = &self.watch
            && self.watched.is_some()
            && (canvas.is_unread() || !watch.has_page())
        {
            watch.show_page(|pixels| canvas.read_page(pixels));
        }
    }

    /// Glass comes up as a whole, and its shadow with it.
    fn set_stance(&mut self, canvas: &mut Canvas) -> win::Result<()> {
        if !self.theme.glass {
            return canvas.set_stance(1.0, 1.0);
        }
        let is_open = !self.closing;
        let open = self.openness();
        let goal = if is_open { 1.0 } else { 0.97 };
        let spring = Spring::new(16.0, 0.6);
        // The panel is open already if it was made of something else before.
        let start = if open < 1.0 { SMALLEST } else { 1.0 };
        let size = self.motion.swing("size", start, goal, spring);
        // The window ends where the panel does.
        let stance = (size.min(1.0), open);
        canvas.set_stance(stance.0, stance.1)?;
        let is_visible = unsafe { IsWindowVisible(self.window) }.as_bool();
        if is_visible && self.shadow.is_none() {
            self.shadow = Shadow::new().ok();
        }
        let area = self.window_area();
        if let Some(shadow) = self.shadow.as_mut().filter(|_| is_visible) {
            let shape = (self.theme.corner * self.scale, self.scale);
            // A panel without its shadow is still usable.
            let _ = shadow.place(self.window, area, shape, self.theme.dark, stance);
        }
        Ok(())
    }

    /// 0 to 1 while the panel appears, and back while it closes.
    fn openness(&mut self) -> f32 {
        let goal = f32::from(u8::from(!self.closing));
        self.motion.approach("open", 0.35, goal, 20.0)
    }

    /// Tips wait for the mouse to rest, but the next one follows at once.
    fn schedule_tip(&mut self, before: Option<Tip>) {
        if self.tip == before {
            return;
        }
        let window = Some(self.window);
        unsafe {
            if self.tip.is_none() {
                let _ = KillTimer(window, TIMER_TIP);
                self.dirty |= std::mem::take(&mut self.tip_visible);
            } else if self.tip_visible {
                self.dirty = true;
            } else {
                SetTimer(window, TIMER_TIP, 500, None);
            }
        }
    }

    fn draw_content(&mut self, canvas: &mut Canvas) {
        let mut open = self.openness();
        if self.closing && open < 0.06 {
            self.finished = true;
        }
        if self.theme.glass {
            // Its content does not move on the panel, but with it.
            open = 1.0;
        }
        let rise = (1.0 - open) * if self.closing { 6.0 } else { 14.0 };
        let covered = self.menu.is_some() || self.dialog.is_some();
        canvas.opacity = open;
        self.interactive = !covered;
        self.draw_grip(canvas);

        // The list makes room to the left while another page comes in from the right.
        if self.view != View::List {
            self.page = self.view;
        }
        let page = self.motion.toggle("page", self.view != View::List, SMOOTH);
        if page < 0.995 {
            self.interactive = self.view == View::List && !covered;
            canvas.set_offset(-28.0 * page, rise);
            canvas.opacity = open * (1.0 - page).powi(4);
            self.draw_list(canvas);
        }
        if page > 0.005 {
            self.interactive = self.view != View::List && !covered;
            canvas.set_offset(44.0 * (1.0 - page), rise);
            canvas.opacity = open * ((page - 0.2) / 0.8).max(0.0);
            match self.page {
                View::Preview => self.draw_preview(canvas),
                View::Edit => self.draw_editor(canvas),
                View::Settings => self.draw_options(canvas),
                View::Welcome => self.draw_welcome(canvas),
                View::List => {}
            }
        }
        canvas.set_offset(0.0, 0.0);
        canvas.opacity = open;
        self.interactive = true;
        self.draw_toast(canvas);
        // Below a menu there is nothing to explain.
        if self.menu.is_some() {
            self.tip = None;
        }
        self.draw_menu(canvas);
        self.draw_tip(canvas);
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

    /// Whether an event means something that was changed after it was drawn: the lines of a text or
    /// the numbers of the entries.
    pub fn needs_frame_for(&self, event: &Event) -> bool {
        let moves = match event {
            Event::Key(press) => matches!(
                press.key,
                VK_UP | VK_DOWN | VK_PRIOR | VK_NEXT | VK_HOME | VK_END
            ),
            Event::MouseDown(..) => true,
            _ => false,
        };
        let is_number =
            |press: &KeyPress| press.control && matches!(press.key, VIRTUAL_KEY(0x31..=0x39));
        match self.view {
            View::Edit => moves && self.editor.as_ref().is_some_and(Editor::lacks_lines),
            View::List => {
                let counts = matches!(event, Event::Key(press) if is_number(press));
                counts && self.numbered.is_empty()
            }
            _ => false,
        }
    }

    pub fn handle(&mut self, event: Event) {
        let was_dirty = std::mem::replace(&mut self.dirty, true);
        if self.closing {
            return;
        }
        if let Some(opening) = &mut self.opening {
            opening.follow(&event);
        }
        if let Some(message) = self.unfinished_work() {
            match event {
                Event::Key(_) | Event::MouseDown(..) | Event::Close => {
                    return self.notify(message);
                }
                Event::RightClick(..)
                | Event::Character(_)
                | Event::Composition(_)
                | Event::Committed(_)
                | Event::OpenSettings => return,
                _ => {}
            }
        }
        match event {
            Event::MouseMove(x, y) => {
                if let Some(id) = self.pulled_out(x, y) {
                    return self.drag_out(id);
                }
                let before = self.touched();
                // Windows also reports movements when only the window has changed.
                let moved = self.mouse != Some((x, y));
                let was_by_mouse = self.by_mouse;
                self.by_mouse |= moved;
                self.mouse = Some((x, y));
                self.drag_to(x, y);
                // Most movements change nothing that can be seen.
                let drags = match self.drag {
                    Some(Drag::Window(_)) => self.resized,
                    _ => self.drag.is_some(),
                };
                let changed = self.touched() != before || self.by_mouse != was_by_mouse;
                // How far it has moved is only seen with the next frame.
                let rests = self.menu.as_ref().is_some_and(|menu| menu.rests);
                // Light follows the mouse on glass.
                let follows = moved && (self.theme.glass || rests);
                self.dirty = was_dirty || drags || changed || follows;
            }
            Event::MouseLeave => self.mouse = None,
            Event::MouseDown(x, y) => self.mouse_down(x, y),
            Event::MouseUp(x, y) => {
                self.mouse = Some((x, y));
                self.finish_drag();
                self.pulled = None;
                let pressed = self.pressed.take();
                let dropped = self.dropped_tab(pressed.as_ref(), x);
                self.tab_drag = false;
                if let Some(action) = dropped {
                    self.perform(action);
                    return;
                }
                if let Some(action) =
                    pressed.filter(|action| self.action_at(x, y).as_ref() == Some(action))
                {
                    let (control, shift) = (is_down(VK_CONTROL), is_down(VK_SHIFT));
                    let action = self.meaning_at((x, y), action, control || shift);
                    let action = self.meaning_of(action, control, shift);
                    self.perform(action);
                }
            }
            // After a click there is nothing left of it.
            Event::CaptureLost => {
                self.finish_drag();
                (self.pressed, self.tab_drag, self.pulled) = (None, false, None);
            }
            Event::Rescaled(scale, area) => self.rescale(scale, area),
            Event::RightClick(x, y) => self.right_click(x, y),
            Event::Wheel(notches) => self.wheel(notches),
            Event::WheelAcross(notches) => self.move_across(notches * 96.0),
            Event::Key(press) => self.key(press),
            Event::KeyUp => {}
            Event::Character(unit) => {
                if !(self.drops_space && unit == u16::from(b' ')) {
                    self.edit(|field| field.unit(unit));
                }
            }
            Event::Committed(text) => {
                self.composes = false;
                self.edit(|field| {
                    field.composition.clear();
                    field.insert(&text)
                });
            }
            Event::Composition(text) => {
                self.composes = !text.is_empty();
                self.edit(|field| {
                    field.composition = text;
                    Edit::Moved
                });
            }
            Event::Deactivated => {
                // Keys go somewhere else now, where the shortcuts have to work.
                if self.options.recording.is_some() {
                    self.stop_recording();
                }
                // This is asked only once.
                let asks = |dialog: &Dialog| matches!(dialog.kind, DialogKind::RestartExplorer(_));
                if self.is_left()
                    && matches!(self.view, View::List | View::Preview)
                    && !self.dialog.as_ref().is_some_and(asks)
                {
                    self.close();
                }
            }
            Event::WentTo(window) => {
                self.dirty = was_dirty;
                if let Some(watch) = &self.watch {
                    watch.hurry();
                }
                if let Some(scene) = &self.scene {
                    scene.hurry();
                }
                if paste::is_target(window) {
                    self.went_to.retain(|other| *other != window);
                    self.went_to.push(window);
                }
            }
            Event::Activated => {
                self.dirty = was_dirty || self.theme.glass;
                // There may be another number of screens.
                self.paints_glass = Scene::is_possible() && !self.cannot_paint;
                self.keep_time(true);
                if let Some(shadow) = &mut self.shadow {
                    shadow.follow();
                }
            }
            // The rim is shown whatever has happened.
            Event::Below => self.dirty = was_dirty,
            Event::Refresh => {
                // Recording can be paused in the tray as well.
                if let Ok(settings) = Settings::load(&self.store) {
                    self.settings.paused = settings.paused;
                    self.stored.paused = settings.paused;
                }
                self.change_unasked(|app| {
                    let result = app.load();
                    app.report(result);
                });
            }
            Event::OpenSettings => {
                // What is being changed or asked comes first.
                let is_free = matches!(self.view, View::List | View::Preview);
                if is_free && self.dialog.is_none() {
                    self.perform(Action::OpenSettings);
                }
            }
            Event::Loaded => self.change_unasked(|app| {
                app.take_loaded();
                app.take_found();
            }),
            Event::ThemeChanged => self.apply_appearance(),
            Event::CaretBlink => {
                self.dirty = was_dirty;
                if self.blinks {
                    self.caret_visible = !self.caret_visible;
                    self.dirty |= self.focus.is_some();
                }
                self.keep_time(self.has_focus());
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
            Event::TipDue => {
                unsafe {
                    let _ = KillTimer(Some(self.window), TIMER_TIP);
                }
                self.tip_visible = self.tip.is_some();
            }
            Event::Close => self.close_or_ask(),
        }
    }

    /// Runs the timer of the caret and of messages only while there is something for it to do.
    /// Nothing blinks in a panel that only stays beside the window that is used.
    fn keep_time(&mut self, has_focus: bool) {
        let blinks = !self.is_pinned || has_focus;
        if std::mem::replace(&mut self.blinks, blinks) != blinks {
            self.dirty |= self.focus.is_some() && self.caret_visible != blinks;
            self.caret_visible = blinks;
        }
        let runs = blinks || self.toast.is_some();
        if std::mem::replace(&mut self.timer_runs, runs) != runs {
            unsafe {
                if runs {
                    SetTimer(Some(self.window), TIMER_CARET, CARET_BLINK, None);
                } else {
                    let _ = KillTimer(Some(self.window), TIMER_CARET);
                }
            }
        }
    }

    /// Whether the user went on to another window, which closes most pages.
    pub fn is_left(&self) -> bool {
        // While developing, the panel can stay open next to other windows.
        let stays = self.busy || self.is_pinned || self.arguments.trace.is_some();
        !stays && !self.has_focus()
    }

    pub fn has_focus(&self) -> bool {
        unsafe { GetForegroundWindow() == self.window }
    }

    /// Closes the panel unless that would throw changes away.
    fn close_or_ask(&mut self) {
        if self.view == View::Edit {
            self.leave_editor(true);
        } else {
            // What was typed there counts.
            self.set_focus(None);
            self.close();
        }
    }

    /// The user goes on somewhere else.
    pub fn leave(&mut self) {
        if !self.is_pinned {
            self.close();
        }
    }

    pub fn close(&mut self) {
        self.finish_drag();
        self.closing = true;
    }

    /// Its shadow is a window of its own, which would stay until the process ends.
    fn hide(&mut self) {
        // The desktop, as it is seen without the panel, would be taken for what the panel lets through.
        self.stop_watching();
        unsafe {
            let _ = ShowWindow(self.window, SW_HIDE);
        }
        self.shadow = None;
    }

    /// Tells why something did not work, in a window that may be hidden already.
    pub fn stay(&mut self, text: impl Into<String>) {
        unsafe {
            if !IsWindowVisible(self.window).as_bool() {
                let _ = ShowWindow(self.window, SW_SHOW);
                let _ = SetForegroundWindow(self.window);
            }
        }
        // The last frame may have been the end of fading out.
        self.dirty = true;
        self.notify(text);
    }

    /// Last work before the process ends. Returns `false` if the panel has to stay, to tell that
    /// something did not work.
    pub fn finish(&mut self) -> bool {
        self.hide();
        if self.options.recording.is_some() {
            self.stop_recording();
        }
        if let Err(error) = self.delete_now() {
            (self.closing, self.finished) = (false, false);
            // What was open when the panel was closed is open again.
            match &self.dialog {
                Some(dialog) => self.set_focus(dialog.field.is_some().then_some(Focus::Dialog)),
                None => {
                    self.set_focus(self.page_focus());
                    self.focus_menu();
                }
            }
            self.stay(format!("没有删除：{error}"));
            return false;
        }
        true
    }

    /// Returns whether everything is gone that was deleted. What is not is in the list again.
    pub fn delete_for_good(&mut self) -> bool {
        let result = self.delete_now();
        if let Err(error) = &result {
            self.notify(format!("没有删除：{error}"));
        }
        result.is_ok()
    }

    fn delete_now(&mut self) -> win::Result<()> {
        let deleted = std::mem::take(&mut self.deleted);
        if deleted.is_empty() {
            return Ok(());
        }
        let result = self.store.delete_unless_copied(&deleted);
        let _ = self.load();
        result
    }

    /// Which clickable areas the mouse is in.
    fn touched(&self) -> Vec<usize> {
        let Some(mouse) = self.mouse else {
            return Vec::new();
        };
        let hits = self.hits.iter().map(|(area, _)| area);
        hits.chain(&self.explained)
            .enumerate()
            .filter(|(_, area)| area.contains(mouse))
            .map(|(index, _)| index)
            .collect()
    }

    pub fn action_at(&self, x: f32, y: f32) -> Option<Action> {
        self.hits
            .iter()
            .rev()
            .find(|(area, _)| area.contains((x, y)))
            .map(|(_, action)| action.clone())
    }

    fn mouse_down(&mut self, x: f32, y: f32) {
        self.mouse = Some((x, y));
        self.pressed_at = (x, y);
        self.by_mouse = true;
        self.tip_visible = false;
        let action = self.action_at(x, y);
        if self.options.recording.is_some()
            && !matches!(action, Some(Action::Option(Choice::Record(_))))
        {
            self.stop_recording();
        }
        self.drag = self.window_drag_at((x, y), action.as_ref());
        if self.drag.is_some() {
            return;
        }
        match action {
            Some(Action::Edit(focus)) => {
                self.set_focus(Some(focus));
                self.drag = Some(Drag::Text(focus));
                self.place_caret(focus, (x, y), is_down(VK_SHIFT));
            }
            Some(Action::Editor(Command::Surface)) => {
                self.drag = Some(Drag::Sketch);
                self.begin_gesture(x, y);
            }
            Some(Action::Scrollbar) => self.drag = Some(Drag::Scrollbar(y, self.current_scroll())),
            Some(Action::Across) => {
                let across = self.preview.as_ref().map_or(0.0, |preview| preview.across);
                self.drag = Some(Drag::Across(x, across));
            }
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

    /// The entry that the user begins to drag with this movement.
    fn pulled_out(&self, x: f32, y: f32) -> Option<i64> {
        let pressed = self.pressed.clone()?;
        let Action::Paste(id) = self.meaning_at(self.pressed_at, pressed, true) else {
            return None;
        };
        // More than the system asks for, because a click with a shaky hand is a paste.
        let least = 6.0;
        let (across, down) = (x - self.pressed_at.0, y - self.pressed_at.1);
        let is_far = across.hypot(down) >= least;
        (is_far && self.view == View::List && self.menu.is_none()).then_some(id)
    }

    /// Loads an entry for another program. A large picture or a file on the network takes a while.
    fn drag_out(&mut self, id: i64) {
        self.pressed = None;
        let bundle = self.dragged(id);
        let ticket = self.ticket();
        self.pulled = Some((ticket, id));
        let archive = self.loader.archive.clone();
        self.loader.request(Request::Task(Box::new(move || {
            // This may be the last copy, of which the history has only the text so far. A test must
            // not ask the Xuan of the user, which this thread would find.
            if !cfg!(test) {
                system::complete_last_copy();
            }
            Done::Gathered(ticket, archive.read(|store| bundle.load(store)))
        })));
    }

    /// Lets the user drop what was loaded on another program.
    fn drop_elsewhere(&mut self, ticket: u64, gathered: win::Result<Gathered>) {
        let Some((_, id)) = self.pulled.filter(|(awaited, _)| *awaited == ticket) else {
            return;
        };
        self.pulled = None;
        // The message about that can still be on its way.
        if !is_button_held() {
            return;
        }
        self.mouse = None;
        // If it is cancelled, the files that were written for it are deleted here.
        let result = gathered.and_then(|gathered| {
            let dropped = clipboard::drag(self.window, &gathered.content)?;
            if dropped != Dropped::Cancelled {
                gathered.keep();
            }
            Ok(dropped)
        });
        match result {
            Ok(Dropped::Taken) if !self.is_pinned => self.close(),
            // Another one can be dragged while some are chosen.
            Ok(Dropped::Taken) => {
                if self.mark_of(id).is_some() {
                    self.marked.clear();
                }
            }
            // The panel stays for another try, also if a window was in front meanwhile.
            Ok(Dropped::Unclear | Dropped::Cancelled) => unsafe {
                let _ = SetForegroundWindow(self.window);
            },
            Ok(Dropped::Failed(reason)) => {
                // Otherwise the panel closes before anybody can read this.
                unsafe {
                    let _ = SetForegroundWindow(self.window);
                }
                self.notify(format!("对方应用没有接收成功：{reason}"));
            }
            Err(error) => self.notify(error.to_string()),
        }
    }

    fn drag_to(&mut self, x: f32, y: f32) {
        match self.drag {
            Some(Drag::Text(focus)) => self.place_caret(focus, (x, y), true),
            Some(Drag::Sketch) => self.drag_gesture(x, y),
            Some(Drag::Scrollbar(from, scroll)) => {
                self.set_scroll(scroll + (y - from) * self.scroll_ratio);
            }
            Some(Drag::Across(from, across)) => {
                let across = across + (x - from) * self.scroll_ratio_across;
                if let Some(preview) = &mut self.preview {
                    preview.across = across;
                }
            }
            Some(Drag::Tint) => {
                let tint = self.options.tint_at(x);
                self.change_tint(tint);
            }
            Some(Drag::Window(_)) => self.drag_window(),
            None => {}
        }
    }

    fn place_caret(&mut self, focus: Focus, (x, y): (f32, f32), select: bool) {
        self.caret_visible = true;
        let Some((_, layout, (left, top))) =
            self.text_layouts.iter().find(|(owner, ..)| *owner == focus)
        else {
            return;
        };
        let place = layout.place_at(x - left, y - top);
        if let Some(field) = self.field(focus) {
            field.click(place.unit, select);
        }
        // Dragging out of the visible part scrolls.
        if let Some(editor) = self.editor.as_mut().filter(|_| focus == Focus::Content) {
            editor.caret_placed(place);
        }
    }

    fn right_click(&mut self, x: f32, y: f32) {
        self.mouse = Some((x, y));
        self.by_mouse = true;
        let action = self.action_at(x, y);
        // The tags in a menu have one of their own as well.
        let menu = self.menu.as_ref().and_then(|menu| menu.contents);
        let tag = match (menu, &action) {
            (Some(Contents::Groups), Some(Action::Show(Filter::Tag(tag)))) => Some((*tag, None)),
            (Some(Contents::Tags(_)), Some(Action::ToggleTag(tag, id))) => Some((*tag, Some(*id))),
            _ => None,
        };
        if let Some((tag, entry)) = tag {
            return self.turn_menu(Contents::Tag(tag, entry));
        }
        let action = action.map(|action| self.meaning_at((x, y), action, true));
        self.close_menu();
        // The mouse pointer itself takes some room.
        let pointer = rect(x - 2.0, y - 4.0, 4.0, 8.0);
        match action {
            Some(Action::Paste(id)) if self.view == View::List && self.mark_of(id).is_some() => {
                self.open_contents(Contents::Marked, (pointer, pointer), Align::Start);
            }
            Some(
                Action::Paste(id)
                | Action::EntryMenu(id)
                | Action::ToggleFavorite(id)
                | Action::TogglePin(id)
                | Action::OpenPreview(id)
                | Action::Change(id)
                | Action::TagsMenu(id)
                | Action::Delete(id),
            ) => self.open_entry_menu(id, (pointer, pointer), Align::Start),
            Some(Action::OnlyTag(tag)) => {
                let entry = self.entry_at(x, y);
                if let Some(id) = entry {
                    self.select_entry(id);
                }
                let contents = Contents::Tag(tag, entry);
                self.open_contents(contents, (pointer, pointer), Align::Start);
            }
            Some(Action::GroupsMenu) => self.open_groups_menu(),
            _ => {}
        }
    }

    /// The entry on which something lies.
    fn entry_at(&self, x: f32, y: f32) -> Option<i64> {
        if self.view == View::Preview {
            return self.preview.as_ref().map(|preview| preview.entry);
        }
        let mut hits = self.hits.iter().rev();
        hits.find_map(|(area, action)| match action {
            Action::Paste(id) if area.contains((x, y)) => Some(*id),
            _ => None,
        })
    }

    /// The icon of a program is a button of its own, but it lies on an entry, which is meant by all
    /// but a simple click.
    fn meaning_at(&self, (x, y): (f32, f32), action: Action, is_for_entry: bool) -> Action {
        let is_icon = matches!(action, Action::OnlySource(_)) && self.menu.is_none();
        let entry = self.entry_at(x, y);
        let is_for_entry = is_for_entry && self.view == View::List;
        match entry.filter(|_| is_icon && is_for_entry) {
            Some(id) => Action::Paste(id),
            None => action,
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
        self.set_scroll(self.current_scroll() - notches * 96.0);
    }

    /// Moves a wide table. The limits are applied while drawing.
    fn move_across(&mut self, distance: f32) {
        let is_covered = self.menu.is_some() || self.dialog.is_some();
        let preview = self.preview.as_mut().filter(|_| self.view == View::Preview);
        if let Some(preview) = preview.filter(|_| !is_covered) {
            preview.across += distance;
        }
    }

    fn current_scroll(&self) -> f32 {
        match (self.view, &self.preview) {
            (View::Preview, Some(preview)) => preview.scroll,
            (View::Settings, _) => self.options.scroll,
            (View::Edit, _) => self.editor.as_ref().map_or(0.0, |editor| editor.scroll),
            _ => self.scroll,
        }
    }

    /// The limits are applied while drawing, where the height of the content is known.
    fn set_scroll(&mut self, scroll: f32) {
        match (self.view, &mut self.preview) {
            (View::Preview, Some(preview)) => preview.scroll = scroll,
            (View::Settings, _) => self.options.scroll = scroll,
            (View::Edit, _) => {
                if let Some(editor) = &mut self.editor {
                    editor.scroll = scroll;
                }
            }
            _ => self.scroll = scroll,
        }
    }

    pub fn field(&mut self, focus: Focus) -> Option<&mut Field> {
        match focus {
            Focus::Search => Some(&mut self.search),
            Focus::Tag => Some(&mut self.tag_search),
            Focus::Dialog => self.dialog.as_mut()?.field.as_mut(),
            Focus::Content => self.editor.as_mut()?.field(),
            Focus::MaxCount => Some(&mut self.options.max_count),
            Focus::MaxSpace => Some(&mut self.options.max_space),
            Focus::MaxIcons => Some(&mut self.options.max_icons),
        }
    }

    /// What has the focus on the current page without a click.
    pub fn page_focus(&self) -> Option<Focus> {
        match self.view {
            View::List => Some(Focus::Search),
            View::Edit if self.editor.as_ref().is_some_and(Editor::is_text) => Some(Focus::Content),
            _ => None,
        }
    }

    pub fn set_focus(&mut self, focus: Option<Focus>) {
        if self.focus == focus {
            return;
        }
        let limits = [Focus::MaxCount, Focus::MaxSpace, Focus::MaxIcons];
        if self.focus.is_some_and(|focus| limits.contains(&focus)) {
            self.apply_limits();
        }
        // Its text would go to what has the focus now.
        self.stop_composing();
        self.focus = focus;
        self.caret_visible = true;
    }

    pub fn stop_composing(&mut self) {
        if !std::mem::take(&mut self.composes) {
            return;
        }
        self.edit(|field| {
            field.composition.clear();
            Edit::Moved
        });
        super::cancel_composition(self.window);
    }

    pub fn edit(&mut self, change: impl FnOnce(&mut Field) -> Edit) {
        let Some(focus) = self.focus else { return };
        // Typing while a menu is open or a shortcut is recorded is not meant for the field.
        if (self.menu.is_some() && focus == Focus::Search) || self.options.recording.is_some() {
            return;
        }
        let Some(field) = self.field(focus) else {
            return;
        };
        let before = (focus == Focus::Content).then(|| field.clone());
        let edit = change(field);
        self.caret_visible = true;
        if let (Some(before), Some(editor)) = (before, &mut self.editor) {
            editor.field_changed(before, edit);
        }
        if edit == Edit::Changed && focus == Focus::Search {
            self.selected = 0;
            self.scroll = 0.0;
            self.arrangement += 1;
            self.update_shown();
        }
        if edit == Edit::Changed && focus == Focus::Tag {
            self.find_tags();
        }
    }

    fn key(&mut self, press: KeyPress) {
        let KeyPress { key, .. } = press;
        // Whatever has opened since then, the key is still the same one while it is held.
        self.drops_space &= press.repeated && key == VK_SPACE;
        if press.alt && key == VK_F4 {
            return self.close_or_ask();
        }
        if self.options.recording.is_some() {
            return self.record_shortcut(press);
        }
        if let Some(menu) = &self.menu {
            // It would be typed into what the menu opens.
            self.drops_space |= key == VK_SPACE && !menu.has_field();
            return self.menu_press(press);
        }
        if self.dialog.is_some() {
            match key {
                VK_ESCAPE => return self.perform(Action::Cancel),
                // Held since it was pressed in a menu, the key would confirm at once.
                VK_RETURN if press.repeated => return,
                VK_RETURN if !press.control && self.needs_control() => return,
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
            (View::Edit, _) => self.editor_key(press),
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
            (View::Preview, VK_E) if press.control && !repeated => {
                if let Some(id) = self.preview.as_ref().map(|preview| preview.entry) {
                    self.perform(Action::Change(id));
                }
                true
            }
            (View::Preview, VK_T) if press.control && !repeated => {
                if let Some(id) = self.preview.as_ref().map(|preview| preview.entry) {
                    self.perform(Action::TagsMenu(id));
                }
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
                let page = self.frame.sheet().height - 14.0;
                let scroll = match key {
                    VK_DOWN => self.current_scroll() + 60.0,
                    VK_UP => self.current_scroll() - 60.0,
                    VK_NEXT => self.current_scroll() + page,
                    VK_PRIOR => self.current_scroll() - page,
                    VK_END => f32::MAX,
                    _ => 0.0,
                };
                self.set_scroll(scroll);
                true
            }
            (View::Preview, VK_LEFT | VK_RIGHT) => {
                self.move_across(if key == VK_LEFT { -80.0 } else { 80.0 });
                true
            }
            (View::Settings, VK_LEFT | VK_RIGHT) if self.focus.is_none() => {
                self.turn_page(key == VK_RIGHT);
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
        let acts_on_entry = match key {
            VK_RETURN | VK_TAB | VK_APPS => true,
            // Otherwise it changes what is searched for.
            VK_DELETE => !self.search.can_delete_forward(),
            VK_F10 => shift,
            // Numbers are for the entries that have them on the screen, whatever is found later.
            VK_E | VK_D | VK_P | VK_T | VK_G => control,
            _ => false,
        };
        if acts_on_entry {
            self.find_first();
        }
        let selected = self.selected_entry().map(|entry| entry.id);
        let composing = !self.search.composition.is_empty();
        if repeated && self.spent_key == Some(key) {
            return true;
        }
        self.spent_key = None;
        let is_spent = if key == VK_ESCAPE && self.pulled.is_some() {
            self.pulled = None;
            true
        } else {
            self.is_marking() && !composing && self.marked_key(press)
        };
        if is_spent {
            self.spent_key = Some(key);
            return true;
        }
        match key {
            VK_ESCAPE if !composing => self.close(),
            VK_UP | VK_DOWN if shift && !composing => self.mark_next(key == VK_DOWN),
            // The text comes first.
            VK_A if control && self.search.selected_text() == self.search.text() => {
                self.mark_all();
            }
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
            VK_E if control && !repeated => {
                if let Some(id) = selected {
                    self.perform(Action::Change(id));
                }
            }
            VK_D if control && !repeated => {
                if let Some(id) = selected {
                    self.perform(Action::ToggleFavorite(id));
                }
            }
            VK_P if control && !repeated => {
                if let Some(id) = selected {
                    self.perform(Action::TogglePin(id));
                    // It may be somewhere else in the list now.
                    self.reveal_selection = true;
                }
            }
            VK_T if control && !repeated => {
                if let Some(id) = selected {
                    self.perform(Action::TagsMenu(id));
                }
            }
            VK_DELETE if !self.search.can_delete_forward() => {
                // Held for too long, it would delete one entry after another, also after it has
                // emptied the search.
                if let Some(id) = selected.filter(|_| !repeated) {
                    self.perform(Action::Delete(id));
                }
            }
            VK_Z if control => self.perform(Action::Undo),
            VK_G if control && !repeated => {
                if let Some(id) = selected {
                    self.perform(Action::Locate(id));
                }
            }
            VK_APPS => self.open_menu_with_keyboard(),
            VK_F10 if shift => self.open_menu_with_keyboard(),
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
                if let Some(id) = self.numbered.get((key.0 - 0x31) as usize) {
                    self.perform(Action::Paste(*id));
                }
            }
            _ => return false,
        }
        true
    }

    /// Keys that act on all entries that are chosen instead of the selected one.
    fn marked_key(&mut self, press: KeyPress) -> bool {
        let KeyPress {
            key,
            repeated,
            shift,
            control,
            ..
        } = press;
        let action = match key {
            VK_ESCAPE => Action::UnmarkAll,
            VK_RETURN => Action::PasteMarked(shift),
            VK_DELETE if !self.search.can_delete_forward() => Action::DeleteMarked,
            VK_D if control => Action::FavoriteMarked,
            VK_T if control => Action::MarkedMenu,
            VK_APPS => Action::MarkedMenu,
            VK_F10 if shift => Action::MarkedMenu,
            VK_P if control => {
                if !repeated {
                    self.pin_marked();
                }
                return true;
            }
            // They have the numbers of their order.
            VIRTUAL_KEY(0x31..=0x39) if control => return true,
            _ => return false,
        };
        if !repeated {
            let is_menu = action == Action::MarkedMenu;
            self.perform(action);
            if is_menu {
                self.menu_key(VK_DOWN);
            }
        }
        true
    }

    pub fn edit_key(&mut self, press: KeyPress) {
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
                // Nobody else can read the clipboard while the background process does.
                system::complete_last_copy();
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
                let text = field.selected_text();
                let text = match self
                    .editor
                    .as_ref()
                    .filter(|_| self.focus == Some(Focus::Content))
                {
                    Some(editor) => editor.stored(text),
                    None => text,
                };
                let text = Some(text).filter(|text| !text.is_empty());
                if text.is_some() {
                    let content = Content {
                        text,
                        ..Default::default()
                    };
                    system::complete_last_copy();
                    let _ = self.write(&content, None);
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

    pub fn select(&mut self, index: usize) {
        self.selected = index.min(self.shown.len().saturating_sub(1));
        self.reveal_selection = true;
        self.by_mouse = false;
    }

    // ---- actions ----

    pub fn perform(&mut self, action: Action) {
        let keep_menu = match action {
            Action::ToggleTag(..) => self.menu.as_ref().is_some_and(Menu::has_field),
            _ => matches!(
                action,
                Action::ToggleMember(..)
                    | Action::GroupMarked(_)
                    | Action::TagMarked(_)
                    | Action::TagsMenu(_)
                    | Action::TagMenu(..)
                    | Action::NewTag(_)
                    | Action::PaintTag(..)
                    | Action::Nothing
            ),
        };
        if !keep_menu {
            self.close_menu();
        }
        match action {
            Action::Nothing
            | Action::Move
            | Action::CloseMenu
            | Action::Edit(_)
            | Action::Scrollbar
            | Action::Across => {}
            Action::Paste(id) => {
                self.paste(id, false);
            }
            Action::PastePlain(id) => {
                self.paste(id, true);
            }
            Action::Copy(text) => {
                let content = Content {
                    text: Some(text.clone()),
                    ..Default::default()
                };
                system::complete_last_copy();
                match self.write(&content, None) {
                    Ok(()) => self.notify(format!("已复制 {text}")),
                    Err(error) => self.notify(format!("无法写入剪贴板：{error}")),
                }
            }
            Action::OpenPreview(id) => {
                if let Some(entry) = self.entry(id).cloned() {
                    self.preview = None;
                    if self.load_preview(&entry) {
                        self.set_focus(None);
                        self.view = View::Preview;
                    }
                }
            }
            Action::Change(id) => self.open_editor(id),
            Action::Editor(command) => self.edit_command(command),
            Action::ToggleFavorite(id) => {
                let favorite = self.entry(id).is_some_and(|entry| !entry.favorite);
                let result = self
                    .store
                    .set_favorite(id, favorite)
                    .and_then(|()| self.load());
                self.report(result);
            }
            Action::TogglePin(id) => {
                let pinned = self.entry(id).is_some_and(|entry| !entry.pinned);
                let selected = self.selected_entry().map(|entry| entry.id);
                let result = self
                    .store
                    .set_pinned(id, pinned, win::now_ms())
                    .and_then(|()| self.load());
                self.report(result);
                // Even the first one stays selected when it is not the first any more.
                if let Some(selected) = selected {
                    self.select_entry(selected);
                }
            }
            Action::PinPanel => self.is_pinned = !self.is_pinned,
            Action::EntryMenu(id) => {
                let button = self.anchor_of(&Action::EntryMenu(id));
                self.open_entry_menu(id, (self.up_to_margin(button), button), Align::End);
            }
            Action::Delete(id) => {
                if self.delete(&[id], "已删除".to_owned()) {
                    self.marked.retain(|marked| *marked != id);
                }
            }
            Action::Undo => {
                self.deleted.clear();
                self.toast = None;
                self.update_shown();
            }
            Action::Show(filter) => {
                if self.view == View::Preview {
                    self.perform(Action::Back);
                }
                self.show_filter(filter);
            }
            Action::GroupsMenu => self.open_groups_menu(),
            Action::ClearSearch => {
                self.search = Field::default();
                self.show_filter(self.filter);
            }
            Action::NewGroup(entry) => {
                self.open_dialog(Dialog::with_field(
                    DialogKind::NewGroup(entry),
                    "新建分组",
                    "",
                    "新建",
                ));
            }
            Action::RenameGroup(group) => {
                let name = self.group_name(group);
                self.open_dialog(Dialog::with_field(
                    DialogKind::RenameGroup(group),
                    "重命名分组",
                    &name,
                    "重命名",
                ));
            }
            Action::DeleteGroup(group) => {
                let message = "里面的条目会留在历史里，\n之后可能被自动清理。";
                let title = format!("删除分组“{}”？", self.group_name(group));
                let kind = DialogKind::DeleteGroup(group);
                let dialog = Dialog::confirm(kind, &title, message, "删除");
                self.open_dialog(dialog.danger());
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
                // It can be back in a list that shows only this group.
                self.select_entry(id);
                self.refresh_menu();
            }
            Action::TagsMenu(id) => self.open_tags_menu(id),
            Action::TagMenu(tag, entry) => self.turn_menu(Contents::Tag(tag, entry)),
            Action::OnlyTag(tag) => self.show_only(Filter::Tag(tag)),
            Action::OnlySource(source) => self.show_only(Filter::Source(source)),
            Action::Locate(id) => self.locate(id),
            Action::Mark(id) => self.mark(id),
            Action::MarkTo(id) => self.mark_to(id),
            Action::UnmarkAll => self.marked.clear(),
            Action::PasteMarked(plain) => self.paste_marked(plain),
            Action::DeleteMarked => self.delete_marked(),
            Action::FavoriteMarked => self.favorite_marked(),
            Action::MarkedMenu => self.open_marked_menu(),
            Action::GroupMarked(group) => self.group_marked(group),
            Action::TagMarked(tag) => self.tag_marked(tag),
            Action::NewGroupOfMarked => {
                let kind = DialogKind::NewGroupOfMarked;
                self.open_dialog(Dialog::with_field(kind, "新建分组", "", "新建"));
            }
            Action::NewTag(entry) => self.add_typed_tag(entry),
            Action::PaintTag(tag, hue) => self.paint_tag(tag, hue),
            Action::RenameTag(tag) => {
                let (kind, name) = (DialogKind::RenameTag(tag), self.tag_name(tag));
                self.open_dialog(Dialog::with_field(kind, "重命名标签", &name, "重命名"));
            }
            Action::DeleteTag(tag) => {
                let title = format!("删除标签“{}”？", self.tag_name(tag));
                let message = "带这个标签的条目会留在历史里。";
                let kind = DialogKind::DeleteTag(tag);
                let dialog = Dialog::confirm(kind, &title, message, "删除");
                self.open_dialog(dialog.danger());
            }
            Action::ToggleTag(tag, entry) => self.toggle_tag(tag, entry),
            Action::OpenLink(id) => match self.whole_link(id) {
                Ok(link) => {
                    system::open(&link);
                    self.leave();
                }
                Err(error) => self.notify(error.to_string()),
            },
            Action::ShowInFolder(id) => {
                let file = self
                    .entry(id)
                    .and_then(|entry| entry.preview.lines().next().map(PathBuf::from));
                match file {
                    Some(file) if clipboard::exists(&file) => {
                        system::show_in_folder(&file);
                        self.leave();
                    }
                    _ => self.notify("原文件已移动或删除"),
                }
            }
            Action::Back if self.view == View::Edit => self.leave_editor(false),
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

    /// The address that a link leads to. The list only has the beginning of a long one.
    fn whole_link(&self, id: i64) -> win::Result<String> {
        let text = self.store.payload(id, Format::Text)?.ok_or(LOST)?;
        Ok(clipboard::complete_link(&String::from_utf8_lossy(&text)))
    }

    /// Takes entries out of the list. They are gone for good a little later. Returns `false` if nothing
    /// was done, because those from before could not be deleted, which the user has to know.
    pub fn delete(&mut self, entries: &[i64], message: String) -> bool {
        if !self.delete_for_good() {
            return false;
        }
        let times = self.entries_of(entries).into_iter();
        let times: Vec<_> = times.map(|entry| (entry.id, entry.time)).collect();
        self.deleted.extend(times);
        self.view = View::List;
        self.set_focus(Some(Focus::Search));
        self.update_shown();
        let until = Instant::now() + Duration::from_millis(4200);
        self.toast = Some(Toast {
            text: message,
            undo: true,
            until,
        });
        true
    }

    /// Writes to the clipboard, and tells the background process what that is. It has to know when a
    /// tool puts it back after a paste of its own. If it is all of an `entry`, that is known.
    fn write(&self, content: &Content, entry: Option<i64>) -> win::Result<()> {
        clipboard::write(content)?;
        let entry = entry.map_or(Ok(None), |entry| self.store.fingerprint(entry));
        let marks = entry.and_then(|entry| Marks::of(content, entry, self.store.key()));
        if let Ok(marks) = marks {
            let (wparam, lparam) = marks.encode();
            system::tell_daemon(system::WRITTEN, wparam, lparam);
        }
        Ok(())
    }

    pub fn paste(&mut self, id: i64, plain: bool) -> bool {
        // Something large takes a while to read and to decode, and the target needs the focus
        // anyway. Only files are looked for before that, because they often are not there.
        let has_files = self.entry(id).is_some_and(|it| it.kind == Kind::Files);
        if !has_files {
            self.hide_to_paste();
            // This may be the last copy, of which the history has only the text so far.
            system::complete_last_copy();
        }
        let content = match Content::load(&self.store, id, plain) {
            Ok(Some(content)) => content,
            Ok(None) => return self.cannot_paste(LOST),
            Err(error) => return self.cannot_paste(error.to_string()),
        };
        if content.has_missing_files() {
            self.missing.insert(id, true);
            self.refresh_preview(id);
            return self.cannot_paste("原文件已移动或删除，无法粘贴");
        }
        // Their paths can be pasted as text whether they are there or not.
        if !content.files.is_empty() && self.seems_missing(id) {
            self.look_again(id);
            // The list may show another file of it, or a picture, which is higher.
            self.anchor_scroll();
            self.update_shown();
        }
        self.hide_to_paste();
        if has_files {
            system::complete_last_copy();
        }
        // The paths of files are something else than their entry.
        let is_file = |it: &Entry| matches!(it.kind, Kind::Image | Kind::Files);
        let is_paths = content.text.is_some() && self.entry(id).is_some_and(is_file);
        let entry = (!is_paths).then_some(id);
        self.paste_content(&content, entry)
    }

    pub fn hide_to_paste(&mut self) {
        if !self.is_pinned {
            self.hide();
        }
    }

    fn cannot_paste(&mut self, text: impl Into<String>) -> bool {
        self.stay(text);
        false
    }

    /// Puts this on the clipboard and pastes it. If it is all of an `entry`, that is known.
    /// Returns whether it is on the clipboard.
    pub fn paste_content(&mut self, content: &Content, entry: Option<i64>) -> bool {
        self.hide_to_paste();
        if let Err(error) = self.write(content, entry) {
            return self.cannot_paste(format!("无法写入剪贴板：{error}"));
        }
        self.finished = !self.is_pinned;
        let target = self.target(paste::is_shown);
        let target = target.unwrap_or_else(paste::first_window);
        if !target.is_invalid() && paste::focus(target) && win::accepts_input_from_us(target) {
            paste::send_paste();
        } else {
            let (wparam, lparam) = Hint::PasteManually.encode();
            system::tell_daemon(system::HINT, wparam, lparam);
        }
        true
    }

    pub fn group_name(&self, id: i64) -> String {
        self.groups
            .iter()
            .find(|group| group.id == id)
            .map_or_else(String::new, |group| group.name.clone())
    }

    pub fn select_entry(&mut self, id: i64) {
        let mut shown = self.shown.iter();
        if let Some(index) = shown.position(|index| self.entries[*index].id == id) {
            self.selected = index;
        }
    }

    /// The button of an action, for the menu that it opens.
    pub fn anchor_of(&self, action: &Action) -> Rect {
        let find = |action: &Action| {
            let mut hits = self.hits.iter().rev();
            hits.find(|(_, other)| other == action)
                .map(|(area, _)| *area)
        };
        // The selected entry has no buttons while the mouse is on another one.
        let place = |id: i64| {
            let slip = find(&Action::Paste(id))?;
            Some(rect(slip.right() - 86.5, slip.bottom() - 30.0, 26.0, 28.0))
        };
        find(action)
            .or_else(|| match action {
                Action::EntryMenu(id) => place(*id),
                _ => None,
            })
            .unwrap_or(rect(
                self.frame.width - 40.0,
                self.frame.list().y,
                26.0,
                0.0,
            ))
    }

    /// Menus of entries end where the entries do, not at the button in their middle.
    pub fn up_to_margin(&self, anchor: Rect) -> Rect {
        let width = self.frame.width - MARGIN - anchor.x;
        rect(anchor.x, anchor.y, width, anchor.height)
    }

    /// `place` is what the menu is in line with, and the button from which it grows.
    fn open_entry_menu(&mut self, id: i64, place: (Rect, Rect), align: Align) {
        self.select_entry(id);
        self.open_contents(Contents::Entry(id), place, align);
    }

    fn open_menu_with_keyboard(&mut self) {
        let Some(id) = self.selected_entry().map(|entry| entry.id) else {
            return;
        };
        let button = self.anchor_of(&Action::EntryMenu(id));
        self.open_entry_menu(id, (self.up_to_margin(button), button), Align::End);
        self.menu_key(VK_DOWN);
    }

    pub fn entry_menu(&self, id: i64) -> Vec<MenuItem> {
        let Some(entry) = self.entry(id) else {
            return vec![MenuItem::title(LOST)];
        };
        // What has a button of its own is not in the menu.
        let paste = MenuItem::new("粘贴", Action::Paste(id));
        let mut items = vec![paste.icon(Icon::Paste).hint("Enter")];
        if entry.rich || has_files(entry) {
            let label = if entry.rich {
                "粘贴为纯文本"
            } else {
                "粘贴路径"
            };
            let plain = MenuItem::new(label, Action::PastePlain(id));
            items.push(plain.icon(Icon::PlainText).hint("Shift+Enter"));
        }
        if entry.kind == Kind::Link {
            let open = MenuItem::new("打开链接", Action::OpenLink(id));
            items.push(open.icon(Icon::Open));
        }
        if has_files(entry) {
            let show = MenuItem::new("打开所在位置", Action::ShowInFolder(id));
            items.push(show.icon(Icon::Folder));
        }
        // In the preview it can be the menu of one that is chosen already.
        if self.mark_of(id).is_none() {
            let mark = MenuItem::new("多选", Action::Mark(id));
            items.push(mark.icon(Icon::Check).hint("Ctrl+单击"));
        }
        if self.is_narrowed() {
            let locate = MenuItem::new("查看前后的条目", Action::Locate(id));
            items.push(locate.icon(Icon::Search).hint("Ctrl+G"));
        }
        let source = self.entry(id).and_then(|entry| entry.source);
        if let Some(source) = source.filter(|source| self.filter != Filter::Source(*source)) {
            let label = format!("只看 {}", self.source_name(source));
            items.push(MenuItem::new(&label, Action::OnlySource(source)).icon(Icon::Preview));
        }
        items.push(MenuItem::separator());
        let tags = MenuItem::new("标签…", Action::TagsMenu(id));
        items.push(tags.icon(Icon::Tag).hint("Ctrl+T"));
        if !self.groups.is_empty() {
            items.push(MenuItem::title("加入分组"));
        }
        for group in &self.groups {
            let member = entry.groups.contains(&group.id);
            let action = Action::ToggleMember(group.id, id);
            items.push(MenuItem::new(&group.name, action).switch(member));
        }
        let new = MenuItem::new("加入新分组…", Action::NewGroup(Some(id)));
        items.push(new.icon(Icon::Add));
        items
    }

    /// All groups and tags, and what can be done with the group that is shown.
    pub fn groups_menu(&self) -> Vec<MenuItem> {
        let mut items = Vec::new();
        if !self.groups.is_empty() && !self.tags.is_empty() {
            items.push(MenuItem::title("分组"));
        }
        for group in &self.groups {
            let chosen = self.filter == Filter::Group(group.id);
            let count = self
                .entries
                .iter()
                .filter(|entry| entry.groups.contains(&group.id))
                .count();
            let action = Action::Show(Filter::Group(group.id));
            let icon = if chosen { Icon::Check } else { Icon::Folder };
            let item = MenuItem::new(&group.name, action).icon(icon).chosen(chosen);
            items.push(item.hint(count.to_string()));
        }
        if !items.is_empty() {
            items.push(MenuItem::separator());
        }
        let new = MenuItem::new("新建分组…", Action::NewGroup(None));
        items.push(new.icon(Icon::Add));
        if let Filter::Group(group) = self.filter {
            let rename = MenuItem::new("重命名当前分组…", Action::RenameGroup(group));
            items.push(rename.icon(Icon::Change));
            let delete = MenuItem::new("删除当前分组…", Action::DeleteGroup(group));
            items.push(delete.icon(Icon::Delete).danger());
        }
        if !self.tags.is_empty() {
            items.push(MenuItem::separator());
            items.push(MenuItem::title("标签"));
        }
        for tag in &self.tags {
            let chosen = self.filter == Filter::Tag(tag.id);
            let tagged = self.entries.iter();
            let count = tagged.filter(|entry| entry.tags.contains(&tag.id)).count();
            let icon = if chosen { Icon::Check } else { Icon::Tag };
            let item = MenuItem::new(&tag.name, Action::Show(Filter::Tag(tag.id)));
            let item = item.icon(icon).chosen(chosen).hint(count.to_string());
            let more = Action::TagMenu(tag.id, None);
            let item = item.more(more);
            // The check is as blue as that of a group.
            items.push(if chosen {
                item
            } else {
                item.tint(self.theme.tag(tag.hue).dot)
            });
        }
        items
    }

    fn open_groups_menu(&mut self) {
        // It begins above the entries, so that the edge of the first one is not left beside it.
        let tab = self.anchor_of(&Action::GroupsMenu);
        let anchor = rect(tab.x, tab.y, tab.width, tab.height - 6.0);
        // It can be clicked a little above and below itself as well.
        let row = self.frame.tabs();
        let button = rect(tab.x, row.y, tab.width, row.height);
        self.open_contents(Contents::Groups, (anchor, button), Align::End);
    }

    pub fn open_dialog(&mut self, dialog: Dialog) {
        let has_field = dialog.field.is_some();
        self.dialog = Some(dialog);
        self.set_focus(has_field.then_some(Focus::Dialog));
    }

    pub fn close_dialog(&mut self) {
        self.leaving_dialog = self.dialog.take().filter(|_| self.theme.glass);
        self.set_focus(self.page_focus());
    }

    fn confirm_dialog(&mut self) {
        let Some(dialog) = &self.dialog else { return };
        let name = dialog.field.as_ref().map(|field| match dialog.kind {
            DialogKind::RenameTag(_) => clean_name(&field.text()),
            _ => field.text().trim().to_owned(),
        });
        if name.as_ref().is_some_and(String::is_empty) {
            return;
        }
        let (kind, name) = (dialog.kind, name.unwrap_or_default());
        if kind == DialogKind::Backup && name.chars().count() < backup::SHORTEST_PASSWORD {
            let least = backup::SHORTEST_PASSWORD;
            return self.notify(format!("密码至少要 {least} 个字符"));
        }
        self.close_dialog();
        let result = match kind {
            DialogKind::NewGroup(None) => self.store.add_group(&name).map(|group| {
                self.filter = Filter::Group(group);
            }),
            DialogKind::NewGroup(Some(entry)) => self.store.together(|| {
                // It may have been cleaned up while the name was typed.
                if !self.store.has_entry(entry)? {
                    return Err(LOST.into());
                }
                let group = self.store.add_group(&name)?;
                self.store.set_member(group, entry, true)
            }),
            DialogKind::NewGroupOfMarked => self.store.together(|| {
                let group = self.store.add_group(&name)?;
                let mut marked = self.marked.iter();
                marked.try_for_each(|id| match self.store.has_entry(*id)? {
                    true => self.store.set_member(group, *id, true),
                    false => Ok(()),
                })
            }),
            DialogKind::RenameGroup(group) => self.store.rename_group(group, &name),
            DialogKind::DeleteGroup(group) => {
                if self.filter == Filter::Group(group) {
                    self.filter = Filter::All;
                }
                self.store.delete_group(group)
            }
            DialogKind::RenameTag(tag) => self.store.rename_tag(tag, &name),
            DialogKind::DeleteTag(tag) => {
                if self.filter == Filter::Tag(tag) {
                    self.filter = Filter::All;
                }
                self.store.delete_tag(tag)
            }
            DialogKind::ClearHistory => {
                self.forget_site_icons();
                self.store.clear()
            }
            DialogKind::Backup => return self.back_up(name),
            DialogKind::Restore => return self.open_backup(name),
            DialogKind::RestartExplorer(take) => return self.switch_win_v(take),
            DialogKind::DiscardChanges(close) => return self.discard_changes(close),
        };
        let result = result.and_then(|()| self.load());
        self.report(result);
    }

    fn take_loaded(&mut self) {
        while let Some(loaded) = self.loader.next() {
            self.take(loaded);
        }
    }

    fn take(&mut self, loaded: Loaded) {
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
            Loaded::SiteIcon(site, file) => {
                self.loaded_site_icons.extend(file.map(|file| (site, file)));
                if self.view == View::Settings {
                    self.count_site_icons();
                }
            }
            Loaded::FileIcon(ticket, path, pixels) => {
                self.loaded_icons.push((ticket, path, pixels));
            }
            Loaded::Picture(ticket, pixels) => {
                self.loaded_pictures
                    .extend(pixels.map(|pixels| (ticket, pixels)));
            }
            Loaded::PictureFile(ticket, id, picture) => {
                self.read_pictures.push((ticket, id, picture));
            }
            Loaded::Text(ticket, text) => {
                let result = match &mut self.preview {
                    Some(preview) => preview.text_loaded(ticket, text),
                    None => Ok(()),
                };
                self.report(result);
            }
            Loaded::Figure(ticket, found) => {
                if let Some(preview) = &mut self.preview {
                    preview.figure_found(ticket, found);
                }
            }
            Loaded::View(ticket, view) => {
                if let Some(preview) = &mut self.preview {
                    preview.picture_loaded(ticket, view);
                }
            }
            Loaded::Open(ticket, picture) => self.picture_opened(ticket, picture),
            Loaded::Saved(ticket, picture) => self.picture_saved(ticket, picture),
            Loaded::MissingFiles(ticket, id, missing) => {
                if self.requested.get(&id) == Some(&ticket) {
                    let was_missing = self.missing.insert(id, missing).unwrap_or(false);
                    // The preview has looked for more than one file itself.
                    let is_single = self.entry(id).is_some_and(|entry| entry.length == 1);
                    if is_single && was_missing != missing {
                        self.refresh_preview(id);
                    }
                }
            }
            Loaded::Files(ticket, files) => {
                if let Some(preview) = &mut self.preview {
                    preview.files_loaded(ticket, files);
                }
            }
            Loaded::Task(Done::ExplorerRestarted(result)) => self.explorer_restarted(result),
            Loaded::Task(Done::AdminMode(enabled, result)) => {
                self.admin_mode_changed(enabled, result)
            }
            Loaded::Task(Done::BackedUp(file, result)) => self.backed_up(&file, result),
            Loaded::Task(Done::BackupOpened(file, backup)) => self.backup_opened(file, backup),
            Loaded::Task(Done::Restored(result)) => self.restored(result),
            Loaded::Task(Done::Gathered(ticket, content)) => self.drop_elsewhere(ticket, content),
        }
    }

    /// Gives entries the pictures that have been read from their files.
    pub fn take_pictures(&mut self) {
        // That can make two entries one. If one of them was deleted and may still come back, the
        // other one would be lost with it.
        if self.deleted.is_empty() {
            for (ticket, id, picture) in std::mem::take(&mut self.read_pictures) {
                if self.examined.get(&id) == Some(&ticket) {
                    self.take_picture(id, picture);
                    self.dirty = true;
                }
            }
        }
    }

    /// The window to paste into. `None` if the user has closed or hidden all that are known.
    fn target(&self, is_shown: impl Fn(HWND) -> bool) -> Option<HWND> {
        let first = self.arguments.target();
        if !self.is_pinned && self.went_to.is_empty() {
            return Some(first);
        }
        let mut windows = self.went_to.iter().rev().copied().chain([first]);
        windows.find(|window| is_shown(*window))
    }

    /// An entry became one with another. What the user does with it goes on with that one.
    fn follow(&mut self, gone: i64, kept: i64) {
        self.forget(gone);
        // Both can be chosen, but it is only one entry now.
        if self.marked.contains(&kept) {
            self.marked.retain(|id| *id != gone);
        }
        let marked = self.marked.iter_mut().find(|id| **id == gone);
        let selected = self
            .shown
            .get(self.selected)
            .map(|index| &mut self.entries[*index].id);
        let editor = self.editor.as_mut().map(|editor| &mut editor.entry);
        let preview = self.preview.as_mut().map(|preview| &mut preview.entry);
        let opening = self.opening.as_mut().map(|opening| &mut opening.entry);
        let new_group = match self.dialog.as_mut().map(|dialog| &mut dialog.kind) {
            Some(DialogKind::NewGroup(Some(id))) => Some(id),
            _ => None,
        };
        for id in [marked, selected, editor, preview, opening, new_group]
            .into_iter()
            .flatten()
        {
            if *id == gone {
                *id = kept;
            }
        }
        let menu = self.menu.as_ref();
        if menu.is_some_and(|menu| menu.owner == Some(gone)) {
            self.close_menu();
        }
    }

    fn take_picture(&mut self, id: i64, picture: PictureFile) {
        self.examined.remove(&id);
        // The user may have changed or deleted it meanwhile.
        let entry = self.entry(id).filter(|entry| entry.kind == Kind::Files);
        let Some(copy) = entry.map(|entry| (id, entry.time)) else {
            return;
        };
        let was_read = !matches!(picture, PictureFile::Unreadable);
        let is_previewed = self.is_previewed(id);
        let result = match picture {
            PictureFile::Entry(entry) => {
                let limit = self.settings.limit();
                self.store.complete(copy, &entry, limit).map(|kept| {
                    if let Some(kept) = kept.filter(|kept| *kept != id) {
                        self.follow(id, kept);
                    }
                })
            }
            PictureFile::Thumbnail(size, file) => self.store.set_thumbnail(copy, size, &file),
            PictureFile::Unreadable => Err("".into()),
        };
        if was_read {
            self.forget(id);
        } else {
            // That says nothing new about whether the file is there.
            self.forget_look(id);
        }
        // The first visible entry stays in place while others get higher.
        self.anchor_scroll();
        if result.and_then(|()| self.load()).is_err() {
            self.unreadable.insert(id);
        }
        // It may be another entry now.
        let open = self.preview.as_ref().filter(|_| is_previewed);
        if let Some(id) = open.map(|open| open.entry) {
            self.refresh_preview(id);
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

    /// The icon of the site that a link leads to, if there is one that is known by now.
    pub fn site_icon(&mut self, canvas: &Canvas, link: &str) -> Option<Emblem> {
        for (site, file) in std::mem::take(&mut self.loaded_site_icons) {
            self.site_icons
                .insert(site, Emblem::new(canvas, &file).ok());
        }
        if !self.settings.site_icons {
            return None;
        }
        let site = sites::site_of(link)?;
        if let Some(icon) = self.site_icons.get(&site) {
            return icon.clone();
        }
        let known = self.store.site_icon(&site).ok().flatten();
        if known.as_ref().is_none_or(|known| known.due <= now_ms()) {
            self.loader.request(Request::SiteIcon {
                site: site.clone(),
                link: link.to_owned(),
                most: self.settings.max_icon_bytes,
                order: self.site_interest.order(),
            });
        }
        let file = known.and_then(|known| known.file);
        let icon = file.and_then(|file| Emblem::new(canvas, &file).ok());
        self.site_icons.insert(site, icon.clone());
        icon
    }

    /// Those that are still needed are loaded again. No site is asked any more for others.
    pub fn forget_site_icons(&mut self) {
        self.site_interest.end();
        self.site_icons.clear();
        self.loaded_site_icons.clear();
    }

    pub fn file_icon(&mut self, canvas: &Canvas, path: &std::path::Path) -> Option<Bitmap> {
        for (ticket, path, pixels) in std::mem::take(&mut self.loaded_icons) {
            if let Some((awaited, icon)) = self.file_icons.get_mut(&path)
                && *awaited == ticket
            {
                *icon = pixels.and_then(|pixels| canvas.create_bitmap(&pixels).ok());
            }
        }
        if let Some((_, icon)) = self.file_icons.get(path) {
            return icon.clone();
        }
        let ticket = self.ticket();
        self.loader
            .request(Request::FileIcon(ticket, path.to_owned()));
        self.file_icons.insert(path.to_owned(), (ticket, None));
        None
    }

    pub fn files_missing(&mut self, entry: &Entry) -> bool {
        if entry.kind != Kind::Files {
            return false;
        }
        if !self.requested.contains_key(&entry.id) {
            let ticket = self.ticket();
            self.requested.insert(entry.id, ticket);
            let files = self.files(entry);
            let request = Request::MissingFiles(ticket, entry.id, files);
            self.loader.request(request);
        }
        self.missing.get(&entry.id).copied().unwrap_or(false)
    }

    pub fn apply_appearance(&mut self) {
        self.theme = Theme::new(&self.settings);
        apply_material(self.window, &self.settings, self.theme.dark);
    }

    /// Whether the menu with all groups and tags is open.
    pub fn shows_groups(&self) -> bool {
        let menu = self.menu.as_ref();
        self.view == View::List && menu.is_some_and(|menu| menu.owner.is_none())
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

/// Whether the mouse button for clicks is held right now, whatever messages still wait.
fn is_button_held() -> bool {
    unsafe {
        let is_swapped = GetSystemMetrics(SM_SWAPBUTTON) != 0;
        let button = if is_swapped { VK_RBUTTON } else { VK_LBUTTON };
        GetAsyncKeyState(button.0 as i32) < 0
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::clipboard::picture_from_pixels;
    use crate::settings::Material;
    use crate::ui::canvas::Tools;
    use crate::ui::options::{Page, Recording};
    use crate::ui::{create_window, html};
    use crate::win::{test_dir, with_private_clipboard};
    use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, GWL_STYLE, GWLP_WNDPROC, GetWindowLongW,
        RegisterClassW, SWP_NOACTIVATE, SWP_NOZORDER, SetWindowLongPtrW, SetWindowPos,
        WINDOW_EX_STYLE, WINDOW_STYLE, WM_SHOWWINDOW, WM_WINDOWPOSCHANGING, WNDCLASSW, WS_VISIBLE,
    };

    /// A panel that shows a history with one picture. Its window never has the focus.
    fn app(name: &str, window: HWND, trace: Option<String>) -> App {
        win::initialize_com();
        let mut store = Store::open(&test_dir(name)).unwrap();
        let settings = Settings {
            welcomed: true,
            material: Material::Mica,
            ..Default::default()
        };
        let pixels = Pixels {
            width: 3,
            height: 2,
            data: vec![255; 24],
        };
        let entry = picture_from_pixels(pixels, store.key()).unwrap();
        store.add(&entry, None, 1, settings.limit()).unwrap();
        let arguments = Arguments {
            trace,
            ..Default::default()
        };
        App::new(arguments, window, (380, 560), 1.0, store, settings).unwrap()
    }

    /// One that stays open next to other windows.
    pub fn plain_app(name: &str, window: HWND) -> App {
        app(name, window, Some("NUL".to_owned()))
    }

    pub fn fluent_app(name: &str, window: HWND) -> App {
        let mut app = plain_app(name, window);
        app.settings.material = Material::Fluent;
        app.theme = Theme::new(&app.settings);
        app
    }

    pub fn glass_app(name: &str, window: HWND) -> App {
        let mut app = plain_app(name, window);
        app.settings.material = Material::Glass;
        app.theme = Theme::new(&app.settings);
        app
    }

    /// One on a window that is never shown.
    pub fn hidden_canvas() -> Canvas {
        let area = RECT {
            right: 380,
            bottom: 560,
            ..Default::default()
        };
        let window = create_window(area).unwrap();
        let tools = Tools::new(|| Some((380, 560))).unwrap();
        Canvas::new(tools, window, 1.0).unwrap()
    }

    pub fn add_text(app: &mut App, text: &str, time: i64) -> i64 {
        let content = Content {
            text: Some(text.to_owned()),
            ..Default::default()
        };
        let entry = content.into_entry(app.store.key()).unwrap().unwrap();
        let limit = app.settings.limit();
        let id = app.store.add(&entry, None, time, limit).unwrap().unwrap();
        app.load().unwrap();
        id
    }

    #[test]
    fn a_site_is_asked_once_and_only_if_links_have_icons() {
        with_private_clipboard(|window| {
            let mut app = plain_app("app-site-icons", window);
            let mut canvas = hidden_canvas();
            for (index, link) in [
                "https://one.example/a",
                "http://ONE.example/b",
                "http://nas/",
            ]
            .iter()
            .enumerate()
            {
                add_text(&mut app, link, 2 + index as i64);
            }
            app.settings.site_icons = false;
            app.draw(&mut canvas).unwrap();
            assert!(app.site_icons.is_empty());

            app.settings.site_icons = true;
            app.draw(&mut canvas).unwrap();
            let sites: Vec<_> = app.site_icons.keys().collect();
            assert_eq!(sites, ["one.example"]);
            let known = |app: &App| app.store.site_icon("one.example").unwrap();
            let start = Instant::now();
            while known(&app).is_none() {
                assert!(start.elapsed().as_secs() < 10);
                std::thread::sleep(Duration::from_millis(5));
            }
            // The next panel does not ask again.
            let icon = known(&app).unwrap();
            assert!(icon.file.is_none() && icon.due > now_ms());

            // An icon that arrives is drawn, and one in the history at once.
            let pixels = Pixels {
                width: 32,
                height: 32,
                data: [0, 0, 0, 255].repeat(32 * 32),
            };
            let file = image::encode_png(&pixels).unwrap();
            app.take(Loaded::SiteIcon("one.example".into(), Some(file.clone())));
            let icon = app.site_icon(&canvas, "https://one.example").unwrap();
            assert_eq!(icon.light, None);
            app.forget_site_icons();
            let due = i64::MAX;
            let kept = crate::store::SiteIcon {
                file: Some(file),
                due,
            };
            app.store
                .set_site_icon("one.example", &kept, 1 << 20)
                .unwrap();
            assert!(app.site_icon(&canvas, "https://one.example").is_some());
            app.perform(Action::OpenSettings);
            app.perform(Action::Option(Choice::ClearSiteIcons));
            assert!(app.site_icons.is_empty() && known(&app).is_none());
        });
    }

    #[test]
    fn a_text_is_no_table_if_its_formatting_has_none() {
        with_private_clipboard(|window| {
            let mut app = plain_app("app-table-text", window);
            let mut canvas = hidden_canvas();
            // The last row is shorter, as merged cells make it.
            let text = "名称\t一\t二\r\n甲\t1\t2\r\n合计";
            let mut shows_table = |html: &str| {
                let content = Content {
                    text: Some(text.to_owned()),
                    html: Some(format!("Version:0.9\r\n<body>{html}</body>").into_bytes()),
                    ..Default::default()
                };
                let entry = content.into_entry(app.store.key()).unwrap().unwrap();
                let limit = app.settings.limit();
                let id = app.store.add(&entry, None, 2, limit).unwrap().unwrap();
                app.load().unwrap();
                app.perform(Action::OpenPreview(id));
                app.draw(&mut canvas).unwrap();
                app.preview.as_ref().unwrap().shown_table().is_some()
            };
            assert!(!shows_table("<p>名称 一 二</p><p>甲 1 2</p><p>合计</p>"));
            assert!(shows_table(
                "<table><tr><td>名称<td>一<td>二<tr><td>甲<td>1<td>2<tr><td colspan=3>合计</table>"
            ));
        });
    }

    #[test]
    fn a_wide_table_moves_sideways_in_the_preview() {
        with_private_clipboard(|window| {
            let mut app = plain_app("app-table", window);
            app.motion = Motion::always();
            let mut canvas = hidden_canvas();
            let row = |name: &str| (0..12).map(|at| format!("{name} {at}")).collect::<Vec<_>>();
            let text = [row("名称").join("\t"), row("内容").join("\t")].join("\r\n");
            let id = add_text(&mut app, &text, 2);
            app.perform(Action::OpenPreview(id));
            app.draw(&mut canvas).unwrap();
            let preview = |app: &App| {
                let preview = app.preview.as_ref().unwrap();
                (
                    preview.shown_table().map(|table| table.size()),
                    preview.across,
                )
            };
            assert_eq!(preview(&app), (Some((2, 12)), 0.0));
            app.handle(Event::WheelAcross(1.0));
            app.draw(&mut canvas).unwrap();
            let (_, moved) = preview(&app);
            assert!(moved > 0.0);
            // Not farther than to its end.
            app.handle(Event::WheelAcross(1000.0));
            app.draw(&mut canvas).unwrap();
            let (_, end) = preview(&app);
            assert!(end > moved && end < 5000.0);
            app.handle(Event::WheelAcross(-2000.0));
            app.draw(&mut canvas).unwrap();
            assert_eq!(preview(&app).1, 0.0);
        });
    }

    #[test]
    fn an_open_panel_keeps_its_size_when_it_becomes_glass() {
        with_private_clipboard(|window| {
            let mut app = glass_app("app-size", window);
            app.motion = Motion::always();
            let mut canvas = hidden_canvas();
            let spring = Spring::new(16.0, 0.6);
            let mut size = |app: &mut App| {
                app.motion.begin();
                app.set_stance(&mut canvas).unwrap();
                app.motion.swing("size", 0.0, 1.0, spring)
            };
            assert!(size(&mut app) < 0.97);

            app.motion = Motion::always();
            while app.openness() < 1.0 {
                app.motion.begin();
                std::thread::sleep(Duration::from_millis(5));
            }
            assert_eq!(size(&mut app), 1.0);
        });
    }

    #[test]
    fn a_message_takes_the_place_of_one_that_fades_out() {
        with_private_clipboard(|window| {
            let mut app = glass_app("app-messages", window);
            app.motion = Motion::always();
            let mut canvas = hidden_canvas();
            let mut draw = |app: &mut App| {
                app.motion.begin();
                canvas
                    .frame(Backdrop::Glass(26.0), |canvas| app.draw_toast(canvas))
                    .unwrap();
                std::thread::sleep(Duration::from_millis(5));
            };
            app.notify("A");
            draw(&mut app);
            // The first one makes the panel lean in.
            assert!(app.toast_time.is_some_and(|at| at < 1.0));
            app.toast_time = Some(5.0);
            for _ in 0..10 {
                draw(&mut app);
            }
            app.toast = None;
            draw(&mut app);
            assert!(app.toast_time.is_none() && app.last_toast.is_some());
            app.notify("B");
            draw(&mut app);
            assert!(app.toast_time.is_some_and(|at| at > 5.0));

            app.toast = None;
            for _ in 0..200 {
                draw(&mut app);
                if app.last_toast.is_none() {
                    break;
                }
            }
            app.notify("C");
            draw(&mut app);
            assert!(app.toast_time.is_some_and(|at| at < 1.0));
        });
    }

    #[test]
    fn a_dragged_tab_is_the_one_below_the_mouse() {
        with_private_clipboard(|window| {
            let mut app = glass_app("app-tabs", window);
            let canvas = hidden_canvas();
            let show = Action::Show(Filter::Favorites);
            // Two narrow tabs, and a wide one that is chosen.
            let tabs = vec![
                (rect(10.0, 60.0, 40.0, 30.0), Action::Show(Filter::Files)),
                (rect(50.0, 60.0, 40.0, 30.0), show),
                (rect(90.0, 60.0, 120.0, 30.0), Action::GroupsMenu),
            ];
            // `frame` is where the mouse is when the slip is drawn, if it is.
            let drop_at = |app: &mut App, frame: Option<f32>, x: f32| {
                app.hits = tabs.clone();
                app.tab_row = TabRow {
                    tabs: tabs.clone(),
                    chosen: 2,
                };
                app.handle(Event::MouseDown(96.0, 70.0));
                if let Some(x) = frame {
                    app.handle(Event::MouseMove(x, 70.0));
                    app.dragged_tab(&canvas);
                }
                app.handle(Event::MouseUp(x, 70.0));
            };
            // A click with a shaky hand still opens the menu.
            for frame in [None, Some(91.0)] {
                drop_at(&mut app, frame, 91.0);
                assert!(app.menu.is_some() && app.filter == Filter::All);
                app.menu = None;
            }
            // The mouse is where it is, and not where the slip was drawn last.
            for (frame, x, filter) in [
                (Some(85.0), 85.0, Filter::Favorites),
                (Some(85.0), 30.0, Filter::Files),
                (None, 85.0, Filter::Favorites),
            ] {
                app.filter = Filter::All;
                drop_at(&mut app, frame, x);
                assert!(app.menu.is_none() && app.filter == filter);
            }
        });
    }

    #[test]
    fn a_click_works_after_the_drag_of_a_tab_was_interrupted() {
        with_private_clipboard(|window| {
            let mut app = app("app-interrupted", window, Some("NUL".to_owned()));
            app.perform(Action::OpenSettings);
            app.pressed = Some(Action::Option(Choice::Page(Page::Appearance)));
            app.tab_drag = true;
            // Another program takes the mouse away.
            app.handle(Event::CaptureLost);
            assert!(app.pressed.is_none() && !app.tab_drag);

            app.hits = vec![(rect(0.0, 0.0, 40.0, 40.0), Action::Back)];
            app.handle(Event::MouseDown(20.0, 20.0));
            app.handle(Event::MouseUp(20.0, 20.0));
            app.handle(Event::CaptureLost);
            assert!(app.view == View::List);
        });
    }

    fn wait_until(app: &mut App, is_done: impl Fn(&App) -> bool) {
        let start = Instant::now();
        while !is_done(app) {
            assert!(start.elapsed() < Duration::from_secs(10));
            std::thread::sleep(Duration::from_millis(5));
            app.handle(Event::Loaded);
        }
    }

    #[test]
    fn saving_a_picture_closes_the_panel_if_the_user_went_on() {
        // With a trace, the panel stays open next to other windows.
        for (trace, closes) in [(None, true), (Some("NUL".to_owned()), false)] {
            with_private_clipboard(move |window| {
                let mut app = app("app-saving", window, trace);
                let id = app.entries[0].id;
                app.open_editor(id);
                wait_until(&mut app, |app| app.view == View::Edit);
                app.edit_command(Command::Turn);
                app.edit_command(Command::Save);
                app.handle(Event::Deactivated);
                assert!(!app.closing && app.view == View::Edit);
                wait_until(&mut app, |app| app.toast.is_some());
                assert_eq!((app.closing, app.view == View::List), (closes, !closes));
                let entry = &app.entries[0];
                assert_eq!((entry.id, entry.width, entry.height), (id, 2, 3));
            });
        }
    }

    #[test]
    fn a_pinned_panel_stays_when_the_user_goes_on() {
        with_private_clipboard(|window| {
            let mut app = app("app-pinned", window, None);
            let id = app.entries[0].id;
            app.perform(Action::PinPanel);
            app.handle(Event::Deactivated);
            app.perform(Action::Paste(id));
            assert!(!app.closing && !app.is_finished());
            // It pastes into the window that was used last.
            app.handle(Event::WentTo(window));
            assert!(app.went_to.is_empty(), "nobody works in a hidden window");

            app.perform(Action::PinPanel);
            app.handle(Event::Deactivated);
            assert!(app.closing);
        });
    }

    #[test]
    fn a_panel_that_cannot_paste_comes_back() {
        with_private_clipboard(|_| {
            let area = RECT {
                right: 380,
                bottom: 560,
                ..Default::default()
            };
            let window = create_window(area).unwrap();
            // Nothing on this desktop is visible for the system.
            let is_visible = || {
                let style = unsafe { GetWindowLongW(window, GWL_STYLE) };
                style as u32 & WS_VISIBLE.0 != 0
            };
            let mut app = app("app-paste-gone", window, None);
            let id = app.entries[0].id;
            app.hide();
            assert!(!is_visible());
            app.store.delete(&[id]).unwrap();
            app.perform(Action::Paste(id));
            assert!(is_visible() && app.toast.is_some() && !app.is_finished());
        });
    }

    type Question = Box<dyn FnOnce() -> bool>;

    thread_local! {
        /// Asked when a window gets this message, and what it said.
        static ASKED: std::cell::RefCell<Option<(u32, Question)>> = const {
            std::cell::RefCell::new(None)
        };
        static SAID: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    }

    extern "system" fn asking_proc(
        window: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        let asked = ASKED.with_borrow_mut(|asked| asked.take_if(|(at, _)| *at == message));
        if let Some((_, is_ready)) = asked {
            SAID.set(Some(is_ready()));
        }
        unsafe { DefWindowProcW(window, message, wparam, lparam) }
    }

    /// Otherwise its rim would be found out from the desktop without the panel.
    #[test]
    fn a_panel_is_not_watched_any_more_when_it_hides() {
        with_private_clipboard(|_| {
            let area = RECT {
                right: 380,
                bottom: 560,
                ..Default::default()
            };
            let window = create_window(area).unwrap();
            let mut app = glass_app("app-hide-glass", window);
            unsafe {
                let _ = ShowWindow(window, SW_SHOW);
                SetWindowLongPtrW(window, GWLP_WNDPROC, asking_proc as *const () as isize);
            }
            let watch = Watch::start(None);
            watch.show_page(|_| Ok(()));
            let is_stopped = watch.stopped();
            app.watch = Some(watch);
            app.watched = Some((area, 1.0, app.theme, 0.6, None));
            assert!(!is_stopped());
            ASKED.set(Some((WM_SHOWWINDOW, Box::new(is_stopped))));
            app.hide();
            assert_eq!(SAID.get(), Some(true));
            assert!(app.watched.is_none());
        });
    }

    /// What was drawn on it would be compared with a picture that shows something else.
    #[test]
    fn a_page_is_forgotten_before_the_screen_shows_another_one() {
        with_private_clipboard(|_| {
            let area = RECT {
                right: 380,
                bottom: 560,
                ..Default::default()
            };
            let window = create_window(area).unwrap();
            let mut app = glass_app("app-forget-page", window);
            app.paints_glass = false;
            unsafe {
                SetWindowLongPtrW(window, GWLP_WNDPROC, asking_proc as *const () as isize);
            }
            let watch = Watch::start(None);
            watch.show_page(|_| Ok(()));
            // It has nothing to follow, so it is stopped once its page is forgotten.
            let is_forgotten = watch.stopped();
            app.watch = Some(watch);
            ASKED.set(Some((WM_WINDOWPOSCHANGING, Box::new(is_forgotten))));
            app.rescale(1.0, RECT { left: 9, ..area });
            assert_eq!(SAID.get(), Some(true));

            let mut canvas = hidden_canvas();
            let mut draw = |app: &mut App| {
                app.watch.as_ref().unwrap().show_page(|_| Ok(()));
                app.draw(&mut canvas).unwrap();
                !app.watch.as_ref().unwrap().has_page()
            };
            assert!(draw(&mut app));
            let start = Instant::now();
            while draw(&mut app) {
                assert!(
                    start.elapsed() < Duration::from_secs(5),
                    "nothing changes any more"
                );
            }
            add_text(&mut app, "another", 9);
            assert!(draw(&mut app));
        });
    }

    #[test]
    fn a_panel_is_not_moved_to_where_it_is() {
        with_private_clipboard(|_| {
            let area = RECT {
                right: 380,
                bottom: 560,
                ..Default::default()
            };
            let window = create_window(area).unwrap();
            let mut app = glass_app("app-drag-again", window);
            unsafe {
                SetWindowLongPtrW(window, GWLP_WNDPROC, asking_proc as *const () as isize);
            }
            app.drag = app.window_drag_at((100.0, 5.0), Some(&Action::Move));
            // Nobody has seen it move yet, so the first time it does.
            unsafe {
                let flags = SWP_NOZORDER | SWP_NOACTIVATE;
                SetWindowPos(window, None, 50, 40, 380, 560, flags).unwrap();
            }
            for moves in [true, false] {
                SAID.set(None);
                ASKED.set(Some((WM_WINDOWPOSCHANGING, Box::new(|| true))));
                app.drag_window();
                assert_eq!((SAID.get().is_some(), app.window_area()), (moves, area));
            }
        });
    }

    #[test]
    fn a_panel_that_is_watched_again_tells_what_is_drawn_on_it() {
        with_private_clipboard(|window| {
            let mut app = glass_app("app-watched-again", window);
            let mut canvas = hidden_canvas();
            app.draw(&mut canvas).unwrap();
            let watched = Some((app.window_area(), 1.0, app.theme, 0.6, None));
            app.watch = Some(Watch::start(None));
            for _ in 0..2 {
                app.watched = watched;
                app.show_page(&mut canvas);
                let watch = app.watch.as_ref().unwrap();
                assert!(watch.has_page() && !canvas.is_unread());
                // It comes back without another frame, so there is nothing new to read.
                app.hide();
                assert!(!app.watch.as_ref().unwrap().has_page());
            }
        });
    }

    thread_local! {
        /// What a background process still has to do before it answers that a copy is complete.
        static LEFT: std::cell::RefCell<Vec<Box<dyn FnOnce()>>> = const {
            std::cell::RefCell::new(Vec::new())
        };
    }

    extern "system" fn daemon_proc(
        window: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        if message == system::READ_FORMATS {
            let next = LEFT.with_borrow_mut(Vec::pop);
            let is_missing = next.is_some();
            next.into_iter().for_each(|work| work());
            return LRESULT(is_missing as isize);
        }
        unsafe { DefWindowProcW(window, message, wparam, lparam) }
    }

    /// The window of a background process that does what is [`LEFT`].
    fn daemon() -> HWND {
        let class = WNDCLASSW {
            lpfnWndProc: Some(daemon_proc),
            lpszClassName: system::DAEMON_CLASS,
            ..Default::default()
        };
        let (name, style, more) = (class.lpszClassName, WINDOW_STYLE(0), WINDOW_EX_STYLE(0));
        let window = unsafe {
            RegisterClassW(&class);
            CreateWindowExW(more, name, None, style, 0, 0, 0, 0, None, None, None, None)
        };
        window.unwrap()
    }

    #[test]
    fn what_is_on_the_clipboard_is_inserted_after_the_background_process_has_read_it() {
        with_private_clipboard(|window| unsafe {
            let daemon = daemon();
            let mut app = app("app-insert", window, None);
            // Until then, nobody else can read it.
            let finish = || {
                let content = Content {
                    text: Some("copied".to_owned()),
                    ..Default::default()
                };
                clipboard::write(&content).unwrap();
            };
            LEFT.set(vec![Box::new(finish)]);
            app.handle(Event::Key(KeyPress {
                key: VK_V,
                repeated: false,
                shift: false,
                control: true,
                alt: false,
            }));
            assert_eq!(app.search.text(), "copied");
            DestroyWindow(daemon).unwrap();
        });
    }

    #[test]
    fn numbers_stand_for_the_entries_that_showed_them() {
        with_private_clipboard(|window| {
            let mut app = app("app-numbers", window, None);
            let mut canvas = hidden_canvas();
            let limit = app.settings.limit();
            let add = |app: &mut App, text: &str, time| {
                let content = Content {
                    text: Some(text.to_owned()),
                    ..Default::default()
                };
                let entry = content.into_entry(app.store.key()).unwrap().unwrap();
                app.store.add(&entry, None, time, limit).unwrap();
            };
            let first = |app: &mut App| {
                let number = || {
                    Event::Key(KeyPress {
                        key: VIRTUAL_KEY(0x31),
                        repeated: false,
                        shift: false,
                        control: true,
                        alt: false,
                    })
                };
                let needs_frame = app.needs_frame_for(&number());
                app.handle(number());
                let pasted = clipboard::read().ok().and_then(|content| content.text);
                (needs_frame, pasted.unwrap_or_default())
            };
            app.is_pinned = true;
            add(&mut app, "seen", 2);
            app.load().unwrap();
            app.draw(&mut canvas).unwrap();
            // Another program copies before the key is pressed.
            add(&mut app, "new", 3);
            app.handle(Event::Refresh);
            assert_eq!(app.entries[app.shown[0]].preview, "new");
            assert_eq!(first(&mut app), (false, "seen".to_owned()));
            app.draw(&mut canvas).unwrap();
            assert_eq!(first(&mut app), (false, "new".to_owned()));
            // What the user has changed has to be drawn first.
            app.handle(Event::Committed("seen".to_owned()));
            assert_eq!(first(&mut app), (true, "new".to_owned()));
            app.draw(&mut canvas).unwrap();
            assert_eq!(first(&mut app), (false, "seen".to_owned()));
        });
    }

    #[test]
    fn what_was_just_copied_is_pasted_with_its_formatting() {
        with_private_clipboard(|window| unsafe {
            let daemon = daemon();
            for is_pinned in [false, true] {
                let mut app = app("app-formats", window, None);
                app.is_pinned = is_pinned;
                let content = Content {
                    text: Some("just copied".to_owned()),
                    ..Default::default()
                };
                let entry = content.into_entry(app.store.key()).unwrap().unwrap();
                let limit = app.settings.limit();
                let id = app.store.add(&entry, None, 2, limit).unwrap().unwrap();
                app.load().unwrap();
                let directory = app.store.directory().to_owned();
                let attach = move || {
                    let mut store = Store::open(&directory).unwrap();
                    let html = (Format::Html, b"<b>1</b>".as_slice());
                    store.attach((id, &entry.fingerprint), html, limit).unwrap();
                };
                LEFT.set(vec![Box::new(attach), Box::new(|| {})]);
                app.perform(Action::Paste(id));
                assert_eq!(clipboard::read().unwrap().html.unwrap(), b"<b>1</b>");
            }
            DestroyWindow(daemon).unwrap();
        });
    }

    #[test]
    fn a_pinned_panel_beside_the_used_window_does_not_wake_up() {
        with_private_clipboard(|window| {
            let mut app = app("app-still", window, None);
            let mut canvas = hidden_canvas();
            let mut state = |app: &mut App| {
                app.draw(&mut canvas).unwrap();
                (app.timer_runs, app.caret_visible)
            };
            assert_eq!(state(&mut app), (true, true));
            app.perform(Action::PinPanel);
            assert_eq!(state(&mut app), (false, false));
            app.notify("a message");
            assert_eq!(state(&mut app), (true, false));
            app.toast.as_mut().unwrap().until = Instant::now();
            std::thread::sleep(Duration::from_millis(2));
            app.handle(Event::CaretBlink);
            assert_eq!(state(&mut app), (false, false));
            app.handle(Event::Activated);
            assert!(app.timer_runs && app.caret_visible);
        });
    }

    #[test]
    fn a_window_that_is_gone_is_replaced_by_the_one_before() {
        with_private_clipboard(|window| {
            let mut app = app("app-target", window, None);
            let [first, second, third] = [1, 2, 3].map(|window| HWND(window as *mut _));
            app.arguments.target = 1;
            // Nothing says that the user left the window where they opened the panel.
            assert_eq!(app.target(|_| false), Some(first));
            app.went_to = vec![second, third];
            for is_pinned in [false, true] {
                app.is_pinned = is_pinned;
                assert_eq!(app.target(|_| true), Some(third));
                assert_eq!(app.target(|window| window != third), Some(second));
                assert_eq!(app.target(|window| window == first), Some(first));
                assert_eq!(app.target(|_| false), None);
            }
        });
    }

    #[test]
    fn what_is_copied_again_after_it_was_deleted_stays() {
        with_private_clipboard(|window| {
            let mut app = app("app-copied-again", window, None);
            let copy = |time: i64| {
                let mut store =
                    Store::open(&std::env::temp_dir().join("xuan-test/app-copied-again")).unwrap();
                let entry = store.entries().unwrap().remove(0);
                let content = Content::load(&store, entry.id, false).unwrap().unwrap();
                let entry = content.into_entry(store.key()).unwrap().unwrap();
                let limit = Settings::default().limit();
                store.add(&entry, None, time, limit).unwrap();
            };
            let id = app.entries[0].id;
            for told in [true, false] {
                app.perform(Action::Delete(id));
                assert!(app.shown.is_empty() && app.toast.is_some());
                copy(5);
                if told {
                    app.handle(Event::Refresh);
                    assert!(app.shown.len() == 1 && app.toast.is_none());
                }
                app.delete_for_good();
                assert_eq!(app.shown.len(), 1);
            }
            app.perform(Action::Delete(id));
            app.delete_for_good();
            assert!(app.entries.is_empty());
        });
    }

    #[test]
    fn a_file_that_is_copied_again_is_looked_for_again() {
        with_private_clipboard(|window| {
            let mut app = app("app-file-again", window, None);
            let file = test_dir("app-file-again-file").join("notes.txt");
            let key = app.store.key().clone();
            let entry = || {
                let content = Content {
                    files: vec![file.clone()],
                    ..Default::default()
                };
                content.into_entry(&key).unwrap().unwrap()
            };
            let limit = app.settings.limit();
            let id = app.store.add(&entry(), None, 2, limit).unwrap().unwrap();
            app.load().unwrap();
            let is_missing = |app: &mut App| {
                let entry = app.entry(id).unwrap().clone();
                app.files_missing(&entry)
            };
            is_missing(&mut app);
            wait_until(&mut app, |app| app.missing.contains_key(&id));
            assert!(is_missing(&mut app));
            app.perform(Action::OpenPreview(id));
            app.file_icons.insert(file.clone(), (0, None));
            let late = app.requested[&id];

            std::fs::write(&file, "back").unwrap();
            // Nothing was copied, so nothing is looked for.
            app.load().unwrap();
            assert!(is_missing(&mut app));
            app.store.add(&entry(), None, 3, limit).unwrap();
            app.preview.as_mut().unwrap().scroll = 7.0;
            app.load().unwrap();
            assert!(app.file_icons.is_empty());
            let preview = app.preview.as_ref().unwrap();
            assert!(preview.scroll == 7.0 && !preview.shows_missing_files());
            app.take(Loaded::MissingFiles(late, id, true));
            assert!(!is_missing(&mut app), "nobody waits for this answer");
            wait_until(&mut app, |app| app.missing.contains_key(&id));
            assert!(!is_missing(&mut app));
        });
    }

    #[test]
    fn a_picture_file_stays_in_the_preview_when_it_is_copied_again() {
        with_private_clipboard(|window| {
            let mut app = app("app-picture-again", window, None);
            let pixels = Pixels {
                width: 2,
                height: 2,
                data: vec![255; 16],
            };
            let small = image::encode_png(&pixels).unwrap();
            let file = test_dir("app-picture-again-file").join("large.png");
            std::fs::write(&file, &small).unwrap();
            let limit = app.settings.limit();
            let copy = |app: &mut App, time| {
                let content = Content {
                    files: vec![file.clone()],
                    ..Default::default()
                };
                let entry = content.into_entry(app.store.key()).unwrap().unwrap();
                let id = app.store.add(&entry, None, time, limit).unwrap().unwrap();
                app.load().unwrap();
                assert_eq!(app.entry(id).unwrap().width, 0);
                id
            };
            // What the loader itself finds is not taken here, because the file is not large.
            let answer = |app: &mut App, ticket, id, picture| {
                app.take(Loaded::PictureFile(ticket, id, picture));
                app.take_pictures();
            };
            let read = || PictureFile::Thumbnail((2, 2), small.clone());
            let shows_picture = |app: &App| app.preview.as_ref().unwrap().shows_picture();

            let id = copy(&mut app, 2);
            app.examine(&app.entry(id).unwrap().clone());
            let first = app.examined[&id];
            answer(&mut app, first, id, read());
            app.perform(Action::OpenPreview(id));
            assert!(shows_picture(&app));

            copy(&mut app, 3);
            assert!(shows_picture(&app));
            answer(&mut app, first, id, PictureFile::Unreadable);
            assert!(shows_picture(&app) && !app.unreadable.contains(&id));
            let second = app.examined[&id];
            answer(&mut app, second, id, read());
            assert!(shows_picture(&app) && app.entry(id).unwrap().width == 2);

            copy(&mut app, 4);
            let third = app.examined[&id];
            answer(&mut app, third, id, PictureFile::Unreadable);
            assert!(!shows_picture(&app) && app.unreadable.contains(&id));

            // There is no picture that could stay, and the file is asked for nevertheless.
            app.missing.insert(id, true);
            app.refresh_preview(id);
            assert!(app.preview.as_ref().unwrap().shows_missing_files());
            copy(&mut app, 5);
            assert!(!app.preview.as_ref().unwrap().shows_missing_files());
            let fourth = app.examined[&id];
            answer(&mut app, fourth, id, read());
            assert!(shows_picture(&app));

            // Copied while something else is shown, which it comes back from.
            app.view = View::Edit;
            copy(&mut app, 6);
            assert!(app.examined.is_empty());
            app.perform(Action::OpenPreview(id));
            let fifth = app.examined[&id];

            // Copied once more, but the panel was not told yet.
            let entry = app.store.entries().unwrap().remove(0);
            let content = Content::load(&app.store, entry.id, false).unwrap().unwrap();
            let again = content.into_entry(app.store.key()).unwrap().unwrap();
            app.store.add(&again, None, 7, limit).unwrap();
            answer(&mut app, fifth, id, read());
            assert_eq!(app.entry(id).unwrap().width, 0);
            let sixth = app.examined[&id];
            assert_ne!(sixth, fifth);

            // The same while there is a picture, which stays.
            answer(&mut app, sixth, id, read());
            assert!(shows_picture(&app));
            copy(&mut app, 8);
            let seventh = app.examined[&id];
            app.store.add(&again, None, 9, limit).unwrap();
            answer(&mut app, seventh, id, read());
            assert_eq!(app.entry(id).unwrap().width, 0);
            assert!(shows_picture(&app) && app.examined[&id] != seventh);
        });
    }

    #[test]
    fn a_picture_stays_sharp_until_its_file_was_read_again() {
        with_private_clipboard(|window| {
            let mut app = app("app-sharp", window, None);
            let mut canvas = hidden_canvas();
            let picture = |length: u32| {
                let data = vec![255; (length * length * 4) as usize];
                let (width, height) = (length, length);
                image::encode_png(&Pixels {
                    width,
                    height,
                    data,
                })
                .unwrap()
            };
            let file = test_dir("app-sharp-file").join("large.png");
            std::fs::write(&file, picture(200)).unwrap();
            let content = Content {
                files: vec![file.clone()],
                ..Default::default()
            };
            let entry = content.into_entry(app.store.key()).unwrap().unwrap();
            let limit = app.settings.limit();
            let id = app.store.add(&entry, None, 2, limit).unwrap().unwrap();
            app.load().unwrap();
            let shown = |app: &App| app.preview.as_ref().and_then(Preview::shown_picture);
            let answer = |app: &mut App, small: Vec<u8>| {
                let ticket = app.examined[&id];
                let small = PictureFile::Thumbnail((200, 200), small);
                // The real answer finds that nobody waits for it.
                app.take(Loaded::PictureFile(ticket, id, small));
                app.take_pictures();
            };
            app.perform(Action::OpenPreview(id));
            answer(&mut app, picture(20));
            app.draw(&mut canvas).unwrap();
            assert_eq!(shown(&app), Some((20, false)));
            let mut read = |app: &mut App| {
                let start = Instant::now();
                while shown(app) != Some((200, false)) {
                    assert!(start.elapsed() < Duration::from_secs(10));
                    std::thread::sleep(Duration::from_millis(5));
                    app.handle(Event::Loaded);
                    app.draw(&mut canvas).unwrap();
                }
            };
            read(&mut app);

            app.store.add(&entry, None, 3, limit).unwrap();
            app.load().unwrap();
            assert_eq!(shown(&app), Some((200, false)));
            answer(&mut app, picture(20));
            assert_eq!(shown(&app), Some((200, true)));
            read(&mut app);

            // Another picture of the same size is not what was there.
            app.store.add(&entry, None, 4, limit).unwrap();
            app.load().unwrap();
            answer(&mut app, picture(30));
            assert_eq!(shown(&app), None);
        });
    }

    #[test]
    fn a_key_acts_on_the_first_entry_that_is_found() {
        with_private_clipboard(|window| {
            let mut app = app("app-first-found", window, None);
            let limit = app.settings.limit();
            let mut add = |text: String, time| {
                let content = Content {
                    text: Some(text),
                    ..Default::default()
                };
                let entry = content.into_entry(app.store.key()).unwrap().unwrap();
                app.store.add(&entry, None, time, limit).unwrap().unwrap()
            };
            let short = add("needle".to_owned(), 2);
            let long = add("一行文字\n".repeat(400_000) + "needle", 3);
            app.load().unwrap();
            let press = |app: &mut App, key| {
                app.handle(Event::Key(KeyPress {
                    key,
                    repeated: false,
                    shift: false,
                    control: false,
                    alt: false,
                }));
            };
            let previewed = |app: &App| app.preview.as_ref().map(|preview| preview.entry);
            // The other one is there at once, but the long one is newer.
            app.handle(Event::Committed("needle".to_owned()));
            let first = app.selected_entry().unwrap().id;
            assert_eq!(first == short, app.awaited.is_some());
            press(&mut app, VK_TAB);
            assert_eq!(previewed(&app), Some(long));
        });
    }

    #[test]
    fn keys_for_something_else_do_not_wait_for_the_first_entry() {
        with_private_clipboard(|window| {
            let press = |app: &mut App, key, control| {
                app.handle(Event::Key(KeyPress {
                    key,
                    repeated: false,
                    shift: false,
                    control,
                    alt: false,
                }));
            };
            for deletes in [false, true] {
                let mut app = app("app-not-first", window, None);
                let limit = app.settings.limit();
                let mut add = |text: String, time| {
                    let content = Content {
                        text: Some(text),
                        ..Default::default()
                    };
                    let entry = content.into_entry(app.store.key()).unwrap().unwrap();
                    app.store.add(&entry, None, time, limit).unwrap().unwrap()
                };
                for time in 2..5 {
                    add(format!("needle {time}"), time);
                }
                let long = add("一行文字\n".repeat(200) + "needle", 5);
                app.load().unwrap();
                // Nobody can read the long text for a while.
                let archive = app.loader.archive.clone();
                let (stopped, is_stopped) = std::sync::mpsc::channel();
                let holder = std::thread::spawn(move || {
                    let _directory = archive.stop();
                    stopped.send(()).unwrap();
                    std::thread::sleep(Duration::from_millis(400));
                });
                is_stopped.recv().unwrap();
                app.handle(Event::Committed("needle".to_owned()));
                assert!(app.awaited.is_some());
                if deletes {
                    press(&mut app, VK_HOME, false);
                    press(&mut app, VK_DELETE, false);
                    assert_eq!(app.search.text(), "eedle");
                    assert!(!app.found.contains_key(&long));
                } else {
                    let second = app.entries[app.shown[1]].preview.clone();
                    app.draw(&mut hidden_canvas()).unwrap();
                    press(&mut app, VIRTUAL_KEY(0x32), true);
                    assert_eq!(clipboard::read().unwrap().text, Some(second));
                }
                holder.join().unwrap();
            }
        });
    }

    #[test]
    fn the_preview_shows_the_beginning_of_a_long_text_until_it_was_read() {
        with_private_clipboard(|window| {
            let mut app = app("app-long-text", window, None);
            let content = Content {
                text: Some("一行文字\r\n".repeat(150_000)),
                ..Default::default()
            };
            let entry = content.into_entry(app.store.key()).unwrap().unwrap();
            let limit = app.settings.limit();
            let id = app.store.add(&entry, None, 2, limit).unwrap().unwrap();
            app.load().unwrap();
            let shown = |app: &App| {
                let text = app.preview.as_ref().unwrap().shown_text();
                assert!(text.starts_with("一行文字\r\n"));
                text.chars().count()
            };
            app.perform(Action::OpenPreview(id));
            assert!(shown(&app) < 1000);
            wait_until(&mut app, |app| shown(app) == html::MAX_LENGTH);

            // It does not become shorter when it is copied again.
            app.store.add(&entry, None, 3, limit).unwrap();
            app.load().unwrap();
            assert_eq!(shown(&app), html::MAX_LENGTH);
            // The answer for another entry is not shown.
            app.perform(Action::OpenPreview(id));
            app.perform(Action::Back);
            let other = app.entries.iter().find(|entry| entry.id != id).unwrap().id;
            app.perform(Action::OpenPreview(other));
            for _ in 0..20 {
                std::thread::sleep(Duration::from_millis(5));
                app.handle(Event::Loaded);
            }
            assert!(app.preview.as_ref().unwrap().shows_picture());
        });
    }

    #[test]
    fn the_preview_shows_the_pictures_of_a_text() {
        // Much formatting is read by the loader.
        for formatting in [0, 200_000] {
            shows_pictures_of_a_text(formatting);
        }
    }

    fn shows_pictures_of_a_text(formatting: usize) {
        with_private_clipboard(move |window| {
            let mut app = app("app-figures", window, None);
            let mut canvas = hidden_canvas();
            let picture = |width: u32, height: u32| {
                let data = vec![200; (width * height * 4) as usize];
                image::encode_png(&Pixels {
                    width,
                    height,
                    data,
                })
                .unwrap()
            };
            let hex = |file: Vec<u8>| -> String {
                file.iter().map(|byte| format!("{byte:02x}")).collect()
            };
            let file = test_dir("app-figures-files").join("Temp").join("a.png");
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(&file, picture(90, 90)).unwrap();
            // The first two are in the other format as well. That of the first one counts, because
            // its file may be from another copy. The third one cannot be found.
            let html = format!(
                "<!-- {} --><p>first</p><img src=\"file:///{}\"><p>second</p><img \
                src=\"file:///C:/gone/Temp/b.png\" width=100 height=50><p>third</p><img \
                src=\"https://a.example/c.png\">",
                " ".repeat(formatting),
                file.display().to_string().replace('\\', "/"),
            );
            let key = app.store.key().clone();
            let copy = |first: Vec<u8>| {
                let pictures = [first, picture(200, 100)];
                let pictures = pictures.map(|file| format!("{{\\pict\\pngblip {}}}", hex(file)));
                let content = Content {
                    text: Some("first\r\nsecond\r\nthird".to_owned()),
                    html: Some(html.clone().into_bytes()),
                    rtf: Some(format!("{{\\rtf1 {}{{\\pict 0}}}}", pictures.concat()).into_bytes()),
                    ..Default::default()
                };
                content.into_entry(&key).unwrap().unwrap()
            };
            let entry = copy(picture(600, 300));
            let limit = app.settings.limit();
            let id = app.store.add(&entry, None, 2, limit).unwrap().unwrap();
            app.load().unwrap();
            app.perform(Action::OpenPreview(id));
            let shown = |app: &App| app.preview.as_ref().unwrap().shown_plates();
            let mut wait = |app: &mut App, expected: &[bool]| {
                let start = Instant::now();
                loop {
                    app.draw(&mut canvas).unwrap();
                    let seen: Vec<_> = shown(app).iter().map(|(_, is_seen)| *is_seen).collect();
                    if seen == expected {
                        return;
                    }
                    assert!(start.elapsed() < Duration::from_secs(10), "{seen:?}");
                    std::thread::sleep(Duration::from_millis(5));
                    app.handle(Event::Loaded);
                }
            };
            wait(&mut app, &[true, true, false]);
            let sizes: Vec<_> = shown(&app).iter().map(|(size, _)| *size).collect();
            let width = sizes[0][0];
            assert!(width > 200.0 && sizes[0] == [width, (width / 2.0).round()]);
            assert_eq!(sizes[1], [100.0, 50.0]);

            // They stay when something else is copied, but not when it is this text again.
            add_text(&mut app, "other", 3);
            assert!(shown(&app)[0].1 && shown(&app)[1].1);
            let entry = copy(picture(600, 600));
            app.store.add(&entry, None, 4, limit).unwrap();
            app.load().unwrap();
            // The old ones may stay until the new text was read.
            wait_until(&mut app, |app| !shown(app)[0].1);
            wait(&mut app, &[true, true, false]);
            assert_eq!(shown(&app)[0].0, [width, width]);
        });
    }

    #[test]
    fn a_line_with_a_picture_stays_in_place_when_it_is_copied_again() {
        with_private_clipboard(|window| {
            let mut app = app("app-short-figures", window, None);
            let mut canvas = hidden_canvas();
            let html = format!(
                "<!-- {} -->{}<img src=https://a.example/1>",
                " ".repeat(200_000),
                "<p>line</p>".repeat(100)
            );
            let mut copy = |app: &mut App, time| {
                let content = Content {
                    text: Some("line".to_owned()),
                    html: Some(html.clone().into_bytes()),
                    ..Default::default()
                };
                let entry = content.into_entry(app.store.key()).unwrap().unwrap();
                let limit = app.settings.limit();
                let id = app.store.add(&entry, None, time, limit).unwrap().unwrap();
                app.load().unwrap();
                if app.view == View::List {
                    app.perform(Action::OpenPreview(id));
                }
                for _ in 0..40 {
                    app.draw(&mut canvas).unwrap();
                    std::thread::sleep(Duration::from_millis(5));
                    app.handle(Event::Loaded);
                }
                assert_eq!(app.preview.as_ref().unwrap().shown_plates().len(), 1);
            };
            copy(&mut app, 2);
            app.set_scroll(100.0);
            let before = app.current_scroll();
            assert_eq!(before, 100.0);
            copy(&mut app, 3);
            assert_eq!(app.current_scroll(), before);
        });
    }

    /// A text with a picture that is only in its other format, which can come later.
    fn illustrated(name: &str, (width, height): (u32, u32)) -> (Content, Vec<u8>) {
        let picture = image::encode_png(&Pixels {
            width,
            height,
            data: vec![200; (width * height * 4) as usize],
        });
        let picture: String = (picture.unwrap().iter())
            .map(|byte| format!("{byte:02x}"))
            .collect();
        let page = "<p>text</p><img src=\"file:///C:/gone/Temp/a.png\">";
        let content = Content {
            text: Some(name.to_owned()),
            html: Some(
                page.repeat(2)
                    .replacen("</p><img", "</p><p>and</p><img", 1)
                    .into_bytes(),
            ),
            ..Default::default()
        };
        let pictures = format!("{{\\pict\\pngblip {picture}}}").repeat(2);
        (content, format!("{{\\rtf1 {pictures}}}").into_bytes())
    }

    #[test]
    fn pictures_appear_when_the_format_with_them_comes_later() {
        with_private_clipboard(|window| {
            let mut app = app("app-late-figures", window, None);
            let mut canvas = hidden_canvas();
            let mut copy = |app: &mut App, size, time| {
                let (content, rtf) = illustrated("late", size);
                let mut entry = content.into_entry(app.store.key()).unwrap().unwrap();
                // The history keeps that of the last copy until then.
                entry.later = vec![Format::Rtf];
                let limit = app.settings.limit();
                let id = app.store.add(&entry, None, time, limit).unwrap().unwrap();
                app.load().unwrap();
                if app.view == View::List {
                    app.perform(Action::OpenPreview(id));
                }
                for _ in 0..20 {
                    app.draw(&mut canvas).unwrap();
                    std::thread::sleep(Duration::from_millis(5));
                    app.handle(Event::Loaded);
                }
                let limit = app.settings.limit();
                let place = (id, &entry.fingerprint);
                app.store.attach(place, (Format::Rtf, &rtf), limit).unwrap();
                app.load().unwrap();
                let start = Instant::now();
                let height = size.1 as f32;
                while app.preview.as_ref().unwrap().shown_plates()[0].0[1] != height {
                    assert!(start.elapsed() < Duration::from_secs(10), "{size:?}");
                    app.draw(&mut canvas).unwrap();
                    std::thread::sleep(Duration::from_millis(5));
                    app.handle(Event::Loaded);
                }
            };
            copy(&mut app, (300, 200), 2);
            // The same text once more with another picture.
            copy(&mut app, (120, 160), 3);
        });
    }

    #[test]
    fn pictures_are_not_loaded_any_more_after_the_preview_was_left() {
        with_private_clipboard(|window| {
            for leave in [Action::Back, Action::OpenSettings, Action::Delete(0)] {
                let mut app = app("app-left-figures", window, None);
                let mut canvas = hidden_canvas();
                let id = add_text(&mut app, "![a](https://a.example/1)", 2);
                app.perform(Action::OpenPreview(id));
                app.draw(&mut canvas).unwrap();
                let order = app.preview.as_ref().unwrap().order();
                assert!(order.is_wanted());
                app.perform(match leave {
                    Action::Delete(_) => Action::Delete(id),
                    other => other,
                });
                app.draw(&mut canvas).unwrap();
                assert!(!order.is_wanted() && app.preview.is_none());
            }
        });
    }

    #[test]
    fn a_dragged_scrollbar_stays_below_the_mouse_when_pictures_arrive() {
        with_private_clipboard(|window| {
            let mut app = app("app-dragged-figures", window, None);
            let mut canvas = hidden_canvas();
            let pages = "<p>text</p>".repeat(60) + "<img src=https://a.example/1>";
            let content = Content {
                text: Some("dragged".to_owned()),
                html: Some((pages.repeat(3) + &"<p>text</p>".repeat(60)).into_bytes()),
                ..Default::default()
            };
            let entry = content.into_entry(app.store.key()).unwrap().unwrap();
            let limit = app.settings.limit();
            let id = app.store.add(&entry, None, 2, limit).unwrap().unwrap();
            app.load().unwrap();
            app.perform(Action::OpenPreview(id));
            for _ in 0..5 {
                app.draw(&mut canvas).unwrap();
            }
            let thumb = app.anchor_of(&Action::Scrollbar);
            let (x, y) = (thumb.x + 2.0, thumb.y + 2.0);
            app.handle(Event::MouseDown(x, y));
            app.handle(Event::MouseMove(x, y + 200.0));
            app.draw(&mut canvas).unwrap();
            let before = app.current_scroll();
            app.preview.as_mut().unwrap().find_plates(900);
            app.draw(&mut canvas).unwrap();
            let after = app.current_scroll();
            app.handle(Event::MouseMove(x, y + 200.0));
            assert!(before > 500.0 && after > before);
            assert_eq!(app.current_scroll(), after);
        });
    }

    #[test]
    fn a_large_picture_is_small_until_it_was_read() {
        with_private_clipboard(|window| {
            let mut app = app("app-large-picture", window, None);
            let mut canvas = hidden_canvas();
            let pixels = Pixels {
                width: 2000,
                height: 1200,
                data: vec![255; 2000 * 1200 * 4],
            };
            let entry = picture_from_pixels(pixels, app.store.key()).unwrap();
            let limit = app.settings.limit();
            let id = app.store.add(&entry, None, 2, limit).unwrap().unwrap();
            app.load().unwrap();
            app.perform(Action::OpenPreview(id));
            let mut draw = |app: &mut App| {
                app.draw(&mut canvas).unwrap();
                let preview = app.preview.as_ref();
                preview.and_then(Preview::shown_picture).unwrap().0
            };
            let small = draw(&mut app);
            let start = Instant::now();
            // The panel is narrower than the small version, whose height is limited.
            while draw(&mut app) == small {
                assert!(start.elapsed() < Duration::from_secs(10));
                std::thread::sleep(Duration::from_millis(5));
                app.handle(Event::Loaded);
            }
        });
    }

    /// It is drawn as well as possible once nothing better will come.
    #[test]
    fn nobody_waits_for_a_picture_that_cannot_be_read() {
        with_private_clipboard(|window| {
            let mut app = app("app-lost-picture", window, None);
            let mut canvas = hidden_canvas();
            let pixels = |width, height| Pixels {
                width,
                height,
                data: vec![255; (width * height * 4) as usize],
            };
            let small = image::encode_png(&pixels(60, 40)).unwrap();
            let file = test_dir("app-lost-picture-file").join("large.png");
            std::fs::write(&file, image::encode_png(&pixels(900, 600)).unwrap()).unwrap();
            let content = Content {
                files: vec![file.clone()],
                ..Default::default()
            };
            let entry = content.into_entry(app.store.key()).unwrap().unwrap();
            let limit = app.settings.limit();
            let id = app.store.add(&entry, None, 2, limit).unwrap().unwrap();
            app.load().unwrap();
            app.examine(&app.entry(id).unwrap().clone());
            let read = PictureFile::Thumbnail((900, 600), small);
            app.take(Loaded::PictureFile(app.examined[&id], id, read));
            app.take_pictures();
            // Only the small version is left.
            std::fs::remove_file(&file).unwrap();
            app.perform(Action::OpenPreview(id));
            let waits = |app: &App| app.preview.as_ref().unwrap().awaits_picture();
            app.draw(&mut canvas).unwrap();
            assert!(app.preview.as_ref().unwrap().shows_picture() && waits(&app));
            wait_until(&mut app, |app| !waits(app));
            // It is not asked for again with every frame.
            app.draw(&mut canvas).unwrap();
            assert!(app.preview.as_ref().unwrap().shows_picture() && !waits(&app));
        });
    }

    #[test]
    fn the_preview_tells_that_a_picture_file_is_missing() {
        with_private_clipboard(|window| {
            let mut app = app("app-missing-picture", window, None);
            let content = Content {
                files: vec![test_dir("app-missing-picture-file").join("gone.png")],
                ..Default::default()
            };
            let entry = content.into_entry(app.store.key()).unwrap().unwrap();
            let limit = app.settings.limit();
            let id = app.store.add(&entry, None, 2, limit).unwrap().unwrap();
            app.load().unwrap();
            let shows_missing = |app: &App| app.preview.as_ref().unwrap().shows_missing_files();
            app.perform(Action::OpenPreview(id));
            let (files, picture) = (app.requested[&id], app.examined[&id]);
            app.take(Loaded::MissingFiles(files, id, true));
            assert!(shows_missing(&app));
            // That the picture cannot be read either says nothing new about the file.
            app.take(Loaded::PictureFile(picture, id, PictureFile::Unreadable));
            app.take_pictures();
            assert!(shows_missing(&app) && app.unreadable.contains(&id));
            assert!(app.examined.is_empty());

            // The drive came back after the file had been looked for.
            app.forget(id);
            app.perform(Action::OpenPreview(id));
            let (files, picture) = (app.requested[&id], app.examined[&id]);
            app.take(Loaded::MissingFiles(files, id, true));
            assert!(shows_missing(&app));
            let small = Pixels {
                width: 2,
                height: 2,
                data: vec![255; 16],
            };
            let small = image::encode_png(&small).unwrap();
            // A long one, which can be scrolled.
            let read = PictureFile::Thumbnail((100, 1000), small);
            app.take(Loaded::PictureFile(picture, id, read));
            app.take_pictures();
            assert!(!shows_missing(&app) && !app.missing.contains_key(&id));
            assert!(app.preview.as_ref().unwrap().shows_picture());

            // What takes its place is not as long.
            let mut canvas = hidden_canvas();
            app.draw(&mut canvas).unwrap();
            app.preview.as_mut().unwrap().scroll = 1000.0;
            app.draw(&mut canvas).unwrap();
            assert!(app.preview.as_ref().unwrap().scroll > 100.0);
            let files = app.requested[&id];
            app.take(Loaded::MissingFiles(files, id, true));
            app.draw(&mut canvas).unwrap();
            assert!(shows_missing(&app));
            assert_eq!(app.preview.as_ref().unwrap().scroll, 0.0);
        });
    }

    #[test]
    fn the_preview_of_several_files_tells_which_one_could_not_be_pasted() {
        with_private_clipboard(|window| {
            let mut app = app("app-paste-missing", window, None);
            let folder = test_dir("app-paste-missing-folder");
            let files = ["a.txt", "b.txt"].map(|name| folder.join(name));
            for file in &files {
                std::fs::write(file, "text").unwrap();
            }
            let content = Content {
                files: files.to_vec(),
                ..Default::default()
            };
            let entry = content.into_entry(app.store.key()).unwrap().unwrap();
            let limit = app.settings.limit();
            let id = app.store.add(&entry, None, 2, limit).unwrap().unwrap();
            app.load().unwrap();
            app.perform(Action::OpenPreview(id));
            assert!(!app.preview.as_ref().unwrap().shows_missing_files());
            std::fs::remove_file(&files[1]).unwrap();
            app.perform(Action::PinPanel);
            app.perform(Action::Paste(id));
            assert!(app.preview.as_ref().unwrap().shows_missing_files());
            // The paths alone say nothing about the files.
            app.paste(id, true);
            assert!(app.missing[&id]);
            assert!(app.preview.as_ref().unwrap().shows_missing_files());
            std::fs::write(&files[1], "back").unwrap();
            app.perform(Action::Paste(id));
            assert!(!app.preview.as_ref().unwrap().shows_missing_files());
            assert!(!app.missing.contains_key(&id));

            // Only the preview has seen this.
            std::fs::remove_file(&files[1]).unwrap();
            app.missing.insert(id, false);
            app.perform(Action::OpenPreview(id));
            assert!(app.preview.as_ref().unwrap().shows_missing_files());
            std::fs::write(&files[1], "back").unwrap();
            app.perform(Action::Paste(id));
            assert!(!app.preview.as_ref().unwrap().shows_missing_files());

            // The list goes on to show the file that was searched for.
            app.view = View::List;
            app.search.insert("b.txt");
            app.update_shown();
            assert_eq!(app.found_files.get(&id), Some(&files[1]));
            app.missing.insert(id, true);
            app.perform(Action::Paste(id));
            assert!(!app.missing.contains_key(&id));
            assert_eq!(app.found_files.get(&id), Some(&files[1]));
        });
    }

    #[test]
    fn a_picture_file_that_is_back_is_read_after_it_was_pasted() {
        with_private_clipboard(|window| {
            let mut app = app("app-paste-back", window, None);
            let file = test_dir("app-paste-back-file").join("a.png");
            let content = Content {
                files: vec![file.clone()],
                ..Default::default()
            };
            let entry = content.into_entry(app.store.key()).unwrap().unwrap();
            let limit = app.settings.limit();
            let id = app.store.add(&entry, None, 2, limit).unwrap().unwrap();
            app.load().unwrap();
            app.perform(Action::PinPanel);
            app.perform(Action::OpenPreview(id));
            app.missing.insert(id, true);
            app.examined.clear();
            app.unreadable.insert(id);
            let pixels = Pixels {
                width: 2,
                height: 2,
                data: vec![255; 16],
            };
            std::fs::write(&file, image::encode_png(&pixels).unwrap()).unwrap();
            app.perform(Action::Paste(id));
            assert!(app.unreadable.is_empty() && app.examined.contains_key(&id));
        });
    }

    #[test]
    fn the_preview_does_not_wait_for_files_that_are_far_away() {
        with_private_clipboard(|window| {
            let mut app = app("app-far-files", window, None);
            // Paths in this form begin like those on a server.
            let folder = test_dir("app-far-files-folder").canonicalize().unwrap();
            let files = ["a.txt", "b.txt"].map(|name| folder.join(name));
            assert!(clipboard::is_on_network(&files[0]));
            std::fs::write(&files[0], "text").unwrap();
            let content = Content {
                files: files.to_vec(),
                ..Default::default()
            };
            let entry = content.into_entry(app.store.key()).unwrap().unwrap();
            let limit = app.settings.limit();
            let id = app.store.add(&entry, None, 2, limit).unwrap().unwrap();
            app.load().unwrap();
            app.perform(Action::PinPanel);
            let shows_missing = |app: &App| app.preview.as_ref().unwrap().shows_missing_files();
            app.perform(Action::OpenPreview(id));
            assert!(!shows_missing(&app));
            app.take(Loaded::Files(0, vec![None, None]));
            assert!(!shows_missing(&app), "nobody waits for this answer");
            wait_until(&mut app, shows_missing);

            // What is known stays until there is another answer.
            app.perform(Action::Paste(id));
            assert!(shows_missing(&app));
            std::fs::write(&files[1], "back").unwrap();
            app.perform(Action::Paste(id));
            assert!(shows_missing(&app));
            wait_until(&mut app, |app| !shows_missing(app));
        });
    }

    #[test]
    fn files_that_the_list_does_not_show_are_looked_for_too() {
        with_private_clipboard(|window| {
            let mut app = app("app-many-files", window, None);
            let folder = test_dir("app-many-files-folder");
            let files: Vec<PathBuf> = (0..25)
                .map(|index| folder.join(format!("{index}.txt")))
                .collect();
            for file in &files {
                std::fs::write(file, "text").unwrap();
            }
            std::fs::remove_file(&files[22]).unwrap();
            let copy = |app: &mut App, time| {
                let content = Content {
                    files: files.clone(),
                    ..Default::default()
                };
                let entry = content.into_entry(app.store.key()).unwrap().unwrap();
                let limit = app.settings.limit();
                let id = app.store.add(&entry, None, time, limit).unwrap().unwrap();
                app.load().unwrap();
                app.entry(id).unwrap().clone()
            };
            let entry = copy(&mut app, 2);
            app.files_missing(&entry);
            wait_until(&mut app, |app| app.missing.contains_key(&entry.id));
            assert!(app.files_missing(&entry));

            for file in &files {
                app.file_icons.insert(file.clone(), (0, None));
            }
            copy(&mut app, 3);
            assert!(app.file_icons.is_empty());
        });
    }

    #[test]
    fn an_open_panel_can_be_asked_for_the_settings() {
        with_private_clipboard(|window| {
            let mut app = app("app-settings", window, None);
            app.perform(Action::PinPanel);
            app.view = View::Edit;
            app.handle(Event::OpenSettings);
            assert_eq!(app.view, View::Edit);
            app.view = View::List;
            app.handle(Event::OpenSettings);
            assert_eq!(app.view, View::Settings);
        });
    }

    #[test]
    fn the_same_entry_stays_selected_while_pins_change() {
        with_private_clipboard(|window| {
            let mut app = app("app-pins", window, None);
            let pixels = Pixels {
                width: 2,
                height: 2,
                data: vec![90; 16],
            };
            let entry = picture_from_pixels(pixels, app.store.key()).unwrap();
            app.store
                .add(&entry, None, 2, app.settings.limit())
                .unwrap();
            app.load().unwrap();
            let [new, old] = [0, 1].map(|index| app.entries[index].id);
            let shown = |app: &App| (app.entries[0].id, app.selected_entry().unwrap().id);
            app.perform(Action::TogglePin(old));
            assert_eq!(shown(&app), (old, new));
            app.select_entry(old);
            app.perform(Action::TogglePin(old));
            assert_eq!(shown(&app), (new, old));
        });
    }

    #[test]
    fn groups_stand_apart_at_the_right_edge() {
        with_private_clipboard(|window| {
            let mut app = glass_app("app-groups", window);
            let mut canvas = hidden_canvas();
            for name in ["一", "名字特别特别特别特别长的分组"] {
                let group = app.store.add_group(name).unwrap();
                app.load().unwrap();
                for filter in [Filter::All, Filter::Group(group)] {
                    app.show_filter(filter);
                    for (is_glass, width) in [(true, 340), (true, 700), (false, 340), (false, 700)]
                    {
                        app.theme.glass = is_glass;
                        app.frame = Frame::new((width, 560), 1.0);
                        app.hits.clear();
                        app.clip = app.frame.full();
                        canvas
                            .frame(Backdrop::Glass(26.0), |canvas| app.draw_list(canvas))
                            .unwrap();
                        let last = app.anchor_of(&Action::Show(Filter::Favorites));
                        let groups = app.anchor_of(&Action::GroupsMenu);
                        assert!(groups.x - last.right() > 13.9, "{last:?} {groups:?}");
                        let around = if is_glass { 3.0 } else { 0.0 };
                        let edge = app.frame.width - MARGIN - around;
                        assert!((groups.right() - edge).abs() < 0.01, "{groups:?}");
                    }
                }
            }
        });
    }

    fn press(key: VIRTUAL_KEY, control: bool) -> Event {
        Event::Key(KeyPress {
            key,
            repeated: false,
            shift: false,
            control,
            alt: false,
        })
    }

    fn held(key: VIRTUAL_KEY) -> Event {
        let Event::Key(press) = press(key, false) else {
            unreachable!()
        };
        Event::Key(KeyPress {
            repeated: true,
            ..press
        })
    }

    /// Types into the field that has the focus, and confirms it.
    fn name_it(app: &mut App, name: &str) {
        app.handle(Event::Committed(name.to_owned()));
        app.handle(press(VK_RETURN, false));
    }

    fn give_tag(app: &mut App, id: i64, name: &str) {
        app.perform(Action::TagsMenu(id));
        name_it(app, name);
        app.close_menu();
    }

    fn tags_of(app: &App, id: i64) -> Vec<String> {
        let tags = app.entry(id).unwrap().tags.iter();
        tags.map(|tag| app.tag_name(*tag)).collect()
    }

    #[test]
    fn entries_are_found_by_their_tags() {
        with_private_clipboard(|window| {
            let mut app = plain_app("app-tag-search", window);
            let tagged = add_text(&mut app, "cargo clippy", 2);
            let written = add_text(&mut app, "# 命令", 3);
            give_tag(&mut app, tagged, " #命令 ");
            assert_eq!(tags_of(&app, tagged), ["命令"]);

            let mut find = |words: &str| -> Vec<i64> {
                app.search = Field::with_text(words);
                app.update_shown();
                assert!(app.sections.is_empty());
                let shown = app.shown.iter();
                shown.map(|index| app.entries[*index].id).collect()
            };
            assert_eq!(find("命令"), [written, tagged]);
            assert_eq!(find("#命"), [tagged]);
            assert_eq!(find("＃命"), [tagged]);
            // Every word can be found somewhere else.
            assert_eq!(find("#命令 CLIPPY"), [tagged]);
            assert!(find("#clippy").is_empty());
        });
    }

    fn add_from(app: &mut App, program: &str, text: &str, time: i64) -> i64 {
        let content = Content {
            text: Some(text.to_owned()),
            ..Default::default()
        };
        let entry = content.into_entry(app.store.key()).unwrap().unwrap();
        let path = PathBuf::from(format!("C:\\{program}.exe"));
        let limit = app.settings.limit();
        let source = Some((path.as_path(), program));
        let id = app.store.add(&entry, source, time, limit).unwrap();
        app.load().unwrap();
        id.unwrap()
    }

    fn shown(app: &App) -> Vec<i64> {
        let shown = app.shown.iter();
        shown.map(|index| app.entries[*index].id).collect()
    }

    fn find(app: &mut App, words: &str) -> Vec<i64> {
        app.search = Field::with_text(words);
        app.update_shown();
        shown(app)
    }

    #[test]
    fn pinyin_finds_what_is_written_in_chinese_below_what_is_written_like_it() {
        with_private_clipboard(|window| {
            let mut app = plain_app("app-pinyin", window);
            let mut canvas = hidden_canvas();
            let plan = add_from(&mut app, "Word", "下周的工作计划", 2);
            let letters = add_from(&mut app, "Word", "gzjh is short for it", 3);
            let chat = add_from(&mut app, "工作计划表", "hello", 4);
            let tagged = add_from(&mut app, "Word", "cargo test", 5);
            give_tag(&mut app, tagged, "工作计划");

            assert_eq!(find(&mut app, "gzjh"), [letters, tagged, plan, chat]);
            assert_eq!(app.sections, [(1, Match::Spelled), (3, Match::Source)]);
            // It is marked as it stands there.
            assert_eq!(app.terms_in(plan), ["工作计划"]);
            assert_eq!(app.terms_in(letters), ["gzjh"]);
            app.draw(&mut canvas).unwrap();
            // Each word can be found in its own way.
            assert_eq!(find(&mut app, "xiazhou 计划"), [plan]);
            assert_eq!(app.terms_in(plan), ["下周", "计划"]);
            // Of a file, the list shows only the name.
            let files = ["D:\\公众\\a.txt", "D:\\公众\\工作计划.docx"].map(PathBuf::from);
            let content = Content {
                files: files.to_vec(),
                ..Default::default()
            };
            let entry = content.into_entry(app.store.key()).unwrap().unwrap();
            let file = app
                .store
                .add(&entry, None, 1, app.settings.limit())
                .unwrap()
                .unwrap();
            app.load().unwrap();
            assert!(find(&mut app, "gz").contains(&file));
            assert_eq!(app.terms_in(file), ["工作"]);
            assert_eq!(app.found_files[&file], files[1]);
            app.terms = vec!["gz".to_owned()];
            let picture = app.entries.iter_mut().find(|entry| entry.id == file);
            let picture = picture.unwrap();
            (picture.kind, picture.length) = (Kind::Image, 1);
            picture.preview = "D:\\公众\\工作计划.png".to_owned();
            app.lowered.clear();
            app.choose_shown();
            assert_eq!(app.terms_in(file), ["工作"]);
            app.store.delete(&[file]).unwrap();
            app.load().unwrap();
            assert_eq!(find(&mut app, "#gongzuo"), [tagged]);
            assert!(find(&mut app, "gzjhx").is_empty());
            assert!(find(&mut app, "").len() == 5 && app.sections.is_empty());
        });
    }

    #[test]
    fn a_click_on_the_program_shows_what_comes_from_it_and_then_everything_again() {
        with_private_clipboard(|window| {
            let mut app = plain_app("app-only-source", window);
            let mut canvas = hidden_canvas();
            let first = add_from(&mut app, "Word", "one", 2);
            add_from(&mut app, "Chrome", "two", 3);
            let last = add_from(&mut app, "Word", "three", 4);
            let word = app.entry(first).unwrap().source.unwrap();
            app.draw(&mut canvas).unwrap();
            let icon = app.anchor_of(&Action::OnlySource(word));
            let middle = (icon.x + icon.width / 2.0, icon.y + icon.height / 2.0);
            assert_eq!(
                app.action_at(middle.0, middle.1),
                Some(Action::OnlySource(word))
            );
            // All but a simple click is for the entry.
            app.handle(Event::RightClick(middle.0, middle.1));
            let contents = app.menu.as_ref().and_then(|menu| menu.contents);
            assert_eq!(contents, Some(Contents::Entry(first)));
            app.close_menu();
            let icon = || Action::OnlySource(word);
            assert_eq!(app.meaning_at(middle, icon(), true), Action::Paste(first));
            assert_eq!(app.meaning_at(middle, icon(), false), icon());
            app.handle(Event::MouseDown(middle.0, middle.1));
            assert_eq!(app.pulled_out(middle.0 + 20.0, middle.1), Some(first));
            app.handle(Event::CaptureLost);
            app.perform(Action::Mark(last));
            app.draw(&mut canvas).unwrap();
            assert_eq!(
                app.action_at(middle.0, middle.1),
                Some(Action::Paste(first))
            );
            app.perform(Action::UnmarkAll);

            app.perform(Action::OnlySource(word));
            assert_eq!(shown(&app), [last, first]);
            app.draw(&mut canvas).unwrap();
            // Keys go on from there to the others.
            app.handle(press(VK_LEFT, false));
            assert_eq!(app.filter, Filter::Favorites);
            app.perform(Action::OnlySource(word));
            app.perform(Action::OnlySource(word));
            assert_eq!((app.filter, app.shown.len()), (Filter::All, 4));

            app.perform(Action::OpenPreview(first));
            app.perform(Action::OnlySource(word));
            assert!(app.view == View::List && shown(&app) == [last, first]);
        });
    }

    #[test]
    fn what_was_found_can_be_seen_among_what_was_copied_around_it() {
        with_private_clipboard(|window| {
            let mut app = plain_app("app-locate", window);
            let mut canvas = hidden_canvas();
            let mut ids = Vec::new();
            for index in 0..40 {
                ids.push(add_text(
                    &mut app,
                    &format!("entry number-{index}"),
                    2 + index,
                ));
            }
            let has_item = |app: &App| {
                let items = app.entry_menu(ids[7]);
                items.len() > app.entry_menu(-1).len()
                    && items.iter().any(|item| item.does(&Action::Locate(ids[7])))
            };
            assert!(!has_item(&app));
            assert_eq!(find(&mut app, "number-7"), [ids[7]]);
            assert!(has_item(&app));
            app.handle(press(VK_G, true));
            assert!(app.search.is_empty() && app.shown.len() == 41);
            assert_eq!(app.selected_entry().unwrap().id, ids[7]);
            app.draw(&mut canvas).unwrap();
            // Others are above and below it.
            let (list, row) = (app.frame.list(), &app.rows[app.selected]);
            assert!(row.top - app.scroll > 60.0 && row.top - app.scroll < list.height - 60.0);
        });
    }

    fn with_shift(key: VIRTUAL_KEY) -> Event {
        let Event::Key(press) = press(key, false) else {
            unreachable!()
        };
        Event::Key(KeyPress {
            shift: true,
            ..press
        })
    }

    fn pasted() -> String {
        clipboard::read().unwrap().text.unwrap_or_default()
    }

    #[test]
    fn a_click_chooses_one_more_entry_only_with_keys_or_while_others_are_chosen() {
        with_private_clipboard(|window| {
            let mut app = plain_app("app-meaning", window);
            let id = app.entries[0].id;
            let paste = || Action::Paste(id);
            assert_eq!(app.meaning_of(paste(), false, false), paste());
            assert_eq!(app.meaning_of(paste(), true, false), Action::Mark(id));
            assert_eq!(app.meaning_of(paste(), false, true), Action::MarkTo(id));
            assert_eq!(app.meaning_of(Action::Undo, true, true), Action::Undo);
            app.perform(Action::Mark(id));
            assert_eq!(app.meaning_of(paste(), false, false), Action::Mark(id));
            app.perform(Action::Mark(id));
            assert!(!app.is_marking());
            app.perform(Action::OpenPreview(id));
            assert_eq!(app.meaning_of(paste(), true, false), paste());
            // Its menu leads back to the list, where the others are.
            let menu = app.entry_menu(id);
            assert!(menu.iter().any(|item| item.does(&Action::Mark(id))));
            app.perform(Action::Mark(id));
            assert!(app.view == View::List && app.marked == [id]);
        });
    }

    #[test]
    fn several_texts_are_pasted_as_lines_in_the_order_in_which_they_were_chosen() {
        with_private_clipboard(|window| {
            let mut app = plain_app("app-several-texts", window);
            let mut canvas = hidden_canvas();
            app.is_pinned = true;
            let first = add_text(&mut app, "first\r\n", 2);
            let second = add_text(&mut app, "second", 3);
            let third = add_text(&mut app, "third", 4);
            app.perform(Action::Mark(third));
            app.perform(Action::Mark(first));
            app.draw(&mut canvas).unwrap();
            // They stay chosen while others are looked for.
            find(&mut app, "second");
            app.perform(Action::Mark(second));
            assert_eq!(app.marked, [third, first, second]);
            app.handle(press(VK_RETURN, false));
            assert_eq!(pasted(), "third\r\nfirst\r\nsecond");
            assert!(!app.is_marking());
        });
    }

    #[test]
    fn keys_choose_neighbors_and_everything() {
        with_private_clipboard(|window| {
            let mut app = plain_app("app-several-keys", window);
            let mut ids: Vec<i64> = (2..6)
                .map(|time| add_text(&mut app, &format!("text {time}"), time))
                .collect();
            ids.reverse();
            app.select(0);
            app.handle(with_shift(VK_DOWN));
            assert_eq!(app.marked, ids[..2]);
            app.handle(with_shift(VK_DOWN));
            assert_eq!((app.marked.as_slice(), app.selected), (&ids[..3], 2));
            app.handle(with_shift(VK_UP));
            assert_eq!((app.marked.as_slice(), app.selected), (&ids[..2], 1));
            app.perform(Action::MarkTo(ids[3]));
            assert_eq!(app.marked, ids[..4]);
            app.handle(press(VK_ESCAPE, false));
            assert!(!app.is_marking() && !app.closing);

            // First the words are selected, and only then the entries.
            find(&mut app, "text");
            app.handle(press(VK_A, true));
            assert!(!app.is_marking());
            app.handle(press(VK_A, true));
            assert_eq!(app.marked, ids);
        });
    }

    #[test]
    fn everything_that_is_chosen_is_changed_and_deleted_at_once() {
        with_private_clipboard(|window| {
            let mut app = plain_app("app-several-changes", window);
            let mut canvas = hidden_canvas();
            let [first, second, other] =
                [2, 3, 4].map(|time| add_text(&mut app, &format!("text {time}"), time));
            app.store.set_favorite(first, true).unwrap();
            app.load().unwrap();
            give_tag(&mut app, other, "工作");
            app.perform(Action::Mark(first));
            app.perform(Action::Mark(second));
            // All of them get what some have already.
            app.handle(press(VK_D, true));
            let is_favorite = |app: &App, id| app.entry(id).unwrap().favorite;
            assert!(is_favorite(&app, first) && is_favorite(&app, second));
            app.handle(press(VK_D, true));
            assert!(!is_favorite(&app, first) && !is_favorite(&app, second));
            // The keys stay where they were, wherever that is now.
            app.select_entry(other);
            for is_pinned in [true, false] {
                app.reveal_selection = false;
                app.handle(press(VK_P, true));
                app.handle(Event::Key(KeyPress {
                    key: VK_P,
                    repeated: true,
                    shift: false,
                    control: true,
                    alt: false,
                }));
                assert_eq!(app.entry(first).unwrap().pinned, is_pinned);
                assert_eq!(app.selected_entry().unwrap().id, other);
                assert!(app.reveal_selection);
            }
            app.draw(&mut canvas).unwrap();
            app.handle(press(VK_T, true));
            let tag = app.tags[0].id;
            app.perform(Action::TagMarked(tag));
            assert!(app.menu.is_some());
            assert_eq!(tags_of(&app, first), ["工作"]);
            assert_eq!(tags_of(&app, second), ["工作"]);
            app.draw(&mut canvas).unwrap();
            app.perform(Action::NewGroupOfMarked);
            name_it(&mut app, "发票");
            let group = app.groups[0].id;
            let members = |app: &App| -> Vec<i64> {
                let all = app.entries.iter();
                let all = all.filter(|entry| entry.groups.contains(&group));
                all.map(|entry| entry.id).collect()
            };
            assert_eq!(members(&app), [second, first]);

            // In the preview, only what is seen there gets something.
            app.perform(Action::OpenPreview(first));
            app.draw(&mut canvas).unwrap();
            let paste = app.anchor_of(&Action::Paste(first));
            app.handle(Event::RightClick(paste.x + 5.0, paste.y + 5.0));
            let contents = |app: &App| app.menu.as_ref().and_then(|menu| menu.contents);
            assert_eq!(contents(&app), Some(Contents::Entry(first)));
            // It is chosen already.
            let menu = app.entry_menu(first);
            assert!(!menu.iter().any(|item| item.does(&Action::Mark(first))));
            app.close_menu();
            app.perform(Action::Back);

            app.handle(press(VK_DELETE, false));
            // Those that are left were not meant, however long the key is held.
            app.handle(held(VK_DELETE));
            assert_eq!(shown(&app).len(), 2);
            assert_eq!(app.toast.as_ref().unwrap().text, "已删除 2 条");
            app.handle(press(VK_Z, true));
            assert_eq!(shown(&app).len(), 4);
            assert!(!app.is_marking());

            app.perform(Action::Mark(first));
            app.handle(press(VK_ESCAPE, false));
            app.handle(held(VK_ESCAPE));
            assert!(!app.is_marking() && !app.closing);

            // Those that are cleaned up while their menu is open are not pasted as nothing.
            app.perform(Action::Mark(first));
            app.perform(Action::Mark(second));
            app.perform(Action::MarkedMenu);
            app.store.delete(&[first, second]).unwrap();
            app.load().unwrap();
            assert!(
                app.menu
                    .as_ref()
                    .unwrap()
                    .only_tells("已选的条目已经不在了")
            );
            let before = clipboard::state();
            app.perform(Action::PasteMarked(false));
            assert_eq!(clipboard::state(), before);
        });
    }

    #[test]
    fn pictures_and_files_go_together_as_files_and_texts_only_when_they_are_dragged() {
        with_private_clipboard(|window| {
            let mut app = plain_app("app-several-files", window);
            app.is_pinned = true;
            let file = crate::win::test_dir("app-several-files-source").join("a.txt");
            std::fs::write(&file, b"a").unwrap();
            let add = |app: &mut App, content: Content, time: i64| {
                let entry = content.into_entry(app.store.key()).unwrap().unwrap();
                let limit = app.settings.limit();
                let id = app.store.add(&entry, None, time, limit).unwrap();
                app.load().unwrap();
                id.unwrap()
            };
            let files = Content {
                files: vec![file.clone()],
                ..Default::default()
            };
            let files = add(&mut app, files, 2);
            let pixels = Pixels {
                width: 2,
                height: 1,
                data: vec![255; 8],
            };
            let picture = picture_from_pixels(pixels, app.store.key()).unwrap();
            let limit = app.settings.limit();
            let picture = app.store.add(&picture, None, 3, limit).unwrap().unwrap();
            app.load().unwrap();
            let text = add_text(&mut app, "text", 4);

            app.perform(Action::Mark(picture));
            app.perform(Action::Mark(files));
            let dragged = app.dragged(files).load(&app.store).unwrap().keep().files;
            app.handle(press(VK_RETURN, false));
            let pasted = clipboard::read().unwrap().files;
            assert_eq!(pasted, dragged);
            assert_eq!(pasted[1], file);
            let png = std::fs::read(&pasted[0]).unwrap();
            assert!(png.starts_with(b"\x89PNG"));
            std::fs::remove_file(&pasted[0]).unwrap();

            app.perform(Action::Mark(text));
            app.perform(Action::Mark(files));
            app.handle(press(VK_RETURN, false));
            let message = &app.toast.as_ref().unwrap().text;
            assert!(message.starts_with("文字和文件不能一起粘贴"), "{message}");
            assert_eq!(app.marked.len(), 2);
            app.handle(with_shift(VK_RETURN));
            let both = format!("text\r\n{}", file.display());
            assert_eq!(clipboard::read().unwrap().text, Some(both));

            // When they are dragged, the texts get files as well.
            let chinese = add_text(&mut app, "你好\r\n", 5);
            app.marked = vec![text, picture, chinese, files];
            let dragged = app.dragged(picture).load(&app.store).unwrap().keep();
            assert_eq!(dragged.text, None);
            let [one, png, other, last] = &dragged.files[..] else {
                panic!("{:?}", dragged.files);
            };
            assert_eq!(std::fs::read(one).unwrap(), b"text");
            assert_eq!(std::fs::read_to_string(other).unwrap(), "\u{feff}你好\r\n");
            assert!(std::fs::read(png).unwrap().starts_with(b"\x89PNG"));
            assert_eq!(last, &file);
            for (path, name) in [(one, "文本 "), (other, "文本 "), (png, "图片 ")] {
                let found = path.file_name().unwrap().to_string_lossy();
                assert!(found.starts_with(name), "{found}");
                std::fs::remove_file(path).unwrap();
            }
            // Those with formatting get a file that keeps it.
            let page = "<html><body><b>粗</b></body></html>";
            let rich = |text: &str, rtf: Option<&[u8]>| Content {
                text: Some(text.to_owned()),
                html: Some(format!("Version:0.9\r\nSourceURL:https://a.b\r\n{page}").into()),
                rtf: rtf.map(<[u8]>::to_vec),
                ..Default::default()
            };
            let rtf = b"{\\rtf1 \\b bold}".as_slice();
            let from_page = add(&mut app, rich("粗", None), 6);
            let from_document = add(&mut app, rich("bold", Some(rtf)), 7);
            app.marked = vec![from_page, from_document, files];
            let dragged = app.dragged(files).load(&app.store).unwrap().keep().files;
            let ending = |path: &PathBuf| path.extension().unwrap().to_owned();
            assert_eq!([0, 1].map(|index| ending(&dragged[index])), ["html", "rtf"]);
            let written = std::fs::read_to_string(&dragged[0]).unwrap();
            assert!(
                written.starts_with("\u{feff}<meta ") && written.ends_with(&format!("\">{page}"))
            );
            assert!(written.contains("script-src 'none'"));
            assert_eq!(std::fs::read(&dragged[1]).unwrap(), rtf);
            assert!(dragged.len() == 3 && dragged[2] == file);
            for path in &dragged[..2] {
                std::fs::remove_file(path).unwrap();
            }

            // Not all HTML says more than the text.
            let with_html = |text: &str, html: &str| Content {
                text: Some(text.to_owned()),
                html: Some(format!("Version:0.9\r\n{html}").into()),
                ..Default::default()
            };
            let code = "fn main() {\n    let a = 1;\n    println!(\"{a}\");\n}\n";
            for (time, text, html) in [
                (8, "important words", "<html><body><p></p></body></html>"),
                (
                    9,
                    "https://a.example/b",
                    "<a href='https://a.example/b'>b</a>",
                ),
                (10, code, "<pre><b>fn</b> main()</pre>"),
            ] {
                let id = add(&mut app, with_html(text, html), time);
                app.marked = vec![id, files];
                let dragged = app.dragged(files).load(&app.store).unwrap();
                let written = &dragged.content.files[0];
                assert_eq!(ending(written), "txt", "{text}");
                assert_eq!(std::fs::read_to_string(written).unwrap(), text);
            }

            // If nothing comes of it, no text is left behind, also if only a later one fails.
            app.marked = vec![text, files];
            let dragged = app.dragged(files).load(&app.store).unwrap();
            let written = dragged.content.files[0].clone();
            assert!(written.exists());
            drop(dragged);
            assert!(!written.exists());
            std::fs::remove_file(&file).unwrap();
            assert!(app.dragged(files).load(&app.store).is_err());
            assert!(!written.exists());

            // Alone they stay what they are.
            app.marked = vec![text, chinese];
            let dragged = app.dragged(text).load(&app.store).unwrap().keep();
            assert_eq!(dragged.text.as_deref(), Some("text\r\n你好"));
            assert!(dragged.files.is_empty());
        });
    }

    #[test]
    fn an_entry_is_dragged_only_when_the_mouse_has_moved_far_enough() {
        with_private_clipboard(|window| {
            let mut app = plain_app("app-drag-out", window);
            let mut canvas = hidden_canvas();
            let id = add_text(&mut app, "text", 2);
            app.draw(&mut canvas).unwrap();
            let slip = app.anchor_of(&Action::Paste(id));
            let (x, y) = (slip.x + 40.0, slip.y + slip.height / 2.0);
            app.handle(Event::MouseDown(x, y));
            assert_eq!(app.pressed, Some(Action::Paste(id)));
            app.handle(Event::MouseMove(x + 3.0, y));
            assert_eq!(app.pulled_out(x + 3.0, y), None);
            assert_eq!(app.pulled_out(x, y + 7.0), Some(id));
            app.handle(Event::MouseMove(x, y + 7.0));
            assert_eq!(app.pulled.map(|(_, id)| id), Some(id));
            wait_until(&mut app, |app| app.pulled.is_none());
            // It is not dragged when it is ready only after the button was released.
            app.handle(Event::MouseDown(x, y));
            app.handle(Event::MouseMove(x, y + 7.0));
            app.handle(Event::MouseUp(x, y + 7.0));
            assert_eq!(app.pulled, None);
            app.handle(Event::MouseDown(x, y));
            app.handle(Event::MouseMove(x, y + 7.0));
            // What an earlier try was about does not count any more.
            let (ticket, _) = app.pulled.unwrap();
            app.drop_elsewhere(ticket - 1, Ok(Gathered::default()));
            assert!(app.pulled.is_some());
            app.handle(press(VK_ESCAPE, false));
            app.handle(held(VK_ESCAPE));
            assert!(app.pulled.is_none() && !app.closing);
            // Releasing the button is not a click any more.
            assert_eq!(app.pressed, None);
            app.handle(Event::MouseUp(x, y + 7.0));
            assert!(!app.closing && !app.is_finished());

            // Of one that is not chosen, only that is dragged.
            let other = add_text(&mut app, "other", 3);
            let third = add_text(&mut app, "third", 4);
            app.perform(Action::Mark(third));
            app.perform(Action::Mark(id));
            let text = |id: i64| {
                let content = app.dragged(id).load(&app.store).unwrap().keep();
                content.text.unwrap()
            };
            assert_eq!(
                (text(other), text(id)),
                ("other".into(), "third\r\ntext".into())
            );
        });
    }

    #[test]
    fn holding_delete_does_not_go_on_to_other_entries() {
        with_private_clipboard(|window| {
            let mut app = plain_app("app-held-delete", window);
            for (index, text) in ["one", "two", "three"].into_iter().enumerate() {
                add_text(&mut app, text, 1000 + index as i64);
            }
            let count = app.shown.len();
            app.handle(Event::Committed("o".to_owned()));
            app.handle(press(VK_A, true));
            app.handle(press(VK_DELETE, false));
            for _ in 0..3 {
                app.handle(held(VK_DELETE));
            }
            assert!(app.search.is_empty() && app.deleted.is_empty());
            assert_eq!(app.shown.len(), count);

            app.handle(press(VK_DELETE, false));
            for _ in 0..3 {
                app.handle(held(VK_DELETE));
            }
            assert_eq!(app.shown.len(), count - 1);
            app.handle(press(VK_Z, true));
            assert_eq!(app.shown.len(), count);
        });
    }

    #[test]
    fn what_cannot_be_deleted_is_there_again_and_the_user_is_told() {
        with_private_clipboard(|window| {
            let mut app = plain_app("app-undeletable", window);
            let id = add_text(&mut app, "secret", 1000);
            let file = app.store.directory().join("history.db");
            let other = rusqlite::Connection::open(file).unwrap();
            other
                .execute_batch(
                    "CREATE TRIGGER full BEFORE DELETE ON entry
                     BEGIN SELECT RAISE(ABORT, 'no space'); END",
                )
                .unwrap();
            let count = app.shown.len();
            app.perform(Action::Delete(id));
            assert_eq!(app.shown.len(), count - 1);
            assert!(!app.delete_for_good());
            assert_eq!(app.shown.len(), count);
            assert!(app.toast.as_ref().unwrap().text.starts_with("没有删除"));

            // The message about it is not replaced by one about something else.
            let other_entry = app.entries.iter().find(|entry| entry.id != id).unwrap().id;
            app.perform(Action::Delete(id));
            app.perform(Action::Delete(other_entry));
            assert_eq!(app.shown.len(), count);
            assert!(app.toast.as_ref().unwrap().text.starts_with("没有删除"));

            // The panel stays to tell it, but only once, and can be used.
            app.perform(Action::Delete(id));
            app.perform(Action::Close);
            (app.finished, app.dirty) = (true, false);
            app.motion = Motion::never();
            assert!(!app.finish());
            assert!(app.needs_frame());
            assert!(!app.closing && !app.is_finished());
            assert_eq!(app.focus, Some(Focus::Search));
            assert_eq!(app.shown.len(), count);
            assert!(app.toast.as_ref().unwrap().text.starts_with("没有删除"));
            assert!(app.finish());

            // The name of a group can still be typed.
            app.perform(Action::Delete(id));
            app.perform(Action::NewGroup(None));
            app.handle(Event::Close);
            assert!(!app.finish());
            assert_eq!(app.focus, Some(Focus::Dialog));
            app.close_dialog();

            other.execute_batch("DROP TRIGGER full").unwrap();
            app.perform(Action::Delete(id));
            assert!(app.finish());
            assert!(!app.store.has_entry(id).unwrap());
        });
    }

    #[test]
    fn a_limit_counts_however_the_settings_are_closed() {
        with_private_clipboard(|window| {
            let mut app = plain_app("app-typed-limit", window);
            app.perform(Action::OpenSettings);
            app.set_focus(Some(Focus::MaxCount));
            app.handle(press(VK_A, true));
            app.handle(Event::Committed("5000".to_owned()));
            app.handle(Event::Close);
            assert!(app.closing);
            assert_eq!(Settings::load(&app.store).unwrap().max_count, 5000);
        });
    }

    #[test]
    fn shortcuts_work_again_when_the_user_goes_on_while_one_is_recorded() {
        with_private_clipboard(|window| {
            let mut app = plain_app("app-recording", window);
            app.perform(Action::OpenSettings);
            app.options.page = Page::Shortcuts;
            app.perform(Action::Option(Choice::Record(Recording::Sequence)));
            assert!(app.options.recording.is_some());
            app.handle(Event::Deactivated);
            assert!(app.options.recording.is_none());
            assert!(!app.closing && app.view == View::Settings);

            // This is what Xuan presses to paste.
            let before = app.settings.clone();
            app.perform(Action::Option(Choice::Record(Recording::Sequence)));
            app.handle(press(VK_V, true));
            assert!(app.options.recording.is_some() && app.toast.is_some());
            assert_eq!(app.settings, before);
        });
    }

    #[test]
    fn a_long_link_is_opened_as_a_whole() {
        with_private_clipboard(|window| {
            let mut app = plain_app("app-long-link", window);
            let link = format!("www.example.com/?to=https://b.com/{}", "a".repeat(1000));
            let id = add_text(&mut app, &link, 1000);
            assert_eq!(app.entry(id).unwrap().kind, Kind::Link);
            assert_eq!(app.whole_link(id).unwrap(), format!("https://{link}"));
        });
    }

    #[test]
    fn no_group_is_made_for_an_entry_that_is_gone() {
        with_private_clipboard(|window| {
            let mut app = plain_app("app-group-of-nothing", window);
            let id = add_text(&mut app, "gone", 1000);
            app.perform(Action::NewGroup(Some(id)));
            app.store.delete(&[id]).unwrap();
            app.handle(Event::Refresh);
            name_it(&mut app, "工作");
            assert_eq!(app.toast.as_ref().unwrap().text, LOST);
            assert!(app.store.groups().unwrap().is_empty());

            let id = add_text(&mut app, "there", 2000);
            app.perform(Action::NewGroup(Some(id)));
            name_it(&mut app, "工作");
            let group = app.groups[0].id;
            assert_eq!(app.entry(id).unwrap().groups, [group]);
        });
    }

    #[test]
    fn hiding_the_tray_icon_is_remembered_and_can_be_undone() {
        with_private_clipboard(|window| {
            let mut app = plain_app("app-tray-icon", window);
            let mut canvas = hidden_canvas();
            app.perform(Action::OpenSettings);
            app.options.page = Page::System;
            for hidden in [true, false] {
                app.draw(&mut canvas).unwrap();
                let switch = app.anchor_of(&Action::Option(Choice::TrayIcon));
                let (x, y) = (switch.x + 4.0, switch.y + 4.0);
                app.handle(Event::MouseDown(x, y));
                app.handle(Event::MouseUp(x, y));
                assert_eq!(app.settings.hide_tray_icon, hidden);
                let stored = Settings::load(&app.store).unwrap();
                assert_eq!(stored.hide_tray_icon, hidden);
            }
        });
    }

    #[test]
    fn the_name_of_the_program_ends_the_last_page() {
        with_private_clipboard(|window| {
            let mut app = plain_app("app-nameplate", window);
            let mut canvas = hidden_canvas();
            app.perform(Action::OpenSettings);
            app.options.page = Page::System;
            // Settles the animation in which the page appears.
            while app.needs_frame() {
                app.draw(&mut canvas).unwrap();
            }
            let plate = app.anchor_of(&Action::Option(Choice::OpenProject));
            let end = app.frame.height - plate.bottom();
            assert!((0.0..20.0).contains(&end), "{end}");
            let last = app.anchor_of(&Action::Option(Choice::Restore));
            assert!(plate.y > last.bottom());
            assert!(app.options.height <= app.frame.list().height + 0.01);
        });
    }

    #[test]
    fn a_backup_is_restored_whole_even_if_the_history_is_full() {
        with_private_clipboard(|window| {
            let mut app = plain_app("app-backup", window);
            let mut canvas = hidden_canvas();
            let first = add_text(&mut app, "first", 2);
            give_tag(&mut app, first, "工作");
            for time in 3..6 {
                add_text(&mut app, &format!("text {time}"), time);
            }
            app.perform(Action::OpenSettings);
            app.options.page = Page::System;
            app.draw(&mut canvas).unwrap();
            let file = crate::win::test_dir("app-backup-file").join("a.xuan");
            app.set_backup(&file);
            let kind = DialogKind::Backup;
            app.open_dialog(Dialog::with_field(kind, "密码", "", "备份").with_message("说明"));
            name_it(&mut app, "short");
            assert!(app.dialog.is_some() && !file.exists());
            app.handle(Event::Committed(" 够长的密码 1".to_owned()));
            app.draw(&mut canvas).unwrap();
            app.handle(press(VK_RETURN, false));
            // Nothing else can be done until that is finished.
            assert!(app.unfinished_work().is_some());
            app.draw(&mut canvas).unwrap();
            app.handle(press(VK_ESCAPE, false));
            app.handle(Event::Close);
            assert!(!app.closing && app.view == View::Settings);
            wait_until(&mut app, |app| app.unfinished_work().is_none());
            assert!(file.exists() && !app.busy);

            app.store.clear().unwrap();
            app.settings.max_count = 2;
            app.save_settings();
            add_text(&mut app, "new", 7);
            add_text(&mut app, "newer", 8);
            app.open_backup("wrong password".to_owned());
            wait_until(&mut app, |app| app.unfinished_work().is_none());
            let is_asked =
                |app: &App| app.dialog.as_ref().map(|it| it.kind) == Some(DialogKind::Restore);
            assert!(is_asked(&app) && app.entries.len() == 2);
            app.handle(Event::Committed("short 够长的密码 1".to_owned()));
            app.handle(press(VK_RETURN, false));
            wait_until(&mut app, |app| app.unfinished_work().is_none());
            assert_eq!(app.entries.len(), 7);
            assert_eq!(app.settings.max_count, 100);
            let message = &app.toast.as_ref().unwrap().text;
            assert_eq!(message, "已恢复 5 条，历史上限已相应调高");

            // The computer was shut down before the end.
            app.settings.max_count = 8;
            let backup = Store::open(&crate::win::test_dir("app-backup-empty")).unwrap();
            app.make_room_for(&backup).unwrap();
            assert!(app.settings.max_count > 1000);
            app.options.limit = None;
            for _ in 0..2 {
                app.settle_interrupted_restore().unwrap();
                assert_eq!(app.settings.max_count, 8);
                assert_eq!(Settings::load(&app.store).unwrap().max_count, 8);
            }
            let first = app.entries.iter().find(|entry| entry.preview == "first");
            let first = first.unwrap().id;
            assert_eq!(tags_of(&app, first), ["工作"]);
        });
    }

    #[test]
    fn a_click_on_a_tag_shows_what_has_it_and_then_everything_again() {
        with_private_clipboard(|window| {
            let mut app = plain_app("app-tag-click", window);
            let mut canvas = hidden_canvas();
            let id = add_text(&mut app, "cargo clippy", 2);
            give_tag(&mut app, id, "命令");
            let tag = app.tags[0].id;
            let mut click = |app: &mut App| {
                app.draw(&mut canvas).unwrap();
                let label = app.anchor_of(&Action::OnlyTag(tag));
                let (x, y) = (label.x + 4.0, label.y + 4.0);
                app.handle(Event::MouseDown(x, y));
                app.handle(Event::MouseUp(x, y));
                (app.filter, app.shown.len())
            };
            assert_eq!(click(&mut app), (Filter::Tag(tag), 1));
            assert_eq!(app.filters().last(), Some(&app.filter));
            assert_eq!(click(&mut app), (Filter::All, 2));
            // From the preview it leads back to the list.
            app.perform(Action::OpenPreview(id));
            assert_eq!(click(&mut app), (Filter::Tag(tag), 1));
            assert_eq!(app.view, View::List);
            app.perform(Action::DeleteTag(tag));
            app.perform(Action::Confirm);
            assert!(app.tags.is_empty() && app.filter == Filter::All);
        });
    }

    #[test]
    fn a_tag_is_changed_in_a_menu_of_its_own() {
        with_private_clipboard(|window| {
            let mut app = plain_app("app-tag-menu", window);
            let mut canvas = hidden_canvas();
            let id = add_text(&mut app, "cargo clippy", 2);
            give_tag(&mut app, id, "命令");
            let (tag, hue) = (app.tags[0].id, app.tags[0].hue);
            app.draw(&mut canvas).unwrap();
            let label = app.anchor_of(&Action::OnlyTag(tag));
            app.handle(Event::RightClick(label.x + 4.0, label.y + 4.0));
            let contents = |app: &App| app.menu.as_ref().and_then(|menu| menu.contents);
            assert_eq!(contents(&app), Some(Contents::Tag(tag, Some(id))));
            assert_eq!(app.filter, Filter::All);

            // Colors change at once, with the mouse and with keys.
            app.draw(&mut canvas).unwrap();
            let rose = app.anchor_of(&Action::PaintTag(tag, Hue::Rose));
            let (x, y) = (rose.x + 5.0, rose.y + 5.0);
            app.handle(Event::MouseDown(x, y));
            app.handle(Event::MouseUp(x, y));
            assert!(app.tags[0].hue == Hue::Rose && hue != Hue::Rose);
            app.handle(press(VK_DOWN, false));
            app.handle(press(VK_LEFT, false));
            assert_eq!(app.tags[0].hue, Hue::Rose.neighbor(-1));
            assert_eq!(contents(&app), Some(Contents::Tag(tag, Some(id))));

            app.perform(Action::RenameTag(tag));
            name_it(&mut app, "＃Shell");
            assert_eq!(tags_of(&app, id), ["Shell"]);
            app.perform(Action::RenameTag(tag));
            // The sign alone is no name.
            name_it(&mut app, "#");
            assert!(app.dialog.is_some());
            app.perform(Action::Cancel);

            // It goes away together with the tag on the entry.
            app.draw(&mut canvas).unwrap();
            app.handle(Event::RightClick(label.x + 4.0, label.y + 4.0));
            app.perform(Action::ToggleTag(tag, id));
            assert!(app.menu.is_none() && tags_of(&app, id).is_empty());
        });
    }

    #[test]
    fn tags_are_found_made_and_given_without_the_mouse() {
        with_private_clipboard(|window| {
            let mut app = plain_app("app-tag-keys", window);
            let id = add_text(&mut app, "cargo clippy", 2);
            let is_open = |app: &App| app.menu.is_some() && app.focus == Some(Focus::Tag);
            app.handle(press(VK_T, true));
            assert!(is_open(&app));
            // There is nothing to choose yet.
            for key in [VK_UP, VK_DOWN, VK_RETURN] {
                app.handle(press(key, false));
            }
            name_it(&mut app, "#");
            assert!(app.tags.is_empty());
            name_it(&mut app, "工作日");
            // The field is ready for the next one.
            assert!(is_open(&app) && app.tag_search.is_empty());
            // A longer one that the entry has already is not taken away for it.
            name_it(&mut app, "工作");
            assert_eq!(tags_of(&app, id), ["工作日", "工作"]);
            // The same key takes the last one away again.
            app.handle(press(VK_RETURN, false));
            assert_eq!(tags_of(&app, id), ["工作日"]);
            name_it(&mut app, "工作");
            name_it(&mut app, "工作日");
            assert_eq!(tags_of(&app, id), ["工作"]);
            assert_eq!(app.tags.len(), 2);
            // Part of a name is enough for one that it does not have.
            name_it(&mut app, "日");
            assert_eq!(tags_of(&app, id), ["工作日", "工作"]);
            name_it(&mut app, "工作日");
            app.handle(Event::Committed("工作".to_owned()));
            app.handle(press(VK_BACK, false));
            app.handle(press(VK_BACK, false));
            app.choose_tag(app.tags[1].id);
            // What was typed is not searched for.
            assert!(app.search.is_empty());

            // To the right is what can be done with it, and Esc leads back.
            app.handle(press(VK_RIGHT, false));
            assert!(!is_open(&app) && app.menu.is_some());
            app.handle(press(VK_ESCAPE, false));
            assert!(is_open(&app));
            app.handle(press(VK_RETURN, false));
            assert!(tags_of(&app, id).is_empty());
            app.handle(press(VK_T, true));
            assert!(app.menu.is_none() && app.focus == Some(Focus::Search));

            for key in [VK_APPS, VK_DOWN, VK_DOWN, VK_RETURN] {
                app.handle(press(key, false));
            }
            assert!(is_open(&app));
            app.close_menu();
            app.perform(Action::OpenPreview(id));
            app.handle(press(VK_T, true));
            name_it(&mut app, "工作日");
            assert_eq!(tags_of(&app, id), ["工作日"]);
            app.close_menu();
            assert_eq!((app.view, app.focus), (View::Preview, None));
        });
    }

    #[test]
    fn the_mouse_takes_nothing_from_the_keys_in_the_menu_of_tags() {
        with_private_clipboard(|window| {
            let mut app = plain_app("app-tag-mouse", window);
            app.motion = Motion::never();
            let mut canvas = hidden_canvas();
            let id = add_text(&mut app, "cargo clippy", 2);
            app.draw(&mut canvas).unwrap();
            app.handle(press(VK_T, true));
            app.handle(Event::Committed("work".to_owned()));
            app.draw(&mut canvas).unwrap();
            let field = app.anchor_of(&Action::Edit(Focus::Tag));
            for place in [(5.0, 5.0), (field.x + 9.0, field.y + 9.0)] {
                app.handle(Event::MouseMove(place.0, place.1));
                app.draw(&mut canvas).unwrap();
            }
            app.handle(press(VK_RETURN, false));
            assert_eq!(tags_of(&app, id), ["work"]);

            // Nor does it if it is only touched while it lies on another one.
            app.handle(Event::Committed("w".to_owned()));
            app.draw(&mut canvas).unwrap();
            let new = app.anchor_of(&Action::ToggleTag(app.tags[0].id, id));
            let chosen = |app: &App| app.menu.as_ref().unwrap().chosen();
            let first = chosen(&app);
            app.handle(Event::MouseMove(new.x + 30.0, new.y + 9.0));
            app.draw(&mut canvas).unwrap();
            assert_ne!(chosen(&app), first);
            app.handle(Event::Committed("o".to_owned()));
            for (x, is_first) in [(31.0, true), (33.0, true), (40.0, false)] {
                app.handle(Event::MouseMove(new.x + x, new.y + 9.0));
                app.draw(&mut canvas).unwrap();
                assert_eq!(chosen(&app) == first, is_first);
            }
            // From then on it chooses what it is on, however little it moves.
            for (y, is_first) in [(1.0, false), (-1.0, true), (1.0, false)] {
                app.handle(Event::MouseMove(new.x + 40.0, new.y + y));
                app.draw(&mut canvas).unwrap();
                assert_eq!(chosen(&app) == first, is_first);
            }
            // Within an item it only has to be drawn as long as it may still choose that.
            for _ in 0..2 {
                app.handle(Event::MouseMove(new.x + 40.0, new.y + 9.0));
                app.draw(&mut canvas).unwrap();
                app.handle(press(VK_UP, false));
                app.draw(&mut canvas).unwrap();
                let before = chosen(&app);
                for (x, is_drawn) in [(42.0, true), (60.0, true), (62.0, false)] {
                    app.dirty = false;
                    app.handle(Event::MouseMove(new.x + x, new.y + 9.0));
                    assert_eq!(app.dirty, is_drawn, "{x}");
                    app.draw(&mut canvas).unwrap();
                    assert!(x > 42.0 || chosen(&app) == before);
                }
                assert_ne!(chosen(&app), first);
            }
        });
    }

    #[test]
    fn a_menu_tells_that_its_entry_was_cleaned_up() {
        with_private_clipboard(|window| {
            let mut app = plain_app("app-tag-lost", window);
            add_text(&mut app, "other", 1);
            let tells = |app: &App| app.menu.as_ref().unwrap().only_tells(LOST);
            for (has_field, is_told) in [(true, true), (true, false), (false, true)] {
                let id = add_text(&mut app, "cargo clippy", 2);
                app.perform(if has_field {
                    Action::TagsMenu(id)
                } else {
                    Action::EntryMenu(id)
                });
                app.handle(Event::Committed("work".to_owned()));
                assert!(!tells(&app));
                app.store.delete(&[id]).unwrap();
                if is_told {
                    app.handle(Event::Refresh);
                    assert!(tells(&app));
                }
                // The keys are not suddenly for another entry, and no tag is left behind.
                app.handle(press(VK_RETURN, false));
                assert!(!app.closing && app.store.tags().unwrap().is_empty());
                assert!(tells(&app) && (app.focus == Some(Focus::Tag)) == has_field);
                app.close_menu();
            }

            // The page behind the menu goes back to the list, without its keys.
            let mut canvas = hidden_canvas();
            let id = add_text(&mut app, "cargo clippy", 2);
            app.perform(Action::OpenPreview(id));
            app.perform(Action::TagsMenu(id));
            app.store.delete(&[id]).unwrap();
            app.handle(Event::Refresh);
            app.draw(&mut canvas).unwrap();
            assert!(tells(&app) && app.view == View::List);
            assert_eq!(app.focus, Some(Focus::Tag));
            app.handle(press(VK_ESCAPE, false));
            assert_eq!(app.focus, Some(Focus::Search));

            // Nor does it have them behind a dialog without a field.
            let id = add_text(&mut app, "cargo clippy", 2);
            give_tag(&mut app, id, "work");
            app.perform(Action::OpenPreview(id));
            app.perform(Action::DeleteTag(app.tags[0].id));
            app.store.delete(&[id]).unwrap();
            app.handle(Event::Refresh);
            app.draw(&mut canvas).unwrap();
            app.handle(Event::Committed("xyz".to_owned()));
            assert!(app.view == View::List && app.search.is_empty());
            app.handle(press(VK_ESCAPE, false));
            assert_eq!(app.focus, Some(Focus::Search));
        });
    }

    #[test]
    fn a_key_that_is_held_acts_once_in_a_menu() {
        with_private_clipboard(|window| {
            let mut app = plain_app("app-tag-held", window);
            let id = add_text(&mut app, "cargo clippy", 2);
            app.perform(Action::TagsMenu(id));
            name_it(&mut app, "work");
            app.handle(held(VK_RETURN));
            assert_eq!(tags_of(&app, id), ["work"]);

            // The next menu does not take it for its own either.
            let hue = app.tags[0].hue;
            app.handle(press(VK_RIGHT, false));
            app.handle(held(VK_RIGHT));
            assert_eq!(app.tags[0].hue, hue);
            app.handle(press(VK_RIGHT, false));
            assert_eq!(app.tags[0].hue, hue.neighbor(1));
            app.close_menu();
            for key in [VK_APPS, VK_DOWN, VK_DOWN, VK_RETURN] {
                app.handle(press(key, false));
            }
            app.handle(held(VK_RETURN));
            assert_eq!(app.focus, Some(Focus::Tag));
            assert_eq!(tags_of(&app, id), ["work"]);

            // It does not confirm what the menu asks either.
            app.perform(Action::DeleteTag(app.tags[0].id));
            app.handle(held(VK_RETURN));
            assert_eq!((app.dialog.is_some(), app.tags.len()), (true, 1));
            app.handle(press(VK_RETURN, false));
            assert_eq!((app.dialog.is_some(), app.tags.len()), (false, 0));
        });
    }

    #[test]
    fn a_space_that_chooses_an_item_is_not_typed() {
        with_private_clipboard(|window| {
            let mut app = plain_app("app-tag-space", window);
            add_text(&mut app, "cargo clippy", 2);
            let space = |app: &mut App| {
                app.handle(press(VK_SPACE, false));
                app.handle(Event::Character(u16::from(b' ')));
            };
            for key in [VK_APPS, VK_DOWN, VK_DOWN] {
                app.handle(press(key, false));
            }
            space(&mut app);
            for _ in 0..2 {
                app.handle(held(VK_SPACE));
                app.handle(Event::Character(u16::from(b' ')));
            }
            assert_eq!(app.focus, Some(Focus::Tag));
            assert!(app.tag_search.is_empty());
            // In the field it is one.
            app.handle(Event::Committed("a".to_owned()));
            space(&mut app);
            app.handle(held(VK_SPACE));
            app.handle(Event::Character(u16::from(b' ')));
            assert_eq!(app.tag_search.text(), "a  ");
        });
    }

    #[test]
    fn an_entry_stays_chosen_when_its_tag_is_back() {
        with_private_clipboard(|window| {
            let mut app = plain_app("app-tag-chosen", window);
            let ids = ["a", "b", "c", "d"].map(|text| add_text(&mut app, text, 2));
            for id in ids {
                give_tag(&mut app, id, "work");
            }
            app.perform(Action::OnlyTag(app.tags[0].id));
            app.select_entry(ids[1]);
            assert!(app.selected > 0);
            app.handle(press(VK_T, true));
            app.handle(press(VK_RETURN, false));
            assert_eq!(app.shown.len(), 3);
            app.handle(press(VK_RETURN, false));
            assert_eq!(app.selected_entry().unwrap().id, ids[1]);
        });
    }

    #[test]
    fn what_is_being_composed_does_not_go_to_another_field() {
        with_private_clipboard(|window| {
            let mut app = plain_app("app-tag-composing", window);
            let id = add_text(&mut app, "cargo clippy", 2);
            app.perform(Action::TagsMenu(id));
            app.handle(Event::Composition("gong".to_owned()));
            assert!(app.composes && app.tag_search.composition == "gong");
            app.perform(Action::CloseMenu);
            assert!(!app.composes && app.tag_search.composition.is_empty());
            assert!(app.search.composition.is_empty());

            // A menu that opens meanwhile leaves nothing behind in the field of the page.
            app.handle(Event::Composition("gong".to_owned()));
            app.perform(Action::EntryMenu(id));
            assert!(!app.composes && app.search.composition.is_empty());

            // The editor measures its lines again without it.
            let mut canvas = hidden_canvas();
            app.close_menu();
            app.perform(Action::Change(id));
            app.handle(Event::Composition("gong".to_owned()));
            app.draw(&mut canvas).unwrap();
            let lacks_lines = |app: &App| app.editor.as_ref().unwrap().lacks_lines();
            assert!(app.composes && !lacks_lines(&app));
            app.set_focus(None);
            assert!(!app.composes && lacks_lines(&app));
        });
    }

    #[test]
    fn the_field_is_seen_again_with_the_first_of_many_tags() {
        with_private_clipboard(|window| {
            let mut app = plain_app("app-tag-many", window);
            app.motion = Motion::never();
            let mut canvas = hidden_canvas();
            let id = add_text(&mut app, "cargo clippy", 2);
            for number in 0..25 {
                app.store.add_tag(&format!("tag {number}")).unwrap();
            }
            app.load().unwrap();
            app.perform(Action::TagsMenu(id));
            app.draw(&mut canvas).unwrap();
            app.handle(press(VK_UP, false));
            assert!(app.menu.as_ref().unwrap().scroll > 0.0);
            app.handle(press(VK_DOWN, false));
            assert_eq!(app.menu.as_ref().unwrap().scroll, 0.0);
        });
    }

    #[test]
    fn a_tag_that_was_typed_can_be_changed_with_the_keys() {
        with_private_clipboard(|window| {
            let mut app = plain_app("app-tag-typed", window);
            let id = add_text(&mut app, "cargo clippy", 2);
            app.store.add_tag("work").unwrap();
            app.load().unwrap();
            app.perform(Action::TagsMenu(id));
            app.handle(Event::Committed("wor".to_owned()));
            // Within the text, the key moves the caret.
            app.handle(press(VK_LEFT, false));
            app.handle(press(VK_RIGHT, false));
            assert_eq!(app.focus, Some(Focus::Tag));
            app.handle(press(VK_RIGHT, false));
            assert_eq!(app.focus, Some(Focus::Search));
            assert!(app.menu.is_some());
        });
    }

    #[test]
    fn the_menu_of_tags_stays_in_place_while_less_is_found() {
        with_private_clipboard(|window| {
            let mut app = plain_app("app-tag-place", window);
            app.motion = Motion::never();
            let mut canvas = hidden_canvas();
            let id = add_text(&mut app, "cargo clippy", 2);
            for name in ["一", "二", "三", "四"] {
                app.store.add_tag(name).unwrap();
            }
            app.load().unwrap();
            let mut field = |app: &mut App| {
                app.draw(&mut canvas).unwrap();
                app.anchor_of(&Action::Edit(Focus::Tag))
            };
            // Below what it belongs to, and above it.
            for y in [100.0, 500.0] {
                let place = rect(300.0, y, 20.0, 20.0);
                app.open_contents(Contents::Tags(id), (place, place), Align::End);
                let before = field(&mut app);
                assert_eq!(before.y > y, y < 200.0);
                app.handle(Event::Committed("三".to_owned()));
                let count = app.menu.as_ref().unwrap().items.len();
                assert_eq!((count, field(&mut app)), (2, before));
            }
        });
    }

    #[test]
    fn a_menu_goes_back_into_its_button_alone() {
        with_private_clipboard(|window| {
            let mut app = glass_app("app-menu", window);
            let mut canvas = hidden_canvas();
            canvas
                .frame(Backdrop::Glass(26.0), |canvas| app.draw_list(canvas))
                .unwrap();
            let id = app.entries[0].id;
            app.perform(Action::EntryMenu(id));
            let button = app.menu.as_ref().unwrap().button;
            assert_eq!(button, app.anchor_of(&Action::EntryMenu(id)));
            for other in [Action::TogglePin(id), Action::ToggleFavorite(id)] {
                let other = app.anchor_of(&other);
                assert_eq!(button.intersect(&other).width, 0.0, "{button:?} {other:?}");
            }
        });
    }
}
