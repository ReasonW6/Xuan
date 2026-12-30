//! Several entries at once: which ones are chosen, and what can be done with them.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use super::app::{Action, App, View};
use super::canvas::{Align, Canvas, Style, rect};
use super::html;
use super::icons::Icon;
use super::list::local_time;
use super::look::is_code;
use super::overlay::{Contents, LOST, MenuItem};
use crate::clipboard::Content;
use crate::lend::{self, Lent};
use crate::store::{Entry, Format, Kind, Store};
use crate::system;
use crate::win::{self, Result};

/// Width of the buttons in the bar.
const BUTTON: f32 = 30.0;
/// What the files are called that pictures and texts get, before the time when they were copied.
const PICTURE: &str = "图片";
const TEXT: &str = "文本";

fn is_text(entry: &Entry) -> bool {
    matches!(entry.kind, Kind::Text | Kind::Link)
}

/// Entries that are loaded together. It knows all that is needed for that, so another thread can do
/// it.
pub struct Bundle {
    /// In this order.
    parts: Vec<Part>,
    form: Form,
}

struct Part {
    entry: i64,
    /// When it was copied.
    time: i64,
    kind: Kind,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Form {
    /// One text with its formatting.
    Whole,
    /// Texts as lines without formatting, and files as their paths.
    Lines,
    /// Texts get files of their own here, because a program takes either files or text.
    Files,
}

/// What was loaded, with the files that were written for it. They are deleted with this, unless a
/// program may have them.
#[derive(Default)]
pub struct Gathered {
    pub content: Content,
    lent: Vec<Lent>,
}

impl Gathered {
    /// A program has got it, or could have.
    pub fn keep(self) -> Content {
        self.lent.into_iter().for_each(Lent::keep);
        self.content
    }
}

impl Bundle {
    pub fn load(&self, store: &Store) -> Result<Gathered> {
        let Gathered {
            mut content,
            mut lent,
        } = Gathered::default();
        let mut lines = Vec::new();
        for part in &self.parts {
            if self.form == Form::Files {
                for file in files_of(store, part, &mut lent)? {
                    if !content.files.contains(&file) {
                        content.files.push(file);
                    }
                }
                continue;
            }
            let loaded = Content::load(store, part.entry, self.form == Form::Lines)?.ok_or(LOST)?;
            if self.form == Form::Whole {
                return Ok(Gathered {
                    content: loaded,
                    lent,
                });
            }
            // What was copied as a whole line brings its end with it.
            let text = loaded.text.ok_or(LOST)?;
            lines.push(text.trim_end_matches(['\r', '\n']).to_owned());
        }
        if self.form == Form::Lines {
            content.text = Some(lines.join("\r\n"));
        }
        // For those that were written since the first.
        if lent.len() > 1 {
            tell_lent();
        }
        Ok(Gathered { content, lent })
    }
}

/// The files of an entry, or a new one for a text or a picture that has none.
fn files_of(store: &Store, part: &Part, lent: &mut Vec<Lent>) -> Result<Vec<PathBuf>> {
    let time = local_time(part.time);
    let named = |kind: &str| {
        format!(
            "{kind} {}-{:02}-{:02} {:02}.{:02}.{:02}",
            time.wYear, time.wMonth, time.wDay, time.wHour, time.wMinute, time.wSecond
        )
    };
    if matches!(part.kind, Kind::Text | Kind::Link) {
        let new = write_text(store, part, &named(TEXT))?;
        return Ok(vec![lend_to(lent, new)]);
    }
    let content = Content {
        files: Content::load_files(store, part.entry)?,
        ..Default::default()
    };
    if content.has_missing_files() {
        return Err("有原文件已移动或删除".into());
    }
    if !content.files.is_empty() {
        return Ok(content.files);
    }
    let picture = store.picture(part.entry)?.ok_or(LOST)?;
    let new = lend::write_picture(&named(PICTURE), &picture)?;
    Ok(vec![lend_to(lent, new)])
}

/// Writes a text into the kind of file that keeps its formatting, if that means anything.
fn write_text(store: &Store, part: &Part, name: &str) -> Result<Lent> {
    let load = |format| store.payload(part.entry, format);
    let load_text = || -> Result<Vec<u8>> { Ok(load(Format::Text)?.ok_or(LOST)?) };
    // Browsers copy addresses with emphasis that says nothing.
    if part.kind == Kind::Link {
        return lend::write_text(name, &load_text()?);
    }
    // Programs for documents provide this, and it needs nothing beside it.
    let rtf = load(Format::Rtf)?;
    if let Some(rtf) = rtf.filter(|rtf| rtf.starts_with(b"{\\rtf")) {
        return lend::write_rtf(name, &rtf);
    }
    if let Some(html) = load(Format::Html)? {
        // Some programs provide HTML that contains nothing readable.
        let is_readable = !html::parse(&html).text.trim().is_empty();
        // Editors copy code as HTML too, but nobody wants code as a page.
        if is_readable && !is_code(&String::from_utf8_lossy(&load_text()?)) {
            return lend::write_page(name, html::page(&html));
        }
    }
    lend::write_text(name, &load_text()?)
}

/// Lets the background process delete later what is there now.
fn tell_lent() {
    // A test must not tell the Xuan of the user, which another thread would find.
    if !cfg!(test) {
        system::tell_daemon(system::LENT, 0, 0);
    }
}

/// Adds a file to the others.
fn lend_to(all: &mut Vec<Lent>, new: Lent) -> PathBuf {
    // At once, because this process may be stopped before it knows what comes of the rest.
    if all.is_empty() {
        tell_lent();
    }
    let file = new.file().to_owned();
    all.push(new);
    file
}

impl App {
    pub fn is_marking(&self) -> bool {
        !self.marked.is_empty()
    }

