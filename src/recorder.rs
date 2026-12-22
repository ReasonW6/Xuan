//! The thread that records copies and performs sequential pastes, strictly one after another.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::DataExchange::GetClipboardSequenceNumber;
use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, GetForegroundWindow, PostMessageW};

use crate::clipboard::{self, Content};
use crate::hint::Hint;
use crate::paste;
use crate::round::Round;
use crate::settings::{Home, Settings};
use crate::store::Store;
use crate::system::{HINT, PANEL_CLASS, REFRESH};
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

pub struct Recorder {
    jobs: Sender<Job>,
    thread: JoinHandle<()>,
}

impl Recorder {
    /// `window` belongs to this process and receives the hints.
    pub fn start(home: Home, settings: Settings, window: HWND) -> Self {
        let (jobs, queue) = channel();
        let window = window.0 as isize;
        let thread = std::thread::spawn(move || {
            win::initialize_com();
            let window = HWND(window as *mut _);
            Worker {
                home,
                settings,
                window,
                round: Round::default(),
                pending: None,
                sequence: 0,
            }
            .run(&queue);
        });
        Self { jobs, thread }
    }

    pub fn send(&self, job: Job) {
        let _ = self.jobs.send(job);
    }

    pub fn stop(self) {
        self.send(Job::Stop);
        let _ = self.thread.join();
    }
}

/// The user's last copy, waiting to return to the clipboard after a sequential paste.
struct Pending {
    content: Content,
    due: Instant,
    /// Clipboard state after the paste; anything newer must not be overwritten.
    sequence: u32,
}

struct Worker {
    home: Home,
    settings: Settings,
    window: HWND,
    round: Round,
    pending: Option<Pending>,
    sequence: u32,
}

impl Worker {
    fn run(mut self, queue: &Receiver<Job>) {
        loop {
            let job = match &self.pending {
                Some(pending) => {
                    match queue.recv_timeout(pending.due.saturating_duration_since(Instant::now()))
                    {
                        Ok(job) => job,
                        Err(RecvTimeoutError::Timeout) => {
                            self.restore();
                            win::trim_memory();
                            continue;
                        }
                        Err(RecvTimeoutError::Disconnected) => return,
                    }
                }
                None => match queue.recv() {
                    Ok(job) => job,
                    Err(_) => return,
                },
            };
            // A failed copy or paste must not stop later ones.
            let _ = match job {
                Job::Copied(program) => self.record(program.as_deref(), now_ms()),
                Job::PasteNext => self.paste_next(),
                Job::Settings(settings) => self.apply(settings),
                Job::Stop => {
                    self.restore();
                    return;
                }
            };
            if self.pending.is_none() {
                win::trim_memory();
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

    fn record(&mut self, program: Option<&Path>, now: i64) -> Result<()> {
        let sequence = unsafe { GetClipboardSequenceNumber() };
        if sequence == self.sequence || clipboard::is_ours() {
            return Ok(());
        }
        self.sequence = sequence;
        // The user copied something new, which now is what Ctrl+V has to paste.
        self.pending = None;
        if self.settings.paused || program.is_some_and(|path| self.settings.excludes(path)) {
            return Ok(());
        }
        let Some(entry) = clipboard::read()?.into_entry()? else {
            return Ok(());
        };
        let name = program.map(win::program_name);
        let source = program.zip(name.as_deref());
        let (_lock, mut store) = self.open()?;
        if let Some(id) = store.add(&entry, source, now, self.settings.limit())? {
            self.round.copied(id, now);
        }
        unsafe {
            if let Ok(panel) = FindWindowW(PANEL_CLASS, None) {
                let _ = PostMessageW(Some(panel), REFRESH, WPARAM(0), LPARAM(0));
            }
        }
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
        let original = match self.pending.take() {
            Some(pending) => pending.content,
            None => clipboard::read()?,
        };
        clipboard::write(self.window, &content)?;
        if !win::accepts_input_from_us(unsafe { GetForegroundWindow() }) {
            // The user pastes by hand, so the entry has to stay on the clipboard.
            self.hint(Hint::PasteManually);
            return Ok(());
        }
        self.pending = Some(Pending {
            content: original,
            due: Instant::now() + RESTORE_DELAY,
            sequence: unsafe { GetClipboardSequenceNumber() },
        });
        paste::send_paste();
        self.hint(progress);
        Ok(())
    }

    fn restore(&mut self) {
        if let Some(pending) = self.pending.take()
            && pending.sequence == unsafe { GetClipboardSequenceNumber() }
        {
            let _ = clipboard::write(self.window, &pending.content);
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
            sequence: 0,
        }
    }

    #[test]
    fn records_copies_with_source_but_not_its_own_or_excluded_ones() {
        with_private_clipboard(|window| {
            let mut worker = worker("recorder", window);
            worker.settings.excluded = vec!["C:\\secret.exe".into()];
            let notepad = Path::new("C:\\Windows\\notepad.exe");
            copy("one");
            worker.record(Some(notepad), 1000).unwrap();
            worker.record(Some(notepad), 1001).unwrap();
            clipboard::write(window, &text("ours")).unwrap();
            worker.record(None, 2000).unwrap();
            copy("hidden");
            worker
                .record(Some(Path::new("c:\\SECRET.exe")), 3000)
                .unwrap();
            worker.settings.paused = true;
            copy("paused");
            worker.record(Some(notepad), 4000).unwrap();

            let (_lock, store) = worker.open().unwrap();
            let entries = store.entries().unwrap();
            assert_eq!(entries.len(), 1);
            assert_eq!(entries[0].preview, "one");
            let source = &store.sources().unwrap()[&entries[0].source.unwrap()];
            assert!(!source.name.is_empty());
        });
    }

    #[test]
    fn sequence_skips_deleted_entries_and_repeats() {
        with_private_clipboard(|window| {
            let mut worker = worker("recorder-sequence", window);
            let start = now_ms();
            for (index, content) in ["a", "b", "a", "c"].iter().enumerate() {
                copy(content);
                worker.record(None, start + index as i64 * 1000).unwrap();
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
    fn last_copy_returns_unless_the_user_copied_again() {
        with_private_clipboard(|window| {
            let mut worker = worker("recorder-restore", window);
            for (newer, expected) in [(None, "last"), (Some("newer"), "newer")] {
                clipboard::write(window, &text("pasted")).unwrap();
                worker.pending = Some(Pending {
                    content: text("last"),
                    due: Instant::now(),
                    sequence: unsafe { GetClipboardSequenceNumber() },
                });
                newer.map(copy);
                worker.restore();
                assert_eq!(clipboard::read().unwrap().text.as_deref(), Some(expected));
            }
        });
    }
}
