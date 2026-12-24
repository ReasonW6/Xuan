//! Searches the texts that are longer than their previews, on a thread of its own.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

use super::LOADED;
use super::list::file_name;
use super::loader::Archive;
use super::look::{Passage, lowercase};
use crate::store::{Entry, Format, Kind, PREVIEW_LENGTH, Store};
use crate::win::Result;

/// Bytes of the texts that stay in memory for the next search. The others are read again in parts.
const MOST_KEPT: usize = 64 << 20;
/// How long results wait for more of them, so that the list does not change with each one.
const PAUSE: Duration = Duration::from_millis(50);

/// The data to search if the preview of an entry does not have all of it.
pub fn long_format(entry: &Entry) -> Option<Format> {
    match entry.kind {
        Kind::Text | Kind::Link if entry.length > PREVIEW_LENGTH => Some(Format::Text),
        Kind::Files if entry.length > 20 => Some(Format::Files),
        _ => None,
    }
}

/// What was found in a long text.
#[derive(Default)]
pub struct Hit {
    /// Whether it has each of the terms.
    pub words: Vec<bool>,
    pub passage: Option<Passage>,
    pub file: Option<PathBuf>,
    /// Comes from the search before, until there is the result of this one.
    pub is_guess: bool,
}

impl Hit {
    fn new(terms: &[String]) -> Self {
        Self {
            words: vec![false; terms.len()],
            ..Self::default()
        }
    }

    /// Goes on with other terms than `before`. What was found stays as long as that is possible.
    pub fn carry_over(&mut self, before: &[String], terms: &[String]) {
        let known = || before.iter().zip(&self.words);
        let has = |term: &String| {
            let is_likely = known()
                .any(|(old, has)| *has && (old.contains(term.as_str()) || term.contains(old)));
            is_likely && !known().any(|(old, has)| !has && term.contains(old))
        };
        self.words = terms.iter().map(has).collect();
        self.is_guess = true;
    }
}

/// The file whose name has all of the terms, or else one of them.
pub fn find_file(files: &str, terms: &[String]) -> Option<PathBuf> {
    let has = |file: &&str, term: &String| {
        let name = file_name(Path::new(file)).to_lowercase();
        name.contains(term)
    };
    let mut lines = files.lines();
    let found = lines.find(|file| terms.iter().all(|term| has(file, term)));
    let found = found.or_else(|| {
        let mut lines = files.lines();
        lines.find(|file| terms.iter().any(|term| has(file, term)))
    });
    found.map(PathBuf::from)
}

/// Looks for the terms in a text that comes in parts.
struct Scan<'a> {
    terms: &'a [String],
    hit: Hit,
    /// The end of what was read. The next part may go on with a term or a character there.
    rest: Vec<u8>,
    /// Whether there was more than space until now, and whether some of it is not in `rest`.
    has_begun: bool,
    goes_back: bool,
}

impl<'a> Scan<'a> {
    fn new(terms: &'a [String]) -> Self {
        Self {
            terms,
            hit: Hit::new(terms),
            rest: Vec::new(),
            has_begun: false,
            goes_back: false,
        }
    }

    /// Returns whether it has to see more of the text.
    fn go_on(&mut self, part: &[u8], is_last: bool) -> bool {
        let mut rest = std::mem::take(&mut self.rest);
        rest.extend_from_slice(part);
        let end = if is_last {
            rest.len()
        } else {
            whole_characters(&rest)
        };
        let read = String::from_utf8_lossy(&rest[..end]);
        // Previews begin at the same place.
        let text = if self.has_begun {
            &read
        } else {
            read.trim_start()
        };
        self.has_begun |= !text.is_empty();
        self.look(text, &lowercase(text), is_last);
        if self.hit.passage.is_some() && self.hit.words.iter().all(|has| *has) {
            return false;
        }
        let start = end.saturating_sub(text.len());
        let mut kept = start.max(end.saturating_sub(2 * self.margin()));
        while kept < end && is_inside_character(rest[kept]) {
            kept += 1;
        }
        self.goes_back |= kept > start;
        rest.drain(..kept);
        self.rest = rest;
        true
    }