    /// Where an entry is among those that are chosen, which is the order in which they are pasted.
    pub fn mark_of(&self, entry: i64) -> Option<usize> {
        self.marked.iter().position(|id| *id == entry)
    }

    /// What a click on something means while these keys are held.
    pub fn meaning_of(&self, action: Action, control: bool, shift: bool) -> Action {
        match action {
            // In a menu and in the preview, it is a button.
            Action::Paste(id) if self.view == View::List && self.menu.is_none() => {
                if shift {
                    Action::MarkTo(id)
                } else if control || self.is_marking() {
                    Action::Mark(id)
                } else {
                    Action::Paste(id)
                }
            }
            action => action,
        }
    }

    /// Chooses one more entry, or this one not any more.
    pub fn mark(&mut self, id: i64) {
        // The others are in the list.
        if self.view == View::Preview {
            self.perform(Action::Back);
        }
        match self.mark_of(id) {
            Some(place) => {
                self.marked.remove(place);
            }
            None => self.marked.push(id),
        }
        self.select_entry(id);
    }

    /// Chooses everything from the selected entry up to this one.
    pub fn mark_to(&mut self, id: i64) {
        let from = self.selected;
        self.select_entry(id);
        let to = self.selected;
        let between: Vec<usize> = if from <= to {
            (from..=to).collect()
        } else {
            (to..=from).rev().collect()
        };
        for index in between {
            self.mark_place(index);
        }
    }

    fn mark_place(&mut self, index: usize) {
        let entry = self.shown.get(index).map(|index| self.entries[*index].id);
        if let Some(id) = entry.filter(|id| self.mark_of(*id).is_none()) {
            self.marked.push(id);
        }
    }

    /// Goes on to the next entry and chooses that as well. Going back takes the last one away.
    pub fn mark_next(&mut self, is_down: bool) {
        let from = self.selected;
        let to = if is_down {
            (from + 1).min(self.shown.len().saturating_sub(1))
        } else {
            from.saturating_sub(1)
        };
        let id = |index: usize| self.shown.get(index).map(|index| self.entries[*index].id);
        let goes_back = to != from
            && id(from).is_some()
            && id(from) == self.marked.last().copied()
            && id(to).is_some_and(|id| self.mark_of(id).is_some());
        if goes_back {
            self.marked.pop();
        } else {
            self.mark_place(from);
            self.mark_place(to);
        }
        self.select(to);
    }

    pub fn mark_all(&mut self) {
        let known: HashSet<i64> = self.marked.iter().copied().collect();
        let shown = self.shown.iter().map(|index| self.entries[*index].id);
        let new: Vec<i64> = shown.filter(|id| !known.contains(id)).collect();
        self.marked.extend(new);
    }

