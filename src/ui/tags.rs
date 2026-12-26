//! Tags: the menu in which an entry gets them, and the one in which they are changed.

use super::app::{Action, App, Filter, Focus};
use super::canvas::Align;
use super::field::Field;
use super::icons::Icon;
use super::overlay::{Contents, LOST, MenuItem};
use crate::store::{Hue, Tag};

pub fn name_of(hue: Hue) -> &'static str {
    match hue {
        Hue::Sage => "豆绿",
        Hue::Apricot => "杏橙",
        Hue::Lavender => "藤紫",
        Hue::Teal => "青瓷",
        Hue::Rose => "浅粉",
        Hue::Sky => "天蓝",
        Hue::Sand => "沙黄",
        Hue::Mauve => "藕荷",
    }
}

/// The name of a tag as it is stored. The sign is shown before it anyway.
pub fn clean_name(text: &str) -> String {
    let is_before = |sign: char| sign.is_whitespace() || matches!(sign, '#' | '＃');
    text.trim_start_matches(is_before).trim_end().to_owned()
}

/// What is searched for in the names of tags. The sign can be typed in full width as well.
pub fn tag_terms(terms: &[String]) -> Vec<String> {
    let clean = |term: &String| match term.strip_prefix('＃') {
        Some(name) => format!("#{name}"),
        None => term.clone(),
    };
    terms.iter().map(clean).collect()
}

impl App {
    pub fn tag(&self, id: i64) -> Option<&Tag> {
        self.tags.iter().find(|tag| tag.id == id)
    }

    pub fn tag_name(&self, id: i64) -> String {
        self.tag(id)
            .map_or_else(String::new, |tag| tag.name.clone())
    }

    /// Takes the place of the menu of this entry if that is open.
    pub fn open_tags_menu(&mut self, id: i64) {
        let menu = self.menu.as_ref();
        if menu.is_some_and(|menu| menu.owner == Some(id)) {
            return self.turn_menu(Contents::Tags(id));
        }
        self.select_entry(id);
        let button = self.anchor_of(&Action::EntryMenu(id));
        let place = (self.up_to_margin(button), button);
        self.open_contents(Contents::Tags(id), place, Align::End);
    }

    /// The tags that have what is typed in their names. If none is called like that, it can become
    /// one. The first item is what Enter does: it gives the best tag to the entry, and takes one away
    /// only if that has exactly this name.
    pub fn tags_menu(&self, id: i64) -> Vec<MenuItem> {
        let Some(entry) = self.entry(id) else {
            return vec![MenuItem::field(), MenuItem::title(LOST)];
        };
        let name = clean_name(&self.tag_search.text());
        let wanted = name.to_lowercase();
        const SAME: u8 = 0;
        const NEW: u8 = 3;
        let rank = |tag: &Tag| {
            let name = tag.name.to_lowercase();
            match name.find(&wanted)? {
                _ if name == wanted || wanted.is_empty() => Some(SAME),
                _ if entry.tags.contains(&tag.id) => Some(NEW + 1),
                0 => Some(1),
                _ => Some(2),
            }
        };
        let mut items = Vec::new();
        for tag in &self.tags {
            let Some(rank) = rank(tag) else { continue };
            let item = MenuItem::new(&tag.name, Action::ToggleTag(tag.id, id));
            let item = item.switch(entry.tags.contains(&tag.id));
            let more = Action::TagMenu(tag.id, Some(id));
            let color = self.theme.tag(tag.hue).dot;
            items.push((rank, item.dot(color).more(more)));
        }
        if !name.is_empty() && items.iter().all(|(rank, _)| *rank != SAME) {
            // In the color that it is going to have.
            let color = self.theme.tag(Hue::for_new(&self.tags)).dot;
            let new = MenuItem::new(&format!("新建“{name}”"), Action::NewTag(id));
            items.push((NEW, new.icon(Icon::Add).dot(color)));
        }
        if items.is_empty() {
            items.push((NEW, MenuItem::title("输入名称，按 Enter 新建")));
        }
        items.sort_by_key(|(rank, _)| *rank);
        let items = items.into_iter().map(|(_, item)| item);
        std::iter::once(MenuItem::field()).chain(items).collect()
    }

