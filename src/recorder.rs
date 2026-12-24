//! Recording copies and performing sequential pastes, strictly one after another.
//!
//! One thread takes every copy off the clipboard as soon as it is announced, because the next one
//! replaces it. Another one does what takes longer.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, PostMessageW};

use crate::clipboard::{self, Content, Origin};
use crate::crypt::Fingerprint;
use crate::hint::Hint;
use crate::paste;
use crate::round::Round;
use crate::settings::{Home, Settings};
use crate::store::{Format, NewEntry, Store};
use crate::system::{HINT, refresh_panel};
use crate::win::{self, Lock, Result, now_ms};

/// How long the target gets to fetch a pasted entry before the last copy returns to the clipboard.
const RESTORE_DELAY: Duration = Duration::from_millis(700);
/// Held while reading or writing the history, so it can be moved to another folder safely.
pub const STORE_LOCK: &str = "Local\\XuanStore";
/// How long the user has to rest after a copy before a program is asked for what takes it long.
const REST: Duration = Duration::from_secs(2);
/// How long a program gets to hand over its last copy when Xuan ends.
const ENDING: Duration = Duration::from_secs(2);

/// Who has changed the clipboard.
pub struct Source {
    /// If that is known.
    program: Option<PathBuf>,
    origin: Origin,
}

impl Source {
    pub fn find(program: impl FnOnce() -> Option<PathBuf>) -> Self {
        // In this order. If another program copies in between, both do not belong together, and
        // that is noticed.
        let origin = Origin::now();
        Self {
            program: program(),
            origin,
        }
    }
}

pub enum Job {
    /// The clipboard changed.
    Copied(Source),
    /// The user has turned away from the program that copied. What it still has to provide can be
    /// asked for now, and may soon be gone.
    TurnedAway,
    PasteNext,
    Settings(Settings),
    Stop,
}

/// A copy as it was found on the clipboard.
struct Copied {
    /// Counts the copies.
    number: u64,
    content: Content,
    /// Formats that follow in tasks of their own.
    later: Vec<Format>,
    program: Option<PathBuf>,
    time: i64,
}

/// What is left to do after the clipboard was read.
enum Task {
    Record(Copied),
    /// One of the formats that a copy with this number was recorded without.
    Attach(u64, Format, Vec<u8>),
    /// Nothing more follows for the copy with this number.
    Complete(u64),
    PasteNext,
    Settings(Settings),
    Stop,
}

pub struct Recorder {
    jobs: Sender<Job>,
    /// The number of the last copy as long as the history does not have all of its formats, or zero.
    incomplete: Arc<AtomicU64>,
    /// Whether the worker writes to the history.
    records: Arc<AtomicBool>,
    /// The listener and the worker.
    threads: [JoinHandle<()>; 2],
}

impl Recorder {
    /// `window` belongs to this process and receives the hints.
    pub fn start(home: Home, settings: Settings, window: HWND) -> Self {
        let (jobs, queue) = channel();
        let (tasks, work) = channel();
        let taken = Arc::new(AtomicU32::new(0));
        let incomplete = Arc::new(AtomicU64::new(0));
        let listener = Listener::new(settings.clone(), taken.clone(), incomplete.clone());
        let listener = std::thread::spawn(move || listener.run(&queue, &tasks));
        let window = window.0 as isize;
        let is_incomplete = incomplete.clone();
        let records = Arc::new(AtomicBool::new(false));
        let is_recording = records.clone();
        let worker = std::thread::spawn(move || {
            win::initialize_com();
            let window = HWND(window as *mut _);
            Worker {
                home,
                settings,
                window,
                round: Round::default(),
                pending: None,
                awaits: None,
                program: None,
                taken,
                incomplete: is_incomplete,
                records: is_recording,
            }
            .run(&work);
        });
        Self {
            jobs,
            incomplete,
            records,
            threads: [listener, worker],
        }
    }

    pub fn send(&self, job: Job) {
        let _ = self.jobs.send(job);
    }

    /// Whether the history does not have all formats of the last copy yet. Then somebody waits for
    /// them, so they are read now.
    pub fn completes_last_copy(&self) -> bool {
        let is_incomplete = self.incomplete.load(Ordering::Acquire) != 0;
        if is_incomplete {
            self.send(Job::TurnedAway);
        }
        is_incomplete
    }