    /// These entries in this order, but for those that are gone.
    pub fn entries_of(&self, ids: &[i64]) -> Vec<&Entry> {
        let wanted: HashSet<i64> = ids.iter().copied().collect();
        let there = self.entries.iter().filter(|it| wanted.contains(&it.id));
        let there: HashMap<i64, &Entry> = there.map(|entry| (entry.id, entry)).collect();
        ids.iter().filter_map(|id| there.get(id).copied()).collect()
    }

    fn marked_entries(&self) -> impl Iterator<Item = &Entry> {
        self.entries_of(&self.marked).into_iter()
    }

    /// Why these cannot be pasted together.
    fn obstacle(&self, entries: &[i64], plain: bool) -> Option<&'static str> {
        let entries = self.entries_of(entries);
        let entries = || entries.iter().copied();
        let has_words = |entry: &Entry| is_text(entry) || !entry.preview.is_empty();
        let have_words = entries().all(has_words);
        if plain {
            return (!have_words).then_some("图片没有文字，不能粘贴为纯文本");
        }
        let is_mixed = entries().any(is_text) && !entries().all(is_text);
        is_mixed.then_some(if have_words {
            "文字和文件不能一起粘贴，按 Shift+Enter 粘贴文字和路径"
        } else {
            "文字和图片不能一起粘贴"
        })
    }

    /// What is needed to load these together.
    fn bundle(&self, entries: &[i64], plain: bool) -> Bundle {
        let entries = self.entries_of(entries);
        let are_texts = entries.iter().all(|entry| is_text(entry));
        let part = |entry: &&Entry| Part {
            entry: entry.id,
            time: entry.time,
            kind: entry.kind,
        };
        Bundle {
            form: if plain || are_texts {
                Form::Lines
            } else {
                Form::Files
            },
            parts: entries.iter().map(part).collect(),
        }
    }

    /// What is dragged out of the panel together with this entry: all that are chosen, if it is one
    /// of them.
    pub fn dragged(&self, id: i64) -> Bundle {
        if self.mark_of(id).is_some() && self.marked.len() > 1 {
            return self.bundle(&self.marked, false);
        }
        let mut bundle = self.bundle(&[id], false);
        if bundle.form == Form::Lines {
            bundle.form = Form::Whole;
        }
        bundle
    }

    pub fn paste_marked(&mut self, plain: bool) {
        // They stay chosen if that fails, because their order is some work.
        if let [id] = self.marked[..] {
            if self.paste(id, plain) {
                self.marked.clear();
            }
            return;
        }
        // The background process may have cleaned all of them up.
        if self.marked.is_empty() {
            return;
        }
        // Said before the panel is gone.
        if let Some(obstacle) = self.obstacle(&self.marked, plain) {
            return self.notify(obstacle);
        }
        let bundle = self.bundle(&self.marked, plain);
        self.hide_to_paste();
        system::complete_last_copy();
        match bundle.load(&self.store) {
            Ok(gathered) => {
                if self.paste_content(&gathered.content, None) {
                    gathered.keep();
                    self.marked.clear();
                }
            }
            Err(error) => self.stay(error.to_string()),
        }
    }

    pub fn delete_marked(&mut self) {
        let marked = std::mem::take(&mut self.marked);
        if marked.is_empty() {
            return;
        }
        let count = marked.len();
        if !self.delete(&marked, format!("已删除 {count} 条")) {
            self.marked = marked;
        }
    }

    /// Does something to all of them, or undoes it if that was done to all of them already.
    fn change_marked(
        &mut self,
        is_done: impl Fn(&Entry) -> bool,
        change: impl Fn(&Self, i64, bool) -> Result<()>,
    ) {
        let selected = self.selected_entry().map(|entry| entry.id);
        let done = !self.marked_entries().all(is_done);
        let result = self.store.together(|| {
            self.marked.iter().try_for_each(|id| {
                // Another process may have deleted it.
                match self.store.has_entry(*id)? {
                    true => change(self, *id, done),
                    false => Ok(()),
                }
            })
        });
        let result = result.and(self.load());
        self.report(result);
        // It may be somewhere else in the list now.
        if let Some(selected) = selected {
            self.select_entry(selected);
        }
        self.refresh_menu();
    }

    pub fn favorite_marked(&mut self) {
        self.change_marked(
            |entry| entry.favorite,
            |app, id, on| app.store.set_favorite(id, on),
        );
    }