    /// More bytes than a passage has from the found term on.
    fn margin(&self) -> usize {
        4096 + 4 * self.terms.iter().map(String::len).max().unwrap_or(0)
    }

    fn look(&mut self, text: &str, lower: &str, is_last: bool) {
        let needs_place = self.hit.passage.is_none();
        let mut first = None;
        for (word, term) in self.hit.words.iter_mut().zip(self.terms) {
            if (needs_place || !*word)
                && let Some(place) = lower.find(term.as_str())
            {
                *word = true;
                let found = (place, term);
                first = Some(first.map_or(found, |first| found.min(first)));
            }
        }
        // What is near the end is found again, together with what follows it.
        if let Some((place, term)) = first.filter(|_| needs_place)
            && (is_last || place + self.margin() < lower.len())
        {
            self.hit.passage = Passage::new(text, lower, place, term);
            if let Some(passage) = &mut self.hit.passage {
                passage.is_late |= self.goes_back;
            }
        }
    }
}

fn is_inside_character(byte: u8) -> bool {
    byte & 0xC0 == 0x80
}

/// The length of `text` without a character that is cut off at its end.
fn whole_characters(text: &[u8]) -> usize {
    let mut last = text.len().saturating_sub(4)..text.len();
    let Some(start) = last.rfind(|at| !is_inside_character(text[*at])) else {
        return text.len();
    };
    let length = match text[start] {
        0xF0.. => 4,
        0xE0.. => 3,
        0xC0.. => 2,
        _ => 1,
    };
    if start + length > text.len() {
        start
    } else {
        text.len()
    }
}

/// A text that stays in memory.
struct Kept {
    text: String,
    /// `None` if that is the same.
    lower: Option<String>,
}

impl Kept {
    fn new(data: Vec<u8>) -> Self {
        let mut text = String::from_utf8(data)
            .unwrap_or_else(|error| String::from_utf8_lossy(error.as_bytes()).into_owned());
        // Previews begin at the same place.
        text.drain(..text.len() - text.trim_start().len());
        let lower = Some(lowercase(&text)).filter(|lower| *lower != text);
        Self { text, lower }
    }

    fn length(&self) -> usize {
        self.text.len() + self.lower.as_ref().map_or(0, String::len)
    }

    fn look(&self, format: Format, terms: &[String]) -> Hit {
        let lower = self.lower.as_ref().unwrap_or(&self.text);
        if format == Format::Files {
            return Hit {
                words: terms.iter().map(|term| lower.contains(term)).collect(),
                file: find_file(&self.text, terms),
                ..Hit::default()
            };
        }
        let mut scan = Scan::new(terms);
        scan.look(&self.text, lower, true);
        scan.hit
    }
}

struct Search {
    number: u64,
    terms: Vec<String>,
    entries: Vec<(i64, Format)>,
}

enum Order {
    Search(Search),
    /// The content of this entry has changed.
    Forget(i64),
    /// Nothing is searched for any more.
    Rest,
}

/// Results of the search with this number.
pub struct Found {
    pub number: u64,
    pub hits: Vec<(i64, Hit)>,
    pub is_complete: bool,
}

pub struct Searcher {
    orders: Sender<Order>,
    found: Receiver<Found>,
    /// The search that somebody waits for. The thread gives up any other.
    awaited: Arc<AtomicU64>,
}

impl Searcher {
    pub fn start(window: HWND, archive: Archive) -> Self {
        let (orders, queue) = channel();
        let (results, found) = channel();
        let awaited = Arc::new(AtomicU64::new(0));
        let worker = Worker {
            window: window.0 as isize,
            archive,
            results,
            awaited: awaited.clone(),
            kept: HashMap::new(),
        };
        std::thread::spawn(move || worker.work(queue));
        Self {
            orders,
            found,
            awaited,
        }
    }

    pub fn search(&self, number: u64, terms: Vec<String>, entries: Vec<(i64, Format)>) {
        self.awaited.store(number, Ordering::Relaxed);
        let _ = self.orders.send(Order::Search(Search {
            number,
            terms,
            entries,
        }));
    }

