//! Recording copies and performing sequential pastes, strictly one after another.
//!
//! One thread takes every copy off the clipboard as soon as it is announced, because the next one
//! replaces it. Another one does what takes longer.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, PostMessageW};

use crate::clipboard::{self, Content};
use crate::hint::Hint;
use crate::paste;
use crate::round::Round;
use crate::settings::{Home, Settings};
use crate::store::Store;
use crate::system::{HINT, refresh_panel};
use crate::win::{self, Lock, Result, now_ms};

/// How long the target gets to fetch a pasted entry before the last copy returns to the clipboard.
const RESTORE_DELAY: Duration = Duration::from_millis(700);
/// Held while reading or writing the history, so it can be moved to another folder safely.
pub const STORE_LOCK: &str = "Local\\XuanStore";

pub enum Job {
    /// The clipboard changed; the program that did it, if known.
    Copied(Option<PathBuf>),
    PasteNext,
    Settings(Settings),
    Stop,
}

/// A copy as it was found on the clipboard.
struct Copied {
    content: Content,
    program: Option<PathBuf>,
    time: i64,
}

/// What is left to do after the clipboard was read.
enum Task {
    Record(Copied),
    PasteNext,
    Settings(Settings),
    Stop,
}

pub struct Recorder {
    jobs: Sender<Job>,
    threads: [JoinHandle<()>; 2],
}

impl Recorder {
    /// `window` belongs to this process and receives the hints.
    pub fn start(home: Home, settings: Settings, window: HWND) -> Self {
        let (jobs, queue) = channel();
        let (tasks, work) = channel();
        let taken = Arc::new(AtomicU32::new(0));
        let listener = Listener {
            settings: settings.clone(),
            taken: taken.clone(),
        };
        let listener = std::thread::spawn(move || listener.run(&queue, &tasks));
        let window = window.0 as isize;
        let worker = std::thread::spawn(move || {
            win::initialize_com();
            let window = HWND(window as *mut _);
            Worker {
                home,
                settings,
                window,
                round: Round::default(),
                pending: None,
                taken,
            }
            .run(&work);
        });
        Self {
            jobs,
            threads: [listener, worker],
        }
    }

    pub fn send(&self, job: Job) {
        let _ = self.jobs.send(job);
    }

    pub fn stop(self) {
        self.send(Job::Stop);
        for thread in self.threads {
            let _ = thread.join();
        }
    }
}

struct Listener {
    settings: Settings,
    /// The clipboard state that was taken last.
    taken: Arc<AtomicU32>,
}

impl Listener {
    fn run(mut self, queue: &Receiver<Job>, tasks: &Sender<Task>) {
        for job in queue {
            let task = match job {
                Job::Copied(program) => match self.take(program, now_ms()) {
                    Some(copy) => Task::Record(copy),
                    None => continue,
                },
                Job::PasteNext => Task::PasteNext,
                Job::Settings(settings) => {
                    self.settings = settings.clone();
                    Task::Settings(settings)
                }
                Job::Stop => Task::Stop,
            };
            let ends = matches!(task, Task::Stop);
            if tasks.send(task).is_err() || ends {
                return;
            }
        }
    }

    /// What was copied, unless it is not to be recorded.
    fn take(&mut self, program: Option<PathBuf>, time: i64) -> Option<Copied> {
        let state = clipboard::state();
        if state == self.taken.load(Ordering::Acquire) || clipboard::is_ours() {
            return None;
        }
        let is_excluded = |path: &PathBuf| self.settings.excludes(path);
        let copy = if self.settings.paused || program.as_ref().is_some_and(is_excluded) {
            None
        } else {
            clipboard::read_copy().ok().flatten()
        };
        let state = copy.as_ref().map_or(state, |(_, state)| *state);
        self.taken.store(state, Ordering::Release);
        copy.map(|(content, _)| Copied {
            content,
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
    /// The same as in the [`Listener`].
    taken: Arc<AtomicU32>,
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
            // A failed copy or paste must not stop later ones.
            let _ = match task {
                Task::Record(copy) => self.record(copy),
                Task::PasteNext => self.paste_next(),
                Task::Settings(settings) => self.apply(settings),
                Task::Stop => {
                    self.restore();
                    return;
                }
            };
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
        content.read_picture_file(self.settings.limit());
        let Some(entry) = content.into_entry()? else {
            return Ok(());
        };
        let program = copy.program.as_deref();
        let name = program.map(win::program_name);
        let source = program.zip(name.as_deref());
        let (_lock, mut store) = self.open()?;
        if let Some(id) = store.add(&entry, source, now, self.settings.limit())? {
            self.round.copied(id, now);
        }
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
        use windows::Win32::Foundation::HANDLE;
        use windows::Win32::System::DataExchange::*;
        use windows::Win32::System::Memory::*;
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
            taken: Arc::default(),
        }
    }

    fn listener() -> Listener {
        Listener {
            settings: Settings::default(),
            taken: Arc::default(),
        }
    }

    #[test]
    fn records_copies_with_source_but_not_its_own_or_excluded_ones() {
        with_private_clipboard(|window| {
            let (mut listener, mut worker) = (listener(), worker("recorder", window));
            listener.settings.excluded = vec!["C:\\secret.exe".into()];
            let notepad = || Some("C:\\Windows\\notepad.exe".into());
            copy("one");
            let copied = listener.take(notepad(), 1000).unwrap();
            // Announced twice.
            assert!(listener.take(notepad(), 1001).is_none());
            worker.record(copied).unwrap();
            clipboard::write(&text("ours")).unwrap();
            assert!(listener.take(None, 2000).is_none());
            // The same if that happened after the listener had looked.
            assert!(clipboard::read_copy().unwrap().is_none());
            copy("hidden");
            let secret = Some("c:\\SECRET.exe".into());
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
                let program = Some(format!("C:\\{name}.exe").into());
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
            recorder.send(Job::Copied(None));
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
            recorder.send(Job::Copied(None));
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
                let copied = listener.take(None, start + index as i64 * 1000);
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
            let waiting = listener.take(None, now_ms()).unwrap();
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
            assert!(listener.take(None, now_ms()).is_none());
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
}