    pub fn pin_marked(&mut self) {
        self.change_marked(
            |entry| entry.pinned,
            |app, id, on| app.store.set_pinned(id, on, win::now_ms()),
        );
        self.reveal_selection = true;
    }

    pub fn group_marked(&mut self, group: i64) {
        self.change_marked(
            |entry| entry.groups.contains(&group),
            |app, id, on| app.store.set_member(group, id, on),
        );
    }

    pub fn tag_marked(&mut self, tag: i64) {
        self.change_marked(
            |entry| entry.tags.contains(&tag),
            |app, id, on| app.store.set_tagged(tag, id, on),
        );
    }

    pub fn open_marked_menu(&mut self) {
        let button = self.anchor_of(&Action::MarkedMenu);
        self.open_contents(Contents::Marked, (button, button), Align::End);
    }

    pub fn marked_menu(&self) -> Vec<MenuItem> {
        let entries: Vec<&Entry> = self.marked_entries().collect();
        if entries.is_empty() {
            return vec![MenuItem::title("已选的条目已经不在了")];
        }
        let all = |is_done: &dyn Fn(&Entry) -> bool| entries.iter().all(|entry| is_done(entry));
        let paste = MenuItem::new("一起粘贴", Action::PasteMarked(false));
        let plain = MenuItem::new("一起粘贴为纯文本", Action::PasteMarked(true));
        let mut items = vec![
            paste.icon(Icon::Paste).hint("Enter"),
            plain.icon(Icon::PlainText).hint("Shift+Enter"),
            MenuItem::separator(),
        ];
        if !self.groups.is_empty() {
            items.push(MenuItem::title("加入分组"));
        }
        for group in &self.groups {
            let item = MenuItem::new(&group.name, Action::GroupMarked(group.id));
            items.push(item.switch(all(&|entry| entry.groups.contains(&group.id))));
        }
        let new = MenuItem::new("加入新分组…", Action::NewGroupOfMarked);
        items.push(new.icon(Icon::Add));
        if !self.tags.is_empty() {
            items.push(MenuItem::separator());
            items.push(MenuItem::title("标签"));
        }
        for tag in &self.tags {
            let item = MenuItem::new(&tag.name, Action::TagMarked(tag.id));
            let item = item.switch(all(&|entry| entry.tags.contains(&tag.id)));
            items.push(item.dot(self.theme.tag(tag.hue).dot));
        }
        items
    }

    /// Takes the place of the tabs while entries are chosen.
    pub fn draw_marked_bar(&mut self, canvas: &mut Canvas, appear: f32) {
        let theme = self.theme;
        let row = self.frame.tabs();
        let opacity = canvas.opacity;
        canvas.opacity *= appear;
        // What lies below glass can be dark or bright, so the bar covers it like the slip of a tab.
        let (fill, color) = if theme.glass {
            theme.chosen_tab()
        } else {
            (theme.tinted, theme.accent)
        };
        let round = if theme.fluent {
            theme.round
        } else {
            row.height / 2.0
        };
        canvas.fill(row, round, fill);
        let text = format!("已选 {} 项", self.marked.len());
        let line = rect(row.x + 14.0, row.y, 160.0, row.height);
        canvas.text(&text, Style::LabelMedium, line, Align::Start, color);
        let are_favorites = self.marked_entries().all(|entry| entry.favorite);
        let favorite = if are_favorites {
            "取消收藏\tCtrl+D"
        } else {
            "收藏\tCtrl+D"
        };
        let buttons = [
            (Icon::Close, "取消选择\tEsc", Action::UnmarkAll),
            (Icon::Delete, "删除\tDelete", Action::DeleteMarked),
            (Icon::Tag, "分组和标签\tCtrl+T", Action::MarkedMenu),
            (Icon::Star, favorite, Action::FavoriteMarked),
            (Icon::Paste, "一起粘贴\tEnter", Action::PasteMarked(false)),
        ];
        let mut x = row.right() - 6.0;
        for (icon, tip, action) in buttons {
            x -= BUTTON;
            let area = rect(x, row.y, BUTTON, row.height);
            self.draw_icon_button(canvas, "marked", area, icon, tip, action);
        }
        canvas.opacity = opacity;
    }
}