    /// What can be done with a tag, and with the entry on which it was chosen.
    pub fn tag_menu(&self, id: i64, entry: Option<i64>) -> Vec<MenuItem> {
        let Some(tag) = self.tag(id) else {
            return Vec::new();
        };
        let title = MenuItem::title(&format!("#{}", tag.name));
        let mut items = vec![title, MenuItem::hues(id, tag.hue), MenuItem::separator()];
        let label = if self.filter == Filter::Tag(id) {
            "显示全部条目"
        } else {
            "只看这个标签"
        };
        items.push(MenuItem::new(label, Action::OnlyTag(id)).icon(Icon::Tag));
        let entry = entry.and_then(|entry| self.entry(entry));
        if let Some(entry) = entry.filter(|entry| entry.tags.contains(&id)) {
            let remove = MenuItem::new("从条目上取下", Action::ToggleTag(id, entry.id));
            items.push(remove.icon(Icon::Close));
        }
        items.push(MenuItem::new("重命名…", Action::RenameTag(id)).icon(Icon::Change));
        let delete = MenuItem::new("删除标签…", Action::DeleteTag(id));
        items.push(delete.icon(Icon::Delete).danger());
        items
    }

    /// Shows what has a tag, or everything again.
    pub fn show_only(&mut self, tag: i64) {
        let filter = if self.filter == Filter::Tag(tag) {
            Filter::All
        } else {
            Filter::Tag(tag)
        };
        self.perform(Action::Show(filter));
    }

    /// Another name was typed in the menu of tags.
    pub fn find_tags(&mut self) {
        self.refresh_menu();
        self.choose_first_item();
    }

    /// Makes the tag that was typed and gives it to an entry.
    pub fn add_typed_tag(&mut self, entry: i64) {
        let name = clean_name(&self.tag_search.text());
        if name.is_empty() {
            return;
        }
        let tag = self.store.has_entry(entry).and_then(|is_there| {
            // Without the entry there would be a tag that nothing has.
            let tag = is_there.then(|| self.store.add_tag(&name)).transpose()?;
            if let Some(tag) = tag {
                self.store.set_tagged(tag, entry, true)?;
            }
            self.load()?;
            Ok(tag)
        });
        match tag {
            // The menu tells it.
            Ok(None) => {}
            Ok(Some(tag)) => {
                self.select_entry(entry);
                self.go_on_after(tag);
            }
            Err(error) => self.report(Err(error)),
        }
    }

    pub fn toggle_tag(&mut self, tag: i64, entry: i64) {
        let has_it = |entry: &crate::store::Entry| entry.tags.contains(&tag);
        let tagged = self.entry(entry).is_some_and(has_it);
        let result = self.store.set_tagged(tag, entry, !tagged);
        let result = result.and_then(|()| self.load());
        self.report(result);
        // It can be back in a list that shows only what has this tag.
        self.select_entry(entry);
        self.go_on_after(tag);
    }

    /// Another name can be typed at once. The last tag stays chosen, so that the same key takes it
    /// away again.
    fn go_on_after(&mut self, tag: i64) {
        let is_open = self.focus == Some(Focus::Tag);
        if is_open && !self.tag_search.is_empty() {
            self.stop_composing();
            self.tag_search = Field::default();
            self.refresh_menu();
            self.choose_first_item();
        } else {
            self.refresh_menu();
        }
        if is_open {
            self.choose_tag(tag);
        }
    }

    pub fn paint_tag(&mut self, tag: i64, hue: Hue) {
        let result = self.store.set_hue(tag, hue).and_then(|()| self.load());
        self.report(result);
        self.refresh_menu();
    }
}