    pub fn forget(&self, entry: i64) {
        let _ = self.orders.send(Order::Forget(entry));
    }

    pub fn rest(&self) {
        self.awaited.store(0, Ordering::Relaxed);
        let _ = self.orders.send(Order::Rest);
    }

    /// Waits for results until then. Waiting for the channel would only end with a tick of the
    /// system, which can be 16 ms later.
    pub fn next(&self, until: Instant) -> Option<Found> {
        loop {
            match self.found.try_recv() {
                Ok(found) => return Some(found),
                Err(TryRecvError::Empty) if Instant::now() < until => {
                    std::thread::sleep(Duration::from_micros(300));
                }
                Err(_) => return None,
            }
        }
    }
}

struct Worker {
    window: isize,
    archive: Archive,
    results: Sender<Found>,
    awaited: Arc<AtomicU64>,
    kept: HashMap<i64, Kept>,
}

impl Worker {
    fn work(mut self, orders: Receiver<Order>) {
        for order in orders {
            match order {
                Order::Search(search) => {
                    let archive = self.archive.clone();
                    let result = archive.read(|store| {
                        self.search(store, &search);
                        Ok(())
                    });
                    if result.is_err() {
                        self.tell(search.number, Vec::new(), true);
                    }
                }
                Order::Forget(entry) => {
                    self.kept.remove(&entry);
                }
                Order::Rest => self.kept = HashMap::new(),
            }
        }
    }

    fn is_awaited(&self, search: &Search) -> bool {
        self.awaited.load(Ordering::Relaxed) == search.number
    }

    fn search(&mut self, store: &Store, search: &Search) {
        let mut hits = Vec::new();
        let mut told = Instant::now();
        for (entry, format) in &search.entries {
            let hit = self.look(store, *entry, *format, search);
            if !self.is_awaited(search) {
                return;
            }
            // Without its text there still is the preview.
            hits.push((*entry, hit.unwrap_or_else(|_| Hit::new(&search.terms))));
            if told.elapsed() > PAUSE {
                self.tell(search.number, std::mem::take(&mut hits), false);
                told = Instant::now();
            }
        }
        self.tell(search.number, hits, true);
    }

    fn look(&mut self, store: &Store, entry: i64, format: Format, search: &Search) -> Result<Hit> {
        if let Some(text) = self.kept.get(&entry) {
            return Ok(text.look(format, &search.terms));
        }
        let kept: usize = self.kept.values().map(Kept::length).sum();
        let length = store.length(entry, format)?.unwrap_or(0);
        let fits = kept + 2 * length <= MOST_KEPT;
        if fits || format == Format::Files {
            let text = Kept::new(store.payload(entry, format)?.unwrap_or_default());
            let hit = text.look(format, &search.terms);
            if fits {
                self.kept.insert(entry, text);
            }
            return Ok(hit);
        }
        let mut scan = Scan::new(&search.terms);
        let mut read = 0;
        store.read_parts(entry, format, |part, length| {
            read += part.len();
            self.is_awaited(search) && scan.go_on(part, read >= length)
        })?;
        Ok(scan.hit)
    }