    /// Waits until the history has them, as long as a program gets for that at the end.
    pub fn await_last_copy(&self) {
        let start = Instant::now();
        while self.completes_last_copy() && start.elapsed() < ENDING {
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Lets the threads do what is left and end.
    pub fn stop(self) {
        self.send(Job::Stop);
        await_end(&self.threads, &self.records, ENDING);
    }
}

/// Waits for the threads, but no longer than `limit` for a program that does not hand over what it
/// has copied. They end with the process then. What they have read already gets into the history,
/// however long that takes.
fn await_end(threads: &[JoinHandle<()>], records: &AtomicBool, limit: Duration) {
    /// Longer than from one task to the next.
    const PAUSE: Duration = Duration::from_millis(100);
    let start = Instant::now();
    let mut recorded = start;
    while !threads.iter().all(JoinHandle::is_finished) {
        if records.load(Ordering::Acquire) {
            recorded = Instant::now();
        }
        if start.elapsed() > limit && recorded.elapsed() > PAUSE {
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Formats that are still to be read from the clipboard.
struct Later {
    number: u64,
    formats: Vec<Format>,
    /// The clipboard state in which they are there.
    state: u32,
    /// When they were copied, or when reading them has failed.
    since: Instant,
}

struct Listener {
    settings: Settings,
    /// The clipboard state that was taken last.
    taken: Arc<AtomicU32>,
    /// Number of the last copy.
    copies: u64,
    later: Option<Later>,
    /// The copy for which nothing more follows, until the worker was told.
    complete: Option<u64>,
    /// The same as in the [`Recorder`].
    incomplete: Arc<AtomicU64>,
    /// The last copy, if it was not to be recorded.
    left_out: Option<Origin>,
    /// For how long the user has not touched mouse and keyboard.
    rest: fn() -> Duration,
}

impl Listener {
    fn new(settings: Settings, taken: Arc<AtomicU32>, incomplete: Arc<AtomicU64>) -> Self {
        Self {
            settings,
            taken,
            copies: 0,
            later: None,
            complete: None,
            incomplete,
            left_out: None,
            rest: win::time_since_input,
        }
    }

    fn run(mut self, queue: &Receiver<Job>, tasks: &Sender<Task>) {
        loop {
            self.tell_complete(tasks);
            let job = match self.time_to_wait() {
                None => queue.recv().map_err(|_| RecvTimeoutError::Disconnected),
                Some(time) => queue.recv_timeout(time),
            };
            let task = match job {
                Ok(Job::Copied(source)) => {
                    let copy = self.take(source, now_ms());
                    // Whoever waits for the copy before should not wait for this one as well.
                    self.tell_complete(tasks);
                    match copy {
                        Some(copy) => Task::Record(copy),
                        None => continue,
                    }
                }
                Ok(Job::TurnedAway) => {
                    self.read_all_later(tasks);
                    continue;
                }
                Ok(Job::PasteNext) => {
                    // The paste takes the place of what is on the clipboard.
                    self.read_all_later(tasks);
                    Task::PasteNext
                }
                Ok(Job::Settings(settings)) => {
                    self.settings = settings.clone();
                    Task::Settings(settings)
                }
                Ok(Job::Stop) => {
                    // Nobody can read them later.
                    self.read_all_later(tasks);
                    Task::Stop
                }
                Err(RecvTimeoutError::Timeout) => match self.read_later() {
                    Some(task) => task,
                    None => continue,
                },
                Err(RecvTimeoutError::Disconnected) => return,
            };
            let ends = matches!(task, Task::Stop);
            if tasks.send(task).is_err() || ends {
                return;
            }
        }
    }

    fn tell_complete(&mut self, tasks: &Sender<Task>) {
        if let Some(number) = self.complete.take() {
            let _ = tasks.send(Task::Complete(number));
        }
    }

    /// Until the next format should be read, if there is one. Zero means now.
    fn time_to_wait(&self) -> Option<Duration> {
        let later = self.later.as_ref()?;
        Some(REST.saturating_sub((self.rest)().min(later.since.elapsed())))
    }

    /// Reads one format, so that other programs can use the clipboard before the next one.
    fn read_later(&mut self) -> Option<Task> {
        if self.time_to_wait() != Some(Duration::ZERO) {
            return None;
        }
        self.read_next_format()
    }

    fn read_all_later(&mut self, tasks: &Sender<Task>) {
        while let Some(task) = self.read_next_format() {
            let _ = tasks.send(task);
        }
    }

    fn read_next_format(&mut self) -> Option<Task> {
        let later = self.later.as_mut()?;
        let Some(format) = later.formats.first().copied() else {
            self.end_later();
            return None;
        };
        match clipboard::read_later(format, later.state) {
            Ok(Some((data, state))) => {
                later.formats.remove(0);
                later.state = state;
                let number = later.number;
                self.taken.store(state, Ordering::Release);
                if later.formats.is_empty() {
                    self.end_later();
                }
                Some(Task::Attach(number, format, data))
            }
            // Something else was copied.
            Ok(None) => {
                self.end_later();
                None
            }
            // Another program uses the clipboard.
            Err(_) => {
                later.since = Instant::now();
                None
            }
        }
    }

    fn end_later(&mut self) {
        let ended = self.later.take().map(|later| later.number);
        self.complete = ended.or(self.complete);
    }

    /// What was copied, unless it is not to be recorded.
    fn take(&mut self, source: Source, time: i64) -> Option<Copied> {
        let Source { program, origin } = source;
        let state = clipboard::state();
        if state == self.taken.load(Ordering::Acquire) || clipboard::is_ours() {
            return None;
        }
        let is_excluded = |path: &PathBuf| self.settings.excludes(path);
        let is_left_out = self.settings.paused || program.as_ref().is_some_and(is_excluded);
        // Rather miss a copy than record one that was left out before.
        let may_be_left = |before| origin.may_be_left_from(before);
        let is_rest = self.left_out.take().is_some_and(may_be_left);
        self.left_out = (is_left_out && !origin.is_final()).then_some(origin);
        // What is there now comes from another program. It is taken when its turn comes.
        if origin.is_over() {
            return None;
        }
        self.end_later();
        let copy = if is_left_out || is_rest {
            None
        } else {
            clipboard::wait_for_owner();
            clipboard::read_copy(origin).ok().flatten()
        };
        let state = copy.as_ref().map_or(state, |copy| copy.state);
        self.taken.store(state, Ordering::Release);
        let copy = copy?;
        self.copies += 1;
        if !copy.later.is_empty() {
            self.incomplete.store(self.copies, Ordering::Release);
            self.later = Some(Later {
                number: self.copies,
                formats: copy.later.clone(),
                state,
                since: Instant::now(),
            });
        }
        Some(Copied {
            number: self.copies,
            content: copy.content,
            later: copy.later,
            program,
            time,
        })
    }
}

/// The user's last copy, waiting to return to the clipboard after a sequential paste.
struct Pending {
    content: Content,
    due: Instant,
    /// Clipboard state after the paste; anything newer must not be overwritten.
    state: u32,
}

impl Pending {
    /// Whether the pasted entry still is on the clipboard.
    fn is_there(&self) -> bool {
        self.state == clipboard::state()
    }
}

/// Gives back what a finished job no longer needs.
fn release_memory() {
    clipboard::release_memory();
    win::trim_memory();
}

struct Worker {
    home: Home,
    settings: Settings,
    window: HWND,
    round: Round,
    pending: Option<Pending>,
    /// The entry to which formats still have to be added: the number of its copy, its id and its
    /// fingerprint.
    awaits: Option<(u64, i64, Fingerprint)>,
    /// The last program that copied, and its name.
    program: Option<(PathBuf, String)>,
    /// The same as in the [`Listener`].
    taken: Arc<AtomicU32>,
    /// The same as in the [`Recorder`].
    incomplete: Arc<AtomicU64>,
    records: Arc<AtomicBool>,
}

impl Worker {
    fn run(mut self, queue: &Receiver<Task>) {
        loop {
            let task = match &self.pending {
                Some(pending) => {
                    match queue.recv_timeout(pending.due.saturating_duration_since(Instant::now()))
                    {
                        Ok(task) => task,
                        Err(RecvTimeoutError::Timeout) => {
                            self.restore();
                            release_memory();
                            continue;
                        }
                        Err(RecvTimeoutError::Disconnected) => return,
                    }
                }
                None => match queue.recv() {
                    Ok(task) => task,
                    Err(_) => return,
                },
            };
            let records = matches!(task, Task::Record(_) | Task::Attach(..));
            self.records.store(records, Ordering::Release);
            // A failed copy or paste must not stop later ones.
            let _ = match task {
                Task::Record(copy) => self.record(copy),
                Task::Attach(number, format, data) => self.attach(number, format, &data),
                Task::Complete(number) => {
                    // Unless there is a newer copy, whose formats are missing now.
                    let (none, order) = (0, Ordering::AcqRel);
                    let copy = &self.incomplete;
                    let _ = copy.compare_exchange(number, none, order, Ordering::Relaxed);
                    Ok(())
                }
                Task::PasteNext => self.paste_next(),
                Task::Settings(settings) => self.apply(settings),
                Task::Stop => {
                    self.restore();
                    return;
                }
            };
            self.records.store(false, Ordering::Release);
            if self.pending.is_none() {
                release_memory();
            }
        }
    }

    fn open(&self) -> Result<(Lock, Store)> {
        let lock = Lock::acquire(STORE_LOCK)?;
        Ok((lock, Store::open(&self.home.data())?))
    }

    fn apply(&mut self, settings: Settings) -> Result<()> {
        self.settings = settings;
        let (_lock, mut store) = self.open()?;
        store.enforce(self.settings.limit())
    }

    fn record(&mut self, copy: Copied) -> Result<()> {
        // What was copied after the last paste is what Ctrl+V has to paste. But this copy may have
        // waited here since before that paste, and then it is what has to return.
        self.pending = self.pending.take().filter(Pending::is_there);
        let (mut content, now) = (copy.content, copy.time);
        let limit = self.settings.limit();
        content.read_picture_file(limit);
        let key = {
            let _lock = Lock::acquire(STORE_LOCK)?;
            Store::key_of(&self.home.data())?
        };
        let Some(mut draft) = content.into_draft(&key)? else {
            return Ok(());
        };
        draft.entry.later = copy.later;
        let last = self.program.take();
        let program = copy.program.map(|program| match last {
            Some(last) if last.0 == program => last,
            _ => {
                let name = win::program_name(&program);
                (program, name)
            }
        });
        let source = program.as_ref().map(|(path, name)| (&**path, &**name));
        let add = |entry: &NewEntry| -> Result<Option<i64>> {
            let (_lock, mut store) = self.open()?;
            store.add(entry, source, now, limit)
        };
        let (fingerprint, awaits) = (draft.entry.fingerprint, !draft.entry.later.is_empty());
        // A picture that the history has already does not have to be encoded once more.
        let mut id = add(&draft.entry)?;
        if id.is_none() && !draft.is_finished() {
            id = add(&draft.finish()?)?;
        }
        if let Some(id) = id {
            self.round.copied(id, now);
            if awaits {
                self.awaits = Some((copy.number, id, fingerprint));
            }
        }
        self.program = program;
        refresh_panel();
        Ok(())
    }

    fn attach(&mut self, number: u64, format: Format, data: &[u8]) -> Result<()> {
        let awaits = self.awaits.as_ref().filter(|(copy, ..)| *copy == number);
        let Some((_, id, fingerprint)) = awaits.filter(|_| !data.is_empty()) else {
            return Ok(());
        };
        let (_lock, mut store) = self.open()?;
        let limit = self.settings.limit();
        store.attach((*id, fingerprint), (format, data), limit)?;
        refresh_panel();
        Ok(())
    }

    /// The next entry of the round that can still be pasted, with its position.
    fn next_content(&mut self) -> Result<Option<(Content, Hint)>> {
        let (_lock, store) = self.open()?;
        let mut files_missing = false;
        while let Some(step) = self.round.advance(now_ms()) {
            match Content::load(&store, step.entry, false)? {
                Some(content) if !content.has_missing_files() => {
                    return Ok(Some((content, Hint::Progress(step.position, step.length))));
                }
                content => {
                    files_missing |= content.is_some();
                    self.round.forget(step.entry);
                }
            }
        }
        if files_missing {
            self.hint(Hint::FilesMissing);
        }
        Ok(None)
    }

    fn paste_next(&mut self) -> Result<()> {
        let Some((content, progress)) = self.next_content()? else {
            return Ok(());
        };
        // If the last paste still is there, what it replaced has to return. Otherwise something
        // newer does, which the listener has to take first.
        let known = self.pending.as_ref().map(|pending| pending.state);
        let is_taken = |state| state == self.taken.load(Ordering::Acquire);
        let newer = clipboard::exchange(&content, known, is_taken)?;
        let pending = self.pending.take().map(|pending| pending.content);
        let original = newer.or(pending).unwrap_or_default();
        if !win::accepts_input_from_us(unsafe { GetForegroundWindow() }) {
            // The user pastes by hand, so the entry has to stay on the clipboard.
            self.hint(Hint::PasteManually);
            return Ok(());
        }
        self.pending = clipboard::state_if_ours().map(|state| Pending {
            content: original,
            due: Instant::now() + RESTORE_DELAY,
            state,
        });
        paste::send_paste();
        self.hint(progress);
        Ok(())
    }

    fn restore(&mut self) {
        if let Some(pending) = self.pending.take().filter(Pending::is_there) {
            let _ = clipboard::write_over(&pending.content, pending.state);
        }
    }

    fn hint(&self, hint: Hint) {
        let (wparam, lparam) = hint.encode();
        unsafe {
            let _ = PostMessageW(Some(self.window), HINT, WPARAM(wparam), LPARAM(lparam));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image::{self, Pixels};
    use crate::win::{initialize_com, test_dir, with_private_clipboard};
    use std::path::Path;

    fn text(text: &str) -> Content {
        Content {
            text: Some(text.to_owned()),
            ..Default::default()
        }
    }

    /// Puts text on the clipboard the way another program would: without Xuan's marker.
    fn copy(text: &str) {
        let data = win::wide(text);
        unsafe {
            OpenClipboard(None).unwrap();
            EmptyClipboard().unwrap();
            let memory = GlobalAlloc(GMEM_MOVEABLE, data.len() * 2).unwrap();
            std::ptr::copy_nonoverlapping(data.as_ptr(), GlobalLock(memory).cast(), data.len());
            let _ = GlobalUnlock(memory);
            SetClipboardData(13, Some(HANDLE(memory.0))).unwrap();
            CloseClipboard().unwrap();
        }
    }

    fn worker(name: &str, window: HWND) -> Worker {
        initialize_com();
        Worker {
            home: Home::new(&test_dir(name)),
            settings: Settings::default(),
            window,
            round: Round::default(),
            pending: None,
            awaits: None,
            program: None,
            taken: Arc::default(),
            incomplete: Arc::default(),
            records: Arc::default(),
        }
    }

    fn listener() -> Listener {
        Listener::new(Settings::default(), Arc::default(), Arc::default())
    }

    /// A program that is not known.
    fn nobody() -> Source {
        Source::find(|| None)
    }

    #[test]
    fn records_copies_with_source_but_not_its_own_or_excluded_ones() {
        with_private_clipboard(|window| {
            let (mut listener, mut worker) = (listener(), worker("recorder", window));
            listener.settings.excluded = vec!["C:\\secret.exe".into()];
            let notepad = || Source::find(|| Some("C:\\Windows\\notepad.exe".into()));
            copy("one");
            let copied = listener.take(notepad(), 1000).unwrap();
            // Announced twice.
            assert!(listener.take(notepad(), 1001).is_none());
            worker.record(copied).unwrap();
            clipboard::write(&text("ours")).unwrap();
            assert!(listener.take(nobody(), 2000).is_none());
            // The same if that happened after the listener had looked.
            assert!(clipboard::read_copy(Origin::now()).unwrap().is_none());
            copy("hidden");
            let secret = Source::find(|| Some("c:\\SECRET.exe".into()));
            assert!(listener.take(secret, 3000).is_none());
            listener.settings.paused = true;
            copy("paused");
            assert!(listener.take(notepad(), 4000).is_none());

            let (_lock, store) = worker.open().unwrap();
            let entries = store.entries().unwrap();
            assert_eq!(entries.len(), 1);
            assert_eq!(entries[0].preview, "one");
            let source = &store.sources().unwrap()[&entries[0].source.unwrap()];
            assert!(!source.name.is_empty());
        });
    }

    #[test]
    fn copies_keep_their_source_however_long_recording_takes() {
        with_private_clipboard(|window| {
            let (mut listener, mut worker) = (listener(), worker("recorder-busy", window));
            let mut waiting = Vec::new();
            for (index, name) in ["one", "two"].iter().enumerate() {
                copy(name);
                let program = Source::find(|| Some(format!("C:\\{name}.exe").into()));
                waiting.extend(listener.take(program, now_ms() + index as i64));
            }
            for copied in waiting {
                worker.record(copied).unwrap();
            }
            let (_lock, store) = worker.open().unwrap();
            let sources = store.sources().unwrap();
            let entries = store.entries().unwrap();
            let recorded: Vec<_> = entries
                .iter()
                .map(|entry| (&*entry.preview, &*sources[&entry.source.unwrap()].path))
                .collect();
            let path = |path| Path::new(path);
            assert_eq!(
                recorded,
                [("two", path("C:\\two.exe")), ("one", path("C:\\one.exe"))]
            );
        });
    }

    #[test]
    fn the_threads_pass_everything_on_and_end() {
        with_private_clipboard(|window| {
            initialize_com();
            let home = Home::new(&test_dir("recorder-threads"));
            let recorder = Recorder::start(home.clone(), Settings::default(), window);
            copy("last");
            recorder.send(Job::Copied(nobody()));
            recorder.stop();
            let store = Store::open(&home.data()).unwrap();
            assert_eq!(store.entries().unwrap()[0].preview, "last");
        });
    }

    #[test]
    fn a_large_copy_does_not_stay_in_memory() {
        with_private_clipboard(|window| {
            initialize_com();
            let home = Home::new(&test_dir("recorder-large"));
            let recorder = Recorder::start(home.clone(), Settings::default(), window);
            copy(&"large".repeat(1 << 20));
            recorder.send(Job::Copied(nobody()));
            recorder.stop();
            assert!(!clipboard::holds_much());
            let store = Store::open(&home.data()).unwrap();
            assert_eq!(store.entries().unwrap()[0].length, 5 << 20);
        });
    }

    #[test]
    fn sequence_skips_deleted_entries_and_repeats() {
        with_private_clipboard(|window| {
            let (mut listener, mut worker) = (listener(), worker("recorder-sequence", window));
            let start = now_ms();
            for (index, content) in ["a", "b", "a", "c"].iter().enumerate() {
                copy(content);
                let copied = listener.take(nobody(), start + index as i64 * 1000);
                worker.record(copied.unwrap()).unwrap();
            }
            let doomed = {
                let (_lock, mut store) = worker.open().unwrap();
                let doomed = store
                    .entries()
                    .unwrap()
                    .into_iter()
                    .find(|entry| entry.preview == "b");
                store.delete(&[doomed.unwrap().id]).unwrap();
                store.entries().unwrap().len()
            };
            assert_eq!(doomed, 2);
            let order: Vec<_> = (0..4)
                .map(|_| worker.next_content().unwrap().unwrap().0.text.unwrap())
                .collect();
            assert_eq!(order, ["a", "a", "c", "a"]);
        });
    }

    #[test]
    fn a_copy_that_waited_behind_a_paste_returns_as_well() {
        with_private_clipboard(|window| {
            let (mut listener, mut worker) = (listener(), worker("recorder-waiting", window));
            copy("last");
            let waiting = listener.take(nobody(), now_ms()).unwrap();
            // The paste was asked for before the copy, so it comes first.
            clipboard::write(&text("pasted")).unwrap();
            worker.pending = Some(Pending {
                content: text("last"),
                due: Instant::now(),
                state: clipboard::state(),
            });
            worker.record(waiting).unwrap();
            worker.restore();
            assert_eq!(clipboard::read().unwrap().text.as_deref(), Some("last"));
        });
    }

    #[test]
    fn a_paste_leaves_the_listener_time_to_take_a_copy() {
        with_private_clipboard(|_| {
            let mut listener = listener();
            copy("last");
            let asked = std::cell::Cell::new(0);
            let is_taken = |state| {
                asked.set(asked.get() + 1);
                assert_eq!(state, clipboard::state());
                asked.get() == 3
            };
            let before = clipboard::exchange(&text("pasted"), None, is_taken).unwrap();
            assert_eq!((before, asked.get()), (Some(text("last")), 3));
            // Once Xuan has written something, there is nothing to take.
            assert!(listener.take(nobody(), now_ms()).is_none());
            let never = |_| -> bool { unreachable!() };
            clipboard::exchange(&text("next"), None, never).unwrap();
        });
    }

    #[test]
    fn last_copy_returns_unless_the_user_copied_again() {
        with_private_clipboard(|window| {
            let mut worker = worker("recorder-restore", window);
            for (newer, expected) in [(None, "last"), (Some("newer"), "newer")] {
                clipboard::write(&text("pasted")).unwrap();
                worker.pending = Some(Pending {
                    content: text("last"),
                    due: Instant::now(),
                    state: clipboard::state(),
                });
                newer.map(copy);
                worker.restore();
                assert_eq!(clipboard::read().unwrap().text.as_deref(), Some(expected));
            }
        });
    }

    use windows::Win32::Foundation::{HANDLE, LRESULT};
    use windows::Win32::System::DataExchange::*;
    use windows::Win32::System::Memory::*;
    use windows::Win32::UI::WindowsAndMessaging::*;
    use windows::core::w;

    fn give(format: u32, data: &[u8]) {
        unsafe {
            let memory = GlobalAlloc(GMEM_MOVEABLE, data.len()).unwrap();
            std::ptr::copy_nonoverlapping(data.as_ptr(), GlobalLock(memory).cast(), data.len());
            let _ = GlobalUnlock(memory);
            SetClipboardData(format, Some(HANDLE(memory.0))).unwrap();
        }
    }

    fn formatting() -> [u32; 2] {
        [w!("HTML Format"), w!("Rich Text Format")]
            .map(|name| unsafe { RegisterClipboardFormatW(name) })
    }

    fn units(text: &str) -> Vec<u8> {
        let units = text.encode_utf16().chain([0]);
        units.flat_map(u16::to_le_bytes).collect()
    }

    fn copy_with_formatting(text: &str, html: &str, rtf: &str) {
        unsafe {
            OpenClipboard(None).unwrap();
            EmptyClipboard().unwrap();
            give(13, &units(text));
            for (format, data) in formatting().into_iter().zip([html, rtf]) {
                give(format, data.as_bytes());
            }
            CloseClipboard().unwrap();
        }
    }

    /// As if the user had not done anything since the copy, and that was long ago.
    fn rest(listener: &mut Listener) {
        listener.rest = || REST;
        listener.later.as_mut().unwrap().since -= REST;
    }

    fn pass(worker: &mut Worker, task: Task) {
        match task {
            Task::Record(copy) => worker.record(copy).unwrap(),
            Task::Attach(number, format, data) => worker.attach(number, format, &data).unwrap(),
            _ => unreachable!(),
        }
    }

    #[test]
    fn formats_that_come_later_belong_to_the_same_entry() {
        with_private_clipboard(|window| {
            let (mut listener, mut worker) = (listener(), worker("recorder-later", window));
            let long = "long".repeat(100_000);
            let payloads = |worker: &Worker| {
                let (_lock, store) = worker.open().unwrap();
                let entries = store.entries().unwrap();
                let formats = [Format::Html, Format::Rtf];
                let read = |format| store.payload(entries[0].id, format).unwrap();
                let data =
                    formats.map(|format| read(format).map(|data| String::from_utf8(data).unwrap()));
                assert!(entries.len() == 1 && entries[0].length == long.len());
                let size = store.usage().unwrap().bytes;
                (data, entries[0].rich, size)
            };
            let some = |text: &str| Some(text.to_owned());

            copy_with_formatting(&long, "<b>1</b>", "{1}");
            let copied = listener.take(nobody(), 1).unwrap();
            assert_eq!(copied.later, [Format::Html, Format::Rtf]);
            pass(&mut worker, Task::Record(copied));
            let (data, rich, small) = payloads(&worker);
            assert_eq!((data, rich), ([None, None], false));
            // The copy was just made, or the user has gone on working since then.
            for rest in [|| REST, || Duration::ZERO] {
                listener.rest = rest;
                assert!(listener.read_later().is_none());
                assert!(listener.time_to_wait().unwrap() > Duration::from_secs(1));
                listener.later.as_mut().unwrap().since -= REST;
            }

            listener.rest = || REST;
            for expected in [[some("<b>1</b>"), None], [some("<b>1</b>"), some("{1}")]] {
                assert_eq!(listener.time_to_wait(), Some(Duration::ZERO));
                pass(&mut worker, listener.read_later().unwrap());
                let (data, rich, size) = payloads(&worker);
                assert!(data == expected && rich && size > small);
            }
            assert_eq!(listener.time_to_wait(), None);
            // Reading them is no copy.
            assert!(listener.take(nobody(), 2).is_none());

            // The same text again: what was known stays until the new formats are there.
            copy_with_formatting(&long, "<i>2</i>", "{2}");
            pass(
                &mut worker,
                Task::Record(listener.take(nobody(), 3).unwrap()),
            );
            assert_eq!(payloads(&worker).0, [some("<b>1</b>"), some("{1}")]);
            assert!(payloads(&worker).1);
            rest(&mut listener);
            pass(&mut worker, listener.read_later().unwrap());
            assert_eq!(payloads(&worker).0, [some("<i>2</i>"), some("{1}")]);
            // Something else is copied before the last one.
            copy("other");
            assert!(listener.read_later().is_none());
            assert_eq!(listener.time_to_wait(), None);
            assert!(listener.take(nobody(), 4).is_some());
        });
    }

    #[test]
    fn a_picture_that_is_copied_again_is_there_even_if_it_was_deleted() {
        with_private_clipboard(|window| {
            let (mut listener, mut worker) = (listener(), worker("recorder-picture", window));
            let pixels = Pixels {
                width: 3,
                height: 2,
                data: (0..24).map(|part| part | 3).collect(),
            };
            let dib = image::dib_from_pixels(&pixels);
            let mut record = |worker: &mut Worker, time| {
                unsafe {
                    OpenClipboard(None).unwrap();
                    EmptyClipboard().unwrap();
                    give(8, &dib);
                    CloseClipboard().unwrap();
                }
                worker
                    .record(listener.take(nobody(), time).unwrap())
                    .unwrap();
                let (_lock, store) = worker.open().unwrap();
                let entry = store.entries().unwrap().remove(0);
                let formats = [Format::Png, Format::Thumbnail];
                let files = formats.map(|format| store.payload(entry.id, format).unwrap());
                let picture = image::decode(files[0].as_ref().unwrap()).unwrap();
                assert_eq!((picture.width, picture.height, entry.time), (3, 2, time));
                (entry.id, files)
            };
            let first = record(&mut worker, 1);
            assert_eq!(record(&mut worker, 2), first);
            worker.open().unwrap().1.delete(&[first.0]).unwrap();
            let again = record(&mut worker, 3);
            assert!(again.0 != first.0 && again.1 == first.1);
        });
    }

    #[test]
    fn a_paste_waits_for_the_formats_that_it_replaces() {
        with_private_clipboard(|_| {
            let mut listener = listener();
            listener.rest = || Duration::ZERO;
            copy_with_formatting(&"long".repeat(100_000), "<b>1</b>", "{1}");
            let (jobs, queue) = channel();
            let (tasks, work) = channel();
            for job in [Job::Copied(nobody()), Job::PasteNext, Job::Stop] {
                jobs.send(job).unwrap();
            }
            listener.run(&queue, &tasks);
            let order: Vec<_> = work
                .try_iter()
                .map(|task| match task {
                    Task::Record(_) => "record",
                    Task::Attach(..) => "attach",
                    Task::Complete(_) => "complete",
                    Task::PasteNext => "paste",
                    Task::Settings(_) => "settings",
                    Task::Stop => "stop",
                })
                .collect();
            let expected = ["record", "attach", "attach", "paste", "complete", "stop"];
            assert_eq!(order, expected);
        });
    }

    thread_local! {
        /// The formats that somebody has asked a program for.
        static ASKED: std::cell::RefCell<Vec<u32>> = const { std::cell::RefCell::new(Vec::new()) };
    }

    /// Makes everything only when it is asked for, and slowly.
    extern "system" fn slow_source(
        window: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        if message == WM_RENDERFORMAT {
            std::thread::sleep(SLOW_TEXT);
            let format = wparam.0 as u32;
            ASKED.with_borrow_mut(|asked| asked.push(format));
            give(format, &units("slow"));
            return LRESULT(0);
        }
        unsafe { DefWindowProcW(window, message, wparam, lparam) }
    }
    const SLOW_TEXT: Duration = Duration::from_millis(120);

    #[test]
    fn a_slow_source_is_not_asked_for_formats_while_the_user_works() {
        with_private_clipboard(|window| unsafe {
            let [html, rtf] = formatting();
            SetWindowLongPtrW(window, GWLP_WNDPROC, slow_source as *const () as isize);
            OpenClipboard(Some(window)).unwrap();
            EmptyClipboard().unwrap();
            for format in [13, html, rtf] {
                let _ = SetClipboardData(format, None);
            }
            CloseClipboard().unwrap();
            let mut listener = listener();
            listener.rest = || Duration::ZERO;
            // Short, but it took the program long enough to tell that the rest will as well.
            let copied = listener.take(nobody(), 1).unwrap();
            assert_eq!(copied.content.text.as_deref(), Some("slow"));
            let asked = || ASKED.with_borrow(Vec::clone);
            assert_eq!((asked(), copied.later.len()), (vec![13], 2));
            assert!(listener.read_later().is_none());
            assert_eq!(asked(), [13]);
            rest(&mut listener);
            assert!(listener.read_later().is_some());
            assert_eq!(asked(), [13, html]);
        });
    }

    /// Copies as the program with this window, also while the threads of a recorder run. Without a
    /// window, two threads of a process can have the clipboard open at the same time.
    fn copy_from(window: HWND, text: &str) {
        copy_all_from(window, &[(13, &units(text))]);
    }

    fn copy_all_from(window: HWND, formats: &[(u32, &[u8])]) {
        unsafe {
            while OpenClipboard(Some(window)).is_err() {
                std::thread::sleep(Duration::from_millis(1));
            }
            EmptyClipboard().unwrap();
            for (format, data) in formats {
                give(*format, data);
            }
            CloseClipboard().unwrap();
        }
    }

    #[test]
    fn a_busy_program_can_copy_several_things_in_a_row() {
        with_private_clipboard(|window| {
            let (jobs, queue) = channel();
            let (tasks, work) = channel();
            let taker = std::thread::spawn(move || listener().run(&queue, &tasks));
            // It does not handle messages all the time.
            let texts = ["one", "two", "three"];
            for text in texts {
                copy_from(window, text);
                jobs.send(Job::Copied(nobody())).unwrap();
                std::thread::sleep(Duration::from_millis(300));
            }
            jobs.send(Job::Stop).unwrap();
            taker.join().unwrap();
            let copies = work.try_iter().filter_map(|task| match task {
                Task::Record(copy) => copy.content.text,
                _ => None,
            });
            assert_eq!(copies.collect::<Vec<_>>(), texts);
        });
    }

    /// Copies a long text whose formatting is read later.
    fn copy_long_from(window: HWND, text: &str) {
        let [html, rtf] = formatting();
        let text = units(&text.repeat(100_000));
        copy_all_from(window, &[(13, &text), (html, b"<b>1</b>"), (rtf, b"{1}")]);
    }

    #[test]
    fn formats_are_read_before_the_recorder_ends() {
        with_private_clipboard(|window| {
            initialize_com();
            let home = Home::new(&test_dir("recorder-ends"));
            let recorder = Recorder::start(home.clone(), Settings::default(), window);
            copy_long_from(window, "last");
            recorder.send(Job::Copied(nobody()));
            recorder.stop();
            let store = Store::open(&home.data()).unwrap();
            let id = store.entries().unwrap()[0].id;
            for format in [Format::Html, Format::Rtf] {
                assert!(store.payload(id, format).unwrap().is_some());
            }
        });
    }

    #[test]
    fn a_program_that_does_not_answer_cannot_keep_the_recorder_from_ending() {
        for has_text in [true, false] {
            with_private_clipboard(move |window| unsafe {
                initialize_com();
                let home = Home::new(&test_dir("recorder-ends-anyway"));
                let recorder = Recorder::start(home.clone(), Settings::default(), window);
                // This thread would have to make the rest, but waits for the recorder.
                OpenClipboard(Some(window)).unwrap();
                EmptyClipboard().unwrap();
                if has_text {
                    give(13, &units(&"last".repeat(100_000)));
                } else {
                    let _ = SetClipboardData(13, None);
                }
                let _ = SetClipboardData(formatting()[0], None);
                CloseClipboard().unwrap();
                recorder.send(Job::Copied(nobody()));
                let start = Instant::now();
                recorder.stop();
                assert!(start.elapsed() < ENDING + Duration::from_secs(1));
                if has_text {
                    let store = Store::open(&home.data()).unwrap();
                    assert_eq!(store.entries().unwrap()[0].length, 400_000);
                }
            });
        }
    }

    #[test]
    fn what_was_read_is_recorded_before_the_end_however_long_that_takes() {
        let limit = Duration::from_millis(20);
        for is_recording in [true, false] {
            let records = Arc::new(AtomicBool::new(is_recording));
            let recording = records.clone();
            let worker = std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(500));
                recording.store(false, Ordering::Release);
            });
            let threads = [worker];
            await_end(&threads, &records, limit);
            assert_eq!(threads[0].is_finished(), is_recording);
        }
    }

    #[test]
    fn whoever_waits_for_a_copy_does_not_wait_for_the_next_one() {
        with_private_clipboard(|window| {
            let (jobs, queue) = channel();
            let (tasks, work) = channel();
            let taker = std::thread::spawn(move || listener().run(&queue, &tasks));
            copy_long_from(window, "long");
            jobs.send(Job::Copied(nobody())).unwrap();
            assert!(matches!(work.recv().unwrap(), Task::Record(_)));
            copy_from(window, "next");
            jobs.send(Job::Copied(nobody())).unwrap();
            assert!(matches!(work.recv().unwrap(), Task::Complete(1)));
            assert!(matches!(work.recv().unwrap(), Task::Record(_)));
            jobs.send(Job::Stop).unwrap();
            taker.join().unwrap();
        });
    }

    #[test]
    fn a_paste_waits_until_the_copy_before_it_was_read() {
        with_private_clipboard(|window| {
            for _ in 0..5 {
                copy_from(window, "copied");
                let source = nobody();
                let mut listener = listener();
                let taken = listener.taken.clone();
                // The program is busy, so this waits for it.
                let taker = std::thread::spawn(move || listener.take(source, 1));
                let is_taken = |state| state == taken.load(Ordering::Acquire);
                clipboard::exchange(&text("pasted"), None, is_taken).unwrap();
                let copied = taker.join().unwrap().expect("the copy is lost");
                assert_eq!(copied.content.text.as_deref(), Some("copied"));
            }
        });
    }

    /// Makes what it has copied when it ends.
    extern "system" fn ending_source(
        window: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        if message == WM_RENDERALLFORMATS {
            unsafe {
                OpenClipboard(Some(window)).unwrap();
                give(13, &units("secret"));
                CloseClipboard().unwrap();
            }
            return LRESULT(0);
        }
        unsafe { DefWindowProcW(window, message, wparam, lparam) }
    }

    #[test]
    fn what_was_left_out_is_not_recorded_when_its_program_ends() {
        with_private_clipboard(|_| unsafe {
            let from = |name: &str| Source::find(|| Some(format!("C:\\{name}.exe").into()));
            let (style, more) = (WINDOW_STYLE(0), WINDOW_EX_STYLE(0));
            for was_paused in [false, true] {
                let mut listener = listener();
                listener.settings.excluded = vec!["C:\\secret.exe".into()];
                listener.settings.paused = was_paused;
                let program = CreateWindowExW(
                    more,
                    w!("STATIC"),
                    None,
                    style,
                    0,
                    0,
                    0,
                    0,
                    None,
                    None,
                    None,
                    None,
                );
                let program = program.unwrap();
                SetWindowLongPtrW(program, GWLP_WNDPROC, ending_source as *const () as isize);
                OpenClipboard(Some(program)).unwrap();
                EmptyClipboard().unwrap();
                let _ = SetClipboardData(13, None);
                CloseClipboard().unwrap();
                let name = if was_paused { "other" } else { "secret" };
                assert!(listener.take(from(name), 1).is_none());
                listener.settings.paused = false;

                let before = clipboard::state();
                DestroyWindow(program).unwrap();
                assert_ne!(clipboard::state(), before);
                assert_eq!(clipboard::read().unwrap().text.unwrap(), "secret");
                // Now it looks like a copy of the program that the user has gone to.
                assert!(listener.take(from("other"), 2).is_none());
                copy("next");
                assert!(listener.take(from("other"), 3).is_some());
            }
        });
    }

    #[test]
    fn copies_without_a_window_are_told_apart() {
        with_private_clipboard(|_| {
            let mut listener = listener();
            copy("first");
            let first = nobody();
            copy("second");
            let second = nobody();
            assert!(listener.take(first, 1).is_none());
            let copied = listener.take(second, 2).unwrap();
            assert_eq!(copied.content.text.as_deref(), Some("second"));
        });
    }

    #[test]
    fn what_another_program_copies_meanwhile_does_not_belong_to_the_first() {
        with_private_clipboard(|window| unsafe {
            let from = |name: &str| Source::find(|| Some(format!("C:\\{name}.exe").into()));
            let (style, more) = (WINDOW_STYLE(0), WINDOW_EX_STYLE(0));
            let other = CreateWindowExW(
                more,
                w!("STATIC"),
                None,
                style,
                0,
                0,
                0,
                0,
                None,
                None,
                None,
                None,
            );
            let other = other.unwrap();
            for has_waited in [false, true] {
                let mut listener = listener();
                listener.settings.excluded = vec!["C:\\secret.exe".into()];
                copy_from(window, "first");
                let first = from("first");
                if !has_waited {
                    copy_from(other, "secret");
                }
                // The first one is busy, so the listener waits for it.
                let taker = std::thread::spawn(move || {
                    let copied = listener.take(first, 1);
                    (listener, copied.map(|copied| copied.content.text))
                });
                if has_waited {
                    std::thread::sleep(Duration::from_millis(30));
                    copy_from(other, "secret");
                }
                let (mut listener, copied) = taker.join().unwrap();
                assert_eq!(copied, None);
                assert!(listener.take(from("secret"), 2).is_none());
                // Its own message still has what others copy.
                copy_from(other, "more");
                assert!(listener.take(from("other"), 3).is_some());
            }
            DestroyWindow(other).unwrap();
        });
    }

    #[test]
    fn whoever_waits_for_the_formats_of_a_copy_gets_them() {
        with_private_clipboard(|window| {
            initialize_com();
            let home = Home::new(&test_dir("recorder-await"));
            let recorder = Recorder::start(home.clone(), Settings::default(), window);
            assert!(!recorder.completes_last_copy());
            let copy = |text: &str| {
                copy_long_from(window, text);
                recorder.send(Job::Copied(nobody()));
            };
            for text in ["long", "text"] {
                copy(text);
                let entry = || {
                    let store = Store::open(&home.data()).unwrap();
                    let entry = store.entries().unwrap().into_iter().next();
                    let entry = entry.filter(|entry| entry.preview.starts_with(text))?;
                    let formats = [Format::Html, Format::Rtf];
                    Some(formats.map(|format| store.payload(entry.id, format).unwrap().is_some()))
                };
                while entry().is_none() {
                    std::thread::sleep(Duration::from_millis(5));
                }
                let start = Instant::now();
                recorder.await_last_copy();
                assert!(start.elapsed() < REST);
                assert_eq!(entry(), Some([true, true]));
            }
            // Something else on the clipboard ends the wait as well.
            copy("last");
            copy_from(window, "other");
            recorder.send(Job::Copied(nobody()));
            std::thread::sleep(Duration::from_millis(300));
            assert!(!recorder.completes_last_copy());
            recorder.stop();
        });
    }

    #[test]
    fn a_source_that_is_still_copying_is_left_alone() {
        with_private_clipboard(|window| unsafe {
            let copy = |text| {
                OpenClipboard(Some(window))?;
                EmptyClipboard()?;
                give(13, &units(text));
                CloseClipboard()
            };
            copy("first").unwrap();
            let taker = std::thread::spawn(|| listener().take(nobody(), 1).unwrap().content.text);
            // Busy with the rest of its copy, it does not handle messages.
            for _ in 0..2 {
                std::thread::sleep(Duration::from_millis(5));
                copy("second").unwrap();
            }
            while !taker.is_finished() {
                let mut message = MSG::default();
                let _ = PeekMessageW(&mut message, None, 0, 0, PM_REMOVE);
            }
            assert_eq!(taker.join().unwrap().as_deref(), Some("second"));
        });
    }
}