    fn tell(&self, number: u64, hits: Vec<(i64, Hit)>, is_complete: bool) {
        let found = Found {
            number,
            hits,
            is_complete,
        };
        if self.results.send(found).is_ok() {
            let window = Some(HWND(self.window as *mut _));
            unsafe {
                let _ = PostMessageW(window, LOADED, WPARAM(0), LPARAM(0));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clipboard::Content;
    use crate::store::Limit;
    use crate::win::test_dir;

    fn terms(words: &str) -> Vec<String> {
        words.split_whitespace().map(str::to_owned).collect()
    }

    /// What is found if the text comes in parts of this length.
    fn scan(text: &str, words: &str, length: usize) -> (Vec<bool>, Option<(String, bool, bool)>) {
        let words = terms(words);
        let mut scan = Scan::new(&words);
        let mut parts = text.as_bytes().chunks(length).peekable();
        while let Some(part) = parts.next() {
            if !scan.go_on(part, parts.peek().is_none()) {
                break;
            }
        }
        let passage = scan.hit.passage;
        let passage = passage.map(|found| (found.text, found.is_late, found.goes_on));
        (scan.hit.words, passage)
    }

    #[test]
    fn a_text_in_parts_has_what_the_whole_one_has() {
        let filling = "Ein Straßenschild, 一些文字 and more 🎉\n".repeat(700);
        for text in [
            format!("  \r\n {filling}Here is the ÄPFEL needle{filling}"),
            format!("{filling}needle"),
            format!("{}needle and äpfel", " ".repeat(30_000)),
            format!("needle{filling}{filling}äpfel {filling}"),
            filling.clone(),
            "needle".to_owned(),
        ] {
            for words in [
                "needle",
                "äpfel",
                "äpfel needle",
                "more 🎉",
                "nothing",
                "nothing 文字",
            ] {
                let whole = Kept::new(text.clone().into_bytes()).look(Format::Text, &terms(words));
                let passage = whole.passage;
                let passage = passage.map(|found| (found.text, found.is_late, found.goes_on));
                for length in [1 << 20, 20_011, 997, 101] {
                    let found = scan(&text, words, length);
                    assert_eq!(found, (whole.words.clone(), passage.clone()), "{words}");
                }
            }
        }
    }

    #[test]
    fn what_was_found_stays_until_the_next_search_knows_better() {
        let carried = |before: &str, words: &[bool], now: &str| {
            let mut hit = Hit {
                words: words.to_vec(),
                ..Hit::default()
            };
            hit.carry_over(&terms(before), &terms(now));
            assert!(hit.is_guess);
            hit.words
        };
        assert_eq!(carried("app", &[true], "apple"), [true]);
        assert_eq!(carried("app", &[false], "apple"), [false]);
        assert_eq!(carried("apple", &[true], "app"), [true]);
        // It may or may not be there.
        assert_eq!(carried("apple", &[false], "app"), [false]);
        assert_eq!(carried("app pie", &[true, false], "app"), [true]);
        assert_eq!(carried("app", &[true], "app pie"), [true, false]);
        assert_eq!(carried("app", &[true], "pear"), [false]);
    }

    fn collect(searcher: &Searcher, number: u64) -> HashMap<i64, Vec<bool>> {
        let mut words = HashMap::new();
        loop {
            let found = searcher
                .next(Instant::now() + Duration::from_secs(20))
                .unwrap();
            if found.number == number {
                words.extend(found.hits.into_iter().map(|(id, hit)| (id, hit.words)));
                if found.is_complete {
                    return words;
                }
            }
        }
    }

    #[test]
    fn a_new_search_takes_the_place_of_the_one_before() {
        let directory = test_dir("search-thread");
        let mut store = Store::open(&directory).unwrap();
        let limit = Limit {
            count: 500,
            bytes: 1 << 30,
        };
        let mut add = |text: String, time| {
            let content = Content {
                text: Some(text),
                ..Default::default()
            };
            let entry = content.into_entry(store.key()).unwrap().unwrap();
            store.add(&entry, None, time, limit).unwrap().unwrap()
        };
        let filling = "some text\n".repeat(200);
        let first = add(format!("{filling}first"), 1);
        let second = add(format!("{filling}second"), 2);
        let entries = vec![(second, Format::Text), (first, Format::Text)];
        let searcher = Searcher::start(HWND::default(), Archive::new(&directory));
        searcher.search(1, terms("text"), entries.clone());
        searcher.search(2, terms("first"), entries.clone());
        let words = collect(&searcher, 2);
        assert_eq!(
            (&words[&first], &words[&second]),
            (&vec![true], &vec![false])
        );

        // Texts stay in memory until they change.
        store.delete(&[first]).unwrap();
        searcher.search(3, terms("first"), entries.clone());
        assert_eq!(collect(&searcher, 3)[&first], [true]);
        searcher.forget(first);
        searcher.search(4, terms("first"), entries);
        assert_eq!(collect(&searcher, 4)[&first], [false]);
    }
}
