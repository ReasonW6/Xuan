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

use crate::clipboard::{self, Content, Draft, Origin};
use crate::crypt::Fingerprint;
use crate::hint::Hint;
use crate::paste;
use crate::round::Round;
use crate::settings::{Home, Settings};
use crate::store::{Format, Limit, NewEntry, Store};
use crate::system::{HINT, refresh_panel};
use crate::trail::{Marks, Place, Seen, Trail};
use crate::win::{self, Lock, Result, now_ms};

/// How long the target gets to fetch a pasted entry before the last copy returns to the clipboard.
const RESTORE_DELAY: Duration = Duration::from_millis(700);
/// Held while reading or writing the history, so it can be moved to another folder safely.
pub const STORE_LOCK: &str = "Local\\XuanStore";
/// How long the user has to rest after a copy before a program is asked for what takes it long.
const REST: Duration = Duration::from_secs(2);
/// How long after the shortcut a paste does not come as a surprise.
const SUDDEN: Duration = Duration::from_secs(1);
/// How long another program may keep the clipboard open before a copy is given up.
const PATIENCE: Duration = Duration::from_secs(10);
/// How long a program gets to hand over its last copy when Xuan ends.
const ENDING: Duration = Duration::from_secs(2);

/// A program that has changed the clipboard.
pub struct Program {
    pub path: PathBuf,
    /// The app that this is only a part of.
    pub app: Option<PathBuf>,
    /// If that is unknown, the path is that of the program that the user was in.
    pub place: Place,
}

/// Who has changed the clipboard.
pub struct Source {
    /// If that is known.
    program: Option<Program>,
    origin: Origin,
}

impl Source {
    pub fn find(program: impl FnOnce() -> Option<Program>) -> Self {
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
    /// What is on the clipboard when Xuan starts.
    Found(Origin),
    /// The clipboard changed.
    Copied(Source),
    /// The panel has written this.
    Written(Marks),
    /// The user has turned away from the program that copied. What it still has to provide can be
    /// asked for now, and may soon be gone.
    TurnedAway,
    /// The shortcut was pressed at that time.
    PasteNext(Instant),
    Settings(Settings),
    /// Whether recording is paused, which also has to be stored.
    Pause(bool),
    Stop,
}

/// A copy as it was found on the clipboard.
struct Copied {
    /// Counts the copies.
    number: u64,
    /// `None` if it could not be read, or if something else was there already.
    content: Option<Content>,
    /// Formats that follow in tasks of their own.
    later: Vec<Format>,
    program: Option<Program>,
    /// Whether this may be what a program has left behind of the copy before when it ended.
    may_be_left: bool,
    /// Whether this is not to be recorded, but only to be known when a tool puts it back.
    is_left_out: bool,
    time: i64,
}

/// What is left to do after the clipboard was read.
enum Task {
    Record(Box<Copied>),
    /// One of the formats that a copy with this number was recorded without.
    Attach(u64, Format, Vec<u8>),
    /// Nothing more follows for the copy with this number.
    Complete(u64),
    Written(Marks),
    PasteNext,
    /// Nothing is pasted, because the clipboard was in use for too long.
    PasteTooLate,
    Settings(Settings),
    Pause(bool),
    Stop,
}

pub struct Recorder {
    jobs: Sender<Job>,
    /// The number of the last copy as long as the history does not have all of its formats, or zero.
    incomplete: Arc<AtomicU64>,
    /// Whether the worker writes to the history.
    records: Arc<AtomicBool>,
    /// How often recording was paused or continued without being stored yet.
    unsaved: Arc<AtomicU64>,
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
        let unsaved = Arc::new(AtomicU64::new(0));
        let is_unsaved = unsaved.clone();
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
                trail: Trail::default(),
                taken,
                incomplete: is_incomplete,
                records: is_recording,
                unsaved: is_unsaved,
                unstored: 0,
                retry: None,
            }
            .run(&work);
        });
        Self {
            jobs,
            incomplete,
            records,
            unsaved,
            threads: [listener, worker],
        }
    }

    pub fn send(&self, job: Job) {
        let _ = self.jobs.send(job);
    }

    /// Pauses or continues recording at once. That is stored when the history can be written, which
    /// may have to wait until something large is stored or until the history was moved.
    pub fn pause(&self, paused: bool) {
        self.unsaved.fetch_add(1, Ordering::AcqRel);
        self.send(Job::Pause(paused));
    }

    /// Whether the stored settings do not tell yet if recording is paused.
    pub fn has_unsaved_pause(&self) -> bool {
        self.unsaved.load(Ordering::Acquire) != 0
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
        await_end(&self.threads, &self.records, &self.unsaved, ENDING);
    }
}

/// Waits for the threads, but no longer than `limit` for a program that does not hand over what it
/// has copied. They end with the process then. What they have read already gets into the history,
/// however long that takes. A pause waits behind a clipboard that is in use.
fn await_end(
    threads: &[JoinHandle<()>],
    records: &AtomicBool,
    unsaved: &AtomicU64,
    limit: Duration,
) {
    /// Longer than from one task to the next.
    const PAUSE: Duration = Duration::from_millis(100);
    let start = Instant::now();
    let mut recorded = start;
    while !threads.iter().all(JoinHandle::is_finished) {
        if records.load(Ordering::Acquire) {
            recorded = Instant::now();
        }
        let is_unsaved = unsaved.load(Ordering::Acquire) != 0;
        let limit = if is_unsaved { limit + PATIENCE } else { limit };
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
    /// The last copy, if its program may still leave something behind.
    last: Option<Origin>,
    /// For how long the user has not touched mouse and keyboard.
    rest: fn() -> Duration,
    /// How long to wait for a copy that another program is still reading.
    patience: Duration,
    /// When the last such wait has ended.
    held_until: Option<Instant>,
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
            last: None,
            rest: win::time_since_input,
            patience: PATIENCE,
            held_until: None,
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
                Ok(Job::Found(origin)) => Task::Record(self.find(origin, now_ms()).into()),
                Ok(Job::Written(marks)) => Task::Written(marks),
                Ok(Job::Copied(source)) => {
                    let copy = self.take(source, now_ms());
                    // Whoever waits for the copy before should not wait for this one as well.
                    self.tell_complete(tasks);
                    match copy {
                        Some(copy) => Task::Record(copy.into()),
                        None => continue,
                    }
                }
                Ok(Job::TurnedAway) => {
                    self.read_all_later(tasks);
                    continue;
                }
                // By now the user may be somewhere else.
                Ok(Job::PasteNext(pressed)) if self.was_held_up(pressed) => Task::PasteTooLate,
                Ok(Job::PasteNext(_)) => {
                    // The paste takes the place of what is on the clipboard.
                    self.read_all_later(tasks);
                    Task::PasteNext
                }
                Ok(Job::Settings(settings)) => {
                    self.settings = settings.clone();
                    Task::Settings(settings)
                }
                Ok(Job::Pause(paused)) => {
                    self.settings.paused = paused;
                    Task::Pause(paused)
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

    /// What was there before Xuan has started. Nobody knows whether it was to be recorded.
    fn find(&mut self, origin: Origin, time: i64) -> Copied {
        self.last = (!origin.is_final()).then_some(origin);
        clipboard::wait_for_owner();
        let copy = clipboard::read_state(origin.state).ok().flatten();
        if let Some(copy) = &copy {
            self.taken.store(copy.state, Ordering::Release);
        }
        Copied {
            number: self.copies,
            content: copy.map(|copy| copy.content),
            later: Vec::new(),
            program: None,
            may_be_left: false,
            is_left_out: true,
            time,
        }
    }

    /// Reads a copy, however long another program reads it before. The clipboard history of Windows
    /// asks for all formats at once and keeps the clipboard open until they are made, which takes
    /// seconds for a large table. Nobody can copy anything else meanwhile.
    fn read_patiently(&mut self, origin: Origin) -> Option<clipboard::Copied> {
        let start = Instant::now();
        loop {
            let copy = clipboard::read_copy(origin);
            if copy.is_err() {
                self.held_until = Some(Instant::now());
                if start.elapsed() < self.patience && !origin.is_over() {
                    continue;
                }
            }
            return copy.ok().flatten();
        }
    }

    /// Whether a paste had to wait for so long until another program was done with the clipboard that
    /// the user does not expect it any more.
    fn was_held_up(&self, pressed: Instant) -> bool {
        let is_held = self.held_until.is_some_and(|end| end > pressed);
        is_held && pressed.elapsed() > SUDDEN
    }

    /// What was copied, if there is something new that Xuan has not written.
    fn take(&mut self, source: Source, time: i64) -> Option<Copied> {
        let Source { program, origin } = source;
        let state = clipboard::state();
        if state == self.taken.load(Ordering::Acquire) || clipboard::is_ours() {
            return None;
        }
        let is_excluded = |program: &Program| {
            let mut paths = [&program.path].into_iter().chain(&program.app);
            paths.any(|path| self.settings.excludes(path))
        };
        let is_left_out = self.settings.paused || program.as_ref().is_some_and(is_excluded);
        // A window that is gone has left behind already what it had promised.
        let last = std::mem::replace(&mut self.last, (!origin.is_final()).then_some(origin));
        let mut copied = Copied {
            number: self.copies,
            content: None,
            later: Vec::new(),
            program,
            may_be_left: last.is_some_and(|last| origin.may_be_left_from(last)),
            is_left_out,
            time,
        };
        // What is there now comes from another program. It is taken when its turn comes.
        if origin.is_over() {
            return Some(copied);
        }
        self.end_later();
        clipboard::wait_for_owner();
        let copy = self.read_patiently(origin);
        let state = copy.as_ref().map_or(state, |copy| copy.state);
        self.taken.store(state, Ordering::Release);
        let Some(copy) = copy else {
            return Some(copied);
        };
        self.copies += 1;
        copied.number = self.copies;
        copied.content = Some(copy.content);
        if !is_left_out && !copy.later.is_empty() {
            self.incomplete.store(self.copies, Ordering::Release);
            self.later = Some(Later {
                number: self.copies,
                formats: copy.later.clone(),
                state,
                since: Instant::now(),
            });
            copied.later = copy.later;
        }
        Some(copied)
    }
}

/// The user's last copy, waiting to return to the clipboard after a sequential paste.
struct Pending {
    content: Content,
    /// The same, if the trail knows it.
    seen: Option<Seen>,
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

/// An entry to which formats still have to be added.
struct Awaits {
    /// The number of its copy.
    copy: u64,
    entry: i64,
    fingerprint: Fingerprint,
    formats: Vec<Format>,
}

struct Worker {
    home: Home,
    settings: Settings,
    window: HWND,
    round: Round,
    pending: Option<Pending>,
    awaits: Option<Awaits>,
    /// The last app that copied, and its name.
    program: Option<(PathBuf, String)>,
    trail: Trail,
    /// The same as in the [`Listener`].
    taken: Arc<AtomicU32>,
    /// The same as in the [`Recorder`].
    incomplete: Arc<AtomicU64>,
    records: Arc<AtomicBool>,
    unsaved: Arc<AtomicU64>,
    /// How many of those have failed, and when to store the pause again.
    unstored: u64,
    retry: Option<Instant>,
}

/// How much may stay in the history. New settings can wait behind something that takes long, and with
/// the old ones a history that is being restored would be cleaned up at once.
fn limit_of(store: &Store) -> Result<Limit> {
    Ok(Settings::load(store)?.limit())
}

impl Worker {
    fn run(mut self, queue: &Receiver<Task>) {
        loop {
            let returns = self.pending.as_ref().map(|pending| pending.due);
            let task = match returns.into_iter().chain(self.retry).min() {
                Some(due) => {
                    match queue.recv_timeout(due.saturating_duration_since(Instant::now())) {
                        Ok(task) => task,
                        Err(RecvTimeoutError::Timeout) => {
                            if returns == Some(due) {
                                self.restore();
                            } else {
                                self.store_pause();
                            }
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
            // What waits behind a pause that is being stored has to be recorded as well.
            let records = matches!(task, Task::Record(_) | Task::Attach(..) | Task::Pause(_));
            self.records.store(records, Ordering::Release);
            // A failed copy or paste must not stop later ones.
            let _ = match task {
                Task::Record(copy) => self.record(*copy),
                Task::Attach(number, format, data) => self.attach(number, format, &data),
                Task::Complete(number) => {
                    // Unless there is a newer copy, whose formats are missing now.
                    let (none, order) = (0, Ordering::AcqRel);
                    let copy = &self.incomplete;
                    let _ = copy.compare_exchange(number, none, order, Ordering::Relaxed);
                    Ok(())
                }
                Task::Written(marks) => {
                    self.trail.add(Seen::ours(marks, now_ms()));
                    Ok(())
                }
                Task::PasteNext => self.paste_next(),
                Task::PasteTooLate => {
                    self.hint(Hint::Busy);
                    Ok(())
                }
                Task::Settings(settings) => self.apply(settings),
                Task::Pause(paused) => {
                    self.settings.paused = paused;
                    self.unstored += 1;
                    self.store_pause();
                    Ok(())
                }
                Task::Stop => {
                    if self.retry.is_some() {
                        self.store_pause();
                    }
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

    /// Waits while the panel moves the history. What is written before that is over would be lost
    /// together with the old files.
    fn open(&self) -> Result<(Lock, Store)> {
        let lock = Lock::wait(STORE_LOCK)?;
        Ok((lock, Store::open(&self.home.data())?))
    }

    fn apply(&mut self, settings: Settings) -> Result<()> {
        self.settings = settings;
        let (_lock, mut store) = self.open()?;
        store.enforce(limit_of(&store)?)
    }

    /// Stores whether recording is paused, or does so later if that fails. Until then the stored
    /// settings must not decide about it, or what the user wants to hide would be recorded.
    fn store_pause(&mut self) {
        const LATER: Duration = Duration::from_secs(10);
        // Xuan does not end before that.
        self.records.store(true, Ordering::Release);
        self.retry = if self.try_to_store_pause().is_ok() {
            let stored = std::mem::take(&mut self.unstored);
            self.unsaved.fetch_sub(stored, Ordering::AcqRel);
            None
        } else {
            Some(Instant::now() + LATER)
        };
        self.records.store(false, Ordering::Release);
    }

    fn try_to_store_pause(&self) -> Result<()> {
        let (_lock, store) = self.open()?;
        let before = Settings::load(&store)?;
        let now = Settings {
            paused: self.settings.paused,
            ..before.clone()
        };
        now.save_changes(&before, &store)?;
        refresh_panel();
        Ok(())
    }

    fn record(&mut self, copy: Copied) -> Result<()> {
        // What was copied after the last paste is what Ctrl+V has to paste. But this copy may have
        // waited here since before that paste, and then it is what has to return.
        self.pending = self.pending.take().filter(Pending::is_there);
        let result = self.record_copy(copy);
        if let Some(pending) = &mut self.pending {
            pending.seen = self.trail.last().cloned();
        }
        result
    }

    fn record_copy(&mut self, copy: Copied) -> Result<()> {
        let now = copy.time;
        let place = copy.program.as_ref().map(|program| program.place);
        let app = copy.program.map(|it| it.app.unwrap_or(it.path));
        let mut seen = Seen {
            app: app.clone(),
            place: place.unwrap_or(Place::Unknown),
            marks: Marks::default(),
            entry: None,
            is_left_out: copy.is_left_out,
            is_unread: copy.is_left_out,
            time: now,
        };
        let draft = self.recognize(copy.content, &mut seen, copy.may_be_left);
        let mut draft = match draft {
            Ok(Some(draft)) => draft,
            Ok(None) => return Ok(()),
            // Something was there, whatever that was.
            Err(error) => {
                self.trail.add(seen);
                return Err(error);
            }
        };
        draft.entry.later = copy.later;
        let (fingerprint, formats) = (draft.entry.fingerprint, draft.entry.later.clone());
        if let Some(known) = self.trail.put_back(&seen, copy.may_be_left) {
            let entry = known.entry.filter(|_| !copy.is_left_out);
            return entry.map_or(Ok(()), |id| self.complete(copy.number, id, &draft.entry));
        }
        self.trail.add(seen);
        if copy.is_left_out {
            return Ok(());
        }
        let last = self.program.take();
        let program = app.map(|app| match last {
            Some(last) if last.0 == app => last,
            _ => {
                let name = win::program_name(&app);
                (app, name)
            }
        });
        let add = |entry: &NewEntry| -> Result<Option<i64>> {
            let (_lock, mut store) = self.open()?;
            // Only an app that the user copies in becomes the new source of an entry.
            let first = match place {
                Some(Place::Front | Place::Unknown) => None,
                Some(Place::Behind) | None => store.source_of(&fingerprint)?,
            };
            let source = first.as_ref().or(program.as_ref());
            let source = source.map(|(path, name)| (&**path, &**name));
            let limit = limit_of(&store)?;
            store.add(entry, source, now, limit)
        };
        // A picture that the history has already does not have to be encoded once more.
        let mut id = add(&draft.entry)?;
        if id.is_none() && !draft.is_finished() {
            id = add(&draft.finish()?)?;
        }
        if let Some(id) = id {
            self.round.copied(id, now);
            self.awaits = Some(Awaits {
                copy: copy.number,
                entry: id,
                fingerprint,
                formats,
            });
        }
        self.trail.set_entry(id);
        self.program = program;
        refresh_panel();
        Ok(())
    }

    /// Finds out what a copy is, as far as that is possible. `None` if there is nothing to record,
    /// or if a tool has only put it back. Then the trail has it already.
    fn recognize(
        &mut self,
        content: Option<Content>,
        seen: &mut Seen,
        may_be_left: bool,
    ) -> Result<Option<Draft>> {
        let Some(mut content) = content else {
            self.trail.add(seen.clone());
            return Ok(None);
        };
        let key = {
            let _lock = Lock::wait(STORE_LOCK)?;
            Store::key_of(&self.home.data())?
        };
        if !content.files.is_empty() {
            seen.marks.files = Some(content.files_fingerprint(&key)?.into());
            // They may be different by now, or gone.
            if self.trail.put_back(seen, may_be_left).is_some() {
                return Ok(None);
            }
        }
        if !seen.is_left_out {
            content.read_picture_file(self.settings.limit());
        }
        let draft = content.into_draft(&key)?;
        seen.is_unread = false;
        match &draft {
            Some(draft) => seen.marks.content = Some(draft.entry.fingerprint.into()),
            None => self.trail.add(seen.clone()),
        }
        Ok(draft)
    }

    /// Gives an entry whose content was put back the formats that it does not have, because the
    /// content was replaced before they were read.
    fn complete(&mut self, number: u64, id: i64, entry: &NewEntry) -> Result<()> {
        let is_formatting = |format| matches!(format, Format::Html | Format::Rtf);
        let formatting = entry.payloads.iter().filter(|it| is_formatting(it.0));
        let mut formats = entry.later.clone();
        if formats.is_empty() && formatting.clone().next().is_none() {
            return Ok(());
        }
        let (_lock, mut store) = self.open()?;
        // What the tool provides may be different.
        formats.retain(|format| matches!(store.length(id, *format), Ok(None)));
        self.awaits = Some(Awaits {
            copy: number,
            entry: id,
            fingerprint: entry.fingerprint,
            formats,
        });
        for (format, data) in formatting {
            if store.length(id, *format)?.is_none() {
                let limit = limit_of(&store)?;
                store.attach((id, &entry.fingerprint), (*format, data), limit)?;
                refresh_panel();
            }
        }
        Ok(())
    }

    fn attach(&mut self, number: u64, format: Format, data: &[u8]) -> Result<()> {
        let is_awaited = |it: &&Awaits| it.copy == number && it.formats.contains(&format);
        let awaits = self.awaits.as_ref().filter(is_awaited);
        let Some(awaits) = awaits.filter(|_| !data.is_empty()) else {
            return Ok(());
        };
        let (_lock, mut store) = self.open()?;
        let entry = (awaits.entry, &awaits.fingerprint);
        let limit = limit_of(&store)?;
        store.attach(entry, (format, data), limit)?;
        refresh_panel();
        Ok(())
    }

    /// The next entry of the round that can still be pasted, with its position.
    fn next_content(&mut self) -> Result<Option<(Content, Marks, Hint)>> {
        // Much later, the user would not expect the paste any more.
        let _lock = Lock::acquire(STORE_LOCK)?;
        let store = Store::open(&self.home.data())?;
        let mut files_missing = false;
        while let Some(step) = self.round.advance(now_ms()) {
            // One that is damaged is as good as gone, and must not hold up the others.
            match Content::load(&store, step.entry, false).unwrap_or(None) {
                Some(content) if !content.has_missing_files() => {
                    let fingerprint = store.fingerprint(step.entry)?;
                    let marks = Marks::of(&content, fingerprint, store.key())?;
                    let progress = Hint::Progress(step.position, step.length);
                    return Ok(Some((content, marks, progress)));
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
        let round = self.round.clone();
        let result = self.paste_step();
        if result.is_err() {
            // Nothing was pasted, so it is still the turn of the same entry.
            self.round = round;
            self.hint(Hint::Busy);
        }
        result
    }

    fn paste_step(&mut self) -> Result<()> {
        let Some((content, marks, progress)) = self.next_content()? else {
            return Ok(());
        };
        // If the last paste still is there, what it replaced has to return. Otherwise something
        // newer does, which the listener has to take first.
        let known = self.pending.as_ref().map(|pending| pending.state);
        let is_taken = |state| state == self.taken.load(Ordering::Acquire);
        let newer = clipboard::exchange(&content, known, is_taken)?;
        let pending = self.pending.take();
        let (original, seen) = match (newer, pending) {
            (None, Some(pending)) => (pending.content, pending.seen),
            (newer, _) => (newer.unwrap_or_default(), self.trail.last().cloned()),
        };
        self.trail.add(Seen::ours(marks, now_ms()));
        if !win::accepts_input_from_us(unsafe { GetForegroundWindow() }) {
            // The user pastes by hand, so the entry has to stay on the clipboard.
            self.hint(Hint::PasteManually);
            return Ok(());
        }
        self.pending = clipboard::state_if_ours().map(|state| Pending {
            content: original,
            seen,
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
            if let Some(seen) = pending.seen {
                self.trail.add(seen);
            }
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
            trail: Trail::default(),
            taken: Arc::default(),
            incomplete: Arc::default(),
            records: Arc::default(),
            unsaved: Arc::default(),
            unstored: 0,
            retry: None,
        }
    }

    fn listener() -> Listener {
        Listener {
            patience: Duration::ZERO,
            ..Listener::new(Settings::default(), Arc::default(), Arc::default())
        }
    }

    /// A program that is not known.
    fn nobody() -> Source {
        Source::find(|| None)
    }

    /// The program that the user is in.
    fn by_user(path: &str) -> Source {
        Source::find(|| {
            Some(Program {
                path: path.into(),
                app: None,
                place: Place::Front,
            })
        })
    }

    /// A part of an app that works for the user in another program.
    fn by_tool() -> Source {
        Source::find(|| {
            Some(Program {
                path: "C:\\typist\\helper.exe".into(),
                app: Some("C:\\typist\\typist.exe".into()),
                place: Place::Behind,
            })
        })
    }

    /// Windows does not know who it was, only that the user was in this program.
    fn by_nobody() -> Source {
        Source::find(|| {
            Some(Program {
                path: "C:\\reader.exe".into(),
                app: None,
                place: Place::Unknown,
            })
        })
    }

    /// The text of all entries, with the name and the time of their source.
    fn recorded(worker: &Worker) -> Vec<(String, String, i64)> {
        let (_lock, store) = worker.open().unwrap();
        let sources = store.sources().unwrap();
        let describe = |entry: crate::store::Entry| {
            let source = entry
                .source
                .map(|id| sources[&id].path.file_stem().unwrap());
            let source = source.map_or(String::new(), |name| name.to_string_lossy().into());
            (entry.preview, source, entry.time)
        };
        store.entries().unwrap().into_iter().map(describe).collect()
    }

    /// Lets the worker record what is on the clipboard now.
    fn note(listener: &mut Listener, worker: &mut Worker, source: Source, time: i64) {
        if let Some(copied) = listener.take(source, time) {
            worker.record(copied).unwrap();
        }
    }

    fn entry(text: &str, source: &str, time: i64) -> (String, String, i64) {
        (text.to_owned(), source.to_owned(), time)
    }

    #[test]
    fn a_copy_is_recorded_by_the_newest_limits() {
        with_private_clipboard(|window| {
            let mut worker = worker("recorder-limits", window);
            // The new settings still wait behind this copy.
            worker.settings.max_count = 1;
            let mut listener = listener();
            for (text, time) in [("one", 1000), ("two", 2000)] {
                copy(text);
                note(&mut listener, &mut worker, nobody(), time);
            }
            assert_eq!(recorded(&worker).len(), 2);
        });
    }

    #[test]
    fn what_a_tool_puts_back_after_a_paste_is_no_copy() {
        with_private_clipboard(|window| {
            // The tool may ask to leave out what it pastes, or not.
            for is_recorded in [false, true] {
                let name = format!("recorder-put-back-{is_recorded}");
                let (mut listener, mut worker) = (listener(), worker(&name, window));
                copy("user");
                note(&mut listener, &mut worker, by_user("C:\\editor.exe"), 1000);
                let mut expected = vec![entry("user", "editor", 1000)];
                for time in [60_000, 90_000] {
                    if is_recorded {
                        let typed = format!("typed at {time}");
                        copy(&typed);
                        note(&mut listener, &mut worker, by_tool(), time);
                        expected.insert(0, entry(&typed, "typist", time));
                    }
                    copy("user");
                    note(&mut listener, &mut worker, by_tool(), time + 300);
                    assert_eq!(recorded(&worker), expected);
                }
                // The sequential paste does not get it twice either.
                assert_eq!(
                    worker.round.advance(90_300).unwrap().length,
                    if is_recorded { 3 } else { 1 }
                );
            }
        });
    }

    #[test]
    fn a_tool_can_paste_its_own_text_again() {
        with_private_clipboard(|window| {
            let (mut listener, mut worker) = (listener(), worker("recorder-own", window));
            for (text, time) in [("first", 1000), ("second", 60_000), ("first", 60_300)] {
                copy(text);
                note(&mut listener, &mut worker, by_tool(), time);
            }
            let expected = [
                entry("second", "typist", 60_000),
                entry("first", "typist", 1000),
            ];
            assert_eq!(recorded(&worker), expected);
        });
    }

    #[test]
    fn only_an_app_that_the_user_copies_in_becomes_the_source_of_an_entry() {
        with_private_clipboard(|window| {
            let (mut listener, mut worker) = (listener(), worker("recorder-source", window));
            let mut note = |text: &str, source: fn() -> Source, time| {
                copy(text);
                note(&mut listener, &mut worker, source(), time);
                recorded(&worker).remove(0)
            };
            let editor = || by_user("C:\\editor.exe");
            note("text", editor, 1000);
            note("other", editor, 2000);
            // A clipboard tool brings back an older entry, long after it did something else.
            note("tool", by_tool, 10_000);
            assert_eq!(
                note("text", by_tool, 60_000),
                entry("text", "editor", 60_000)
            );
            assert_eq!(
                note("text", nobody, 70_000),
                entry("text", "editor", 70_000)
            );
            // The user copies the same in another app, also right after the last time.
            let reader = || by_user("C:\\reader.exe");
            assert_eq!(
                note("text", reader, 70_100),
                entry("text", "reader", 70_100)
            );
        });
    }

    #[test]
    fn what_was_put_back_is_not_recorded_if_the_user_has_deleted_it() {
        with_private_clipboard(|window| {
            let (mut listener, mut worker) = (listener(), worker("recorder-deleted", window));
            copy("user");
            note(&mut listener, &mut worker, by_user("C:\\editor.exe"), 1000);
            {
                let (_lock, mut store) = worker.open().unwrap();
                let id = store.entries().unwrap()[0].id;
                store.delete(&[id]).unwrap();
            }
            copy("user");
            note(&mut listener, &mut worker, by_tool(), 2000);
            assert_eq!(recorded(&worker), []);
            copy("user");
            note(&mut listener, &mut worker, by_user("C:\\editor.exe"), 3000);
            assert_eq!(recorded(&worker), [entry("user", "editor", 3000)]);
        });
    }

    #[test]
    fn what_was_put_back_completes_the_formats_of_its_entry() {
        with_private_clipboard(|window| {
            let formats = |worker: &Worker| {
                let (_lock, store) = worker.open().unwrap();
                let entry = store.entries().unwrap().remove(0);
                let read = |format| store.payload(entry.id, format).unwrap();
                (
                    entry.rich,
                    [Format::Html, Format::Rtf].map(|format| read(format).is_some()),
                )
            };
            let long = "long".repeat(100_000);
            let (mut listener, mut worker) = (listener(), worker("recorder-complete", window));
            copy_with_formatting(&long, "<b>1</b>", "{1}");
            note(&mut listener, &mut worker, by_user("C:\\editor.exe"), 1000);
            // The tool is faster than the user rests.
            copy("typed");
            note(&mut listener, &mut worker, by_tool(), 1500);
            copy_with_formatting(&long, "<b>1</b>", "{1}");
            note(&mut listener, &mut worker, by_tool(), 1800);
            rest(&mut listener);
            for _ in 0..2 {
                pass(&mut worker, listener.read_later().unwrap());
            }
            let (_, source, time) = recorded(&worker).remove(1);
            assert_eq!((&*source, time), ("editor", 1000));
            let (_lock, mut store) = worker.open().unwrap();
            let typed = store.entries().unwrap()[0].id;
            store.delete(&[typed]).unwrap();
            drop(_lock);
            assert_eq!(formats(&worker), (true, [true, true]));
        });
    }

    #[test]
    fn a_tool_that_restores_other_formatting_does_not_change_that_of_the_entry() {
        with_private_clipboard(|window| {
            for text in ["short".to_owned(), "long".repeat(100_000)] {
                let name = format!("recorder-formatting-{}", text.len());
                let (mut listener, mut worker) = (listener(), worker(&name, window));
                let read_later = |listener: &mut Listener, worker: &mut Worker| {
                    if text.len() > 10 {
                        rest(listener);
                        for _ in 0..2 {
                            pass(worker, listener.read_later().unwrap());
                        }
                    }
                };
                copy_with_formatting(&text, "<b>user</b>", "{user}");
                note(&mut listener, &mut worker, by_user("C:\\editor.exe"), 1000);
                read_later(&mut listener, &mut worker);
                copy("typed");
                note(&mut listener, &mut worker, by_tool(), 60_000);
                copy_with_formatting(&text, "<b>tool</b>", "{tool}");
                note(&mut listener, &mut worker, by_tool(), 60_300);
                read_later(&mut listener, &mut worker);
                let (_lock, store) = worker.open().unwrap();
                let id = store.entries().unwrap()[1].id;
                let html = store.payload(id, Format::Html).unwrap().unwrap();
                assert!(html.starts_with(b"<b>user</b>"));
            }
        });
    }

    #[test]
    fn a_tool_that_restores_only_the_text_does_not_take_the_formatting() {
        with_private_clipboard(|window| {
            let (mut listener, mut worker) = (listener(), worker("recorder-text-only", window));
            copy_with_formatting("user", "<b>user</b>", "{user}");
            note(&mut listener, &mut worker, by_user("C:\\editor.exe"), 1000);
            copy("user");
            note(&mut listener, &mut worker, by_tool(), 2000);
            let (_lock, store) = worker.open().unwrap();
            assert!(store.entries().unwrap()[0].rich);
        });
    }

    #[test]
    fn what_was_left_out_is_not_recorded_when_a_tool_puts_it_back() {
        with_private_clipboard(|window| {
            for (is_paused, is_recorded) in [(false, false), (false, true), (true, true)] {
                let name = format!("recorder-secret-{is_paused}-{is_recorded}");
                let (mut listener, mut worker) = (listener(), worker(&name, window));
                listener.settings.excluded = vec!["C:\\secret.exe".into()];
                listener.settings.paused = is_paused;
                let program = if is_paused { "other" } else { "secret" };
                copy_with_formatting("secret", "<b>secret</b>", "{secret}");
                let source = by_user(&format!("C:\\{program}.exe"));
                note(&mut listener, &mut worker, source, 1000);
                listener.settings.paused = false;
                let mut expected = Vec::new();
                for time in [60_000, 90_000] {
                    if is_recorded {
                        let typed = format!("typed at {time}");
                        copy(&typed);
                        note(&mut listener, &mut worker, by_tool(), time);
                        expected.insert(0, entry(&typed, "typist", time));
                    }
                    copy("secret");
                    note(&mut listener, &mut worker, by_tool(), time + 300);
                    assert_eq!(recorded(&worker), expected);
                }
                // The user can still copy the same somewhere else.
                copy("secret");
                note(
                    &mut listener,
                    &mut worker,
                    by_user("C:\\editor.exe"),
                    99_000,
                );
                assert_eq!(recorded(&worker)[0], entry("secret", "editor", 99_000));
            }
        });
    }

    #[test]
    fn a_tool_is_not_trusted_after_something_unknown_was_left_out() {
        with_private_clipboard(|window| {
            let (mut listener, mut worker) = (listener(), worker("recorder-unknown", window));
            listener.settings.excluded = vec!["C:\\secret.exe".into()];
            copy_from(window, "secret");
            let source = by_user("C:\\secret.exe");
            // The tool is faster than the listener.
            copy("typed");
            note(&mut listener, &mut worker, source, 1000);
            note(&mut listener, &mut worker, by_tool(), 1100);
            copy("secret");
            note(&mut listener, &mut worker, by_tool(), 1400);
            assert_eq!(recorded(&worker), []);
            copy("next");
            note(
                &mut listener,
                &mut worker,
                by_user("C:\\editor.exe"),
                60_000,
            );
            copy("more");
            note(&mut listener, &mut worker, by_tool(), 90_000);
            let expected = [
                entry("more", "typist", 90_000),
                entry("next", "editor", 60_000),
            ];
            assert_eq!(recorded(&worker), expected);
        });
    }

    #[test]
    fn a_tool_is_recognized_without_a_window_and_after_it_has_ended() {
        with_private_clipboard(|window| {
            for (is_secret, has_ended) in
                [(false, false), (false, true), (true, false), (true, true)]
            {
                let name = format!("recorder-ended-{is_secret}-{has_ended}");
                let (mut listener, mut worker) = (listener(), worker(&name, window));
                listener.settings.excluded = vec!["C:\\secret.exe".into()];
                let user = if is_secret { "secret" } else { "editor" };
                copy_from(window, "user");
                let source = by_user(&format!("C:\\{user}.exe"));
                note(&mut listener, &mut worker, source, 1000);
                let mut expected = Vec::new();
                if has_ended {
                    let tool = new_window();
                    copy_from(tool, "typed");
                    note(&mut listener, &mut worker, by_tool(), 60_000);
                    copy_from(tool, "user");
                    // Before Xuan hears of it.
                    unsafe { DestroyWindow(tool).unwrap() };
                    expected.push(entry("typed", "typist", 60_000));
                } else {
                    copy("typed");
                    note(&mut listener, &mut worker, by_nobody(), 60_000);
                    copy("user");
                    expected.push(entry("typed", "reader", 60_000));
                }
                note(&mut listener, &mut worker, by_nobody(), 60_300);
                expected.extend((!is_secret).then(|| entry("user", "editor", 1000)));
                assert_eq!(recorded(&worker), expected);
            }
        });
    }

    #[test]
    fn what_the_panel_has_pasted_is_no_copy_when_a_tool_puts_it_back() {
        with_private_clipboard(|window| {
            initialize_com();
            let home = Home::new(&test_dir("recorder-written"));
            let recorder = Recorder::start(home.clone(), Settings::default(), window);
            let entries = || {
                let store = Store::open(&home.data()).unwrap();
                let entries = store.entries().unwrap();
                (store, entries)
            };
            let copy = |text: &str, source: fn() -> Source, count| {
                copy_from(window, text);
                recorder.send(Job::Copied(source()));
                while entries().1.len() < count {
                    std::thread::sleep(Duration::from_millis(5));
                }
            };
            let editor = || by_user("C:\\editor.exe");
            copy("old", editor, 1);
            copy("new", editor, 2);
            let (store, before) = entries();
            let old = Content::load(&store, before[1].id, false).unwrap().unwrap();
            clipboard::write(&old).unwrap();
            let fingerprint = store.fingerprint(before[1].id).unwrap();
            let marks = Marks::of(&old, fingerprint, store.key()).unwrap();
            recorder.send(Job::Written(marks));
            copy("typed", by_tool, 3);
            copy("old", by_tool, 3);
            recorder.stop();
            let previews = |entries: Vec<crate::store::Entry>| {
                let describe = |it: crate::store::Entry| (it.preview, it.time);
                entries.into_iter().map(describe).collect::<Vec<_>>()
            };
            let after = previews(entries().1);
            assert_eq!(after[0].0, "typed");
            assert_eq!(after[1..], previews(before));
        });
    }

    #[test]
    fn a_picture_file_that_has_changed_is_no_copy_when_a_tool_puts_it_back() {
        with_private_clipboard(|window| {
            for (change, by) in [
                ("none", "explorer"),
                ("new", "explorer"),
                ("gone", "explorer"),
                ("gone", "secret"),
                ("new", "panel"),
                ("gone", "panel"),
            ] {
                let is_secret = by == "secret";
                let name = format!("recorder-file-{change}-{by}");
                let (mut listener, mut worker) = (listener(), worker(&name, window));
                listener.settings.excluded = vec!["C:\\secret.exe".into()];
                let file = test_dir(&format!("{name}-picture")).join("picture.png");
                let png = |shade| {
                    let data = (0..24).map(|part| if part % 4 == 3 { 255 } else { shade });
                    let (width, height, data) = (3, 2, data.collect());
                    image::encode_png(&Pixels {
                        width,
                        height,
                        data,
                    })
                    .unwrap()
                };
                std::fs::write(&file, png(10)).unwrap();
                // DROPFILES
                let mut list = vec![20, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0];
                list.extend(units(&file.to_string_lossy()));
                list.extend([0, 0]);
                let user = if is_secret { "secret" } else { "explorer" };
                copy_all_from(window, &[(15, &list)]);
                let source = by_user(&format!("C:\\{user}.exe"));
                note(&mut listener, &mut worker, source, 1000);
                if by == "panel" {
                    copy("other");
                    note(&mut listener, &mut worker, by_user("C:\\editor.exe"), 2000);
                    let (_lock, store) = worker.open().unwrap();
                    let id = store.entries().unwrap()[1].id;
                    let content = Content::load(&store, id, false).unwrap().unwrap();
                    let fingerprint = store.fingerprint(id).unwrap();
                    let marks = Marks::of(&content, fingerprint, store.key()).unwrap();
                    clipboard::write(&content).unwrap();
                    worker.trail.add(Seen::ours(marks, 3000));
                }
                match change {
                    "new" => std::fs::write(&file, png(200)).unwrap(),
                    "gone" => std::fs::remove_file(&file).unwrap(),
                    _ => {}
                }
                copy("typed");
                note(&mut listener, &mut worker, by_tool(), 60_000);
                copy_all_from(window, &[(15, &list)]);
                note(&mut listener, &mut worker, by_tool(), 60_300);
                let mut expected = vec![entry("typed", "typist", 60_000)];
                let path = file.to_string_lossy();
                expected.extend((by == "panel").then(|| entry("other", "editor", 2000)));
                expected.extend((!is_secret).then(|| entry(&path, "explorer", 1000)));
                assert_eq!(recorded(&worker), expected, "{name}");
            }
        });
    }

    #[test]
    fn the_first_picture_of_an_animation_is_no_copy_when_a_tool_puts_it_back() {
        with_private_clipboard(|window| {
            let pixels = [0x2C, 0, 0, 0, 0, 1, 0, 1, 0, 0, 2, 2, 0x44, 1, 0];
            let frame = [&[0x21, 0xF9, 4, 0, 10, 0, 0, 0][..], &pixels].concat();
            let head = b"GIF89a\x01\0\x01\0\xF0\0\0\0\0\0\xFF\xFF\xFF";
            for (count, is_sequence) in [(1, false), (2, false), (2, true)] {
                let name = format!("recorder-animation-{count}-{is_sequence}");
                let (mut listener, mut worker) = (listener(), worker(&name, window));
                let file = test_dir(&format!("{name}-file")).join("moving.gif");
                let gif = [&head[..], &frame.repeat(count), &[0x3B]].concat();
                std::fs::write(&file, gif).unwrap();
                let mut list = vec![20, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0];
                list.extend(units(&file.to_string_lossy()));
                list.extend([0, 0]);
                copy_all_from(window, &[(15, &list)]);
                let source = by_user("C:\\explorer.exe");
                note(&mut listener, &mut worker, source, now_ms());
                let before = recorded(&worker);

                std::fs::remove_file(&file).unwrap();
                let (content, marks) = if is_sequence {
                    let (content, marks, _) = worker.next_content().unwrap().unwrap();
                    (content, marks)
                } else {
                    let (_lock, store) = worker.open().unwrap();
                    let id = store.entries().unwrap()[0].id;
                    let content = Content::load(&store, id, false).unwrap().unwrap();
                    let fingerprint = store.fingerprint(id).unwrap();
                    let marks = Marks::of(&content, fingerprint, store.key()).unwrap();
                    (content, marks)
                };
                clipboard::write(&content).unwrap();
                let start = now_ms();
                worker.trail.add(Seen::ours(marks, start));
                copy("typed");
                note(&mut listener, &mut worker, by_tool(), start + 1000);
                let png = unsafe { RegisterClipboardFormatW(w!("PNG")) };
                copy_all_from(window, &[(png, &content.png.unwrap())]);
                note(&mut listener, &mut worker, by_tool(), start + 1300);
                let after = recorded(&worker);
                assert_eq!(after[0], entry("typed", "typist", start + 1000));
                assert_eq!(after[1..], before);
            }
        });
    }

    /// Keeps the clipboard open for longer than Xuan tries to read it.
    fn while_nobody_can_read<T>(action: impl FnOnce() -> T) -> T {
        let (done, is_done) = channel::<()>();
        let holder = keep_open(move || {
            let _ = is_done.recv();
        });
        let result = action();
        drop(done);
        holder.join().unwrap();
        result
    }

    /// Another program that has the clipboard open until `wait` returns.
    fn keep_open(wait: impl FnOnce() + Send + 'static) -> JoinHandle<()> {
        use windows::Win32::System::StationsAndDesktops::{
            GetThreadDesktop, HDESK, SetThreadDesktop,
        };
        use windows::Win32::System::Threading::GetCurrentThreadId;
        let desktop = unsafe { GetThreadDesktop(GetCurrentThreadId()).unwrap() }.0 as isize;
        let (opened, is_open) = channel();
        let holder = std::thread::spawn(move || unsafe {
            SetThreadDesktop(HDESK(desktop as *mut _)).unwrap();
            let window = new_window();
            OpenClipboard(Some(window)).unwrap();
            opened.send(()).unwrap();
            wait();
            CloseClipboard().unwrap();
            DestroyWindow(window).unwrap();
        });
        is_open.recv().unwrap();
        holder
    }

    #[test]
    fn a_copy_is_recorded_however_long_another_program_reads_it_first() {
        with_private_clipboard(|window| {
            let (mut listener, mut worker) = (listener(), worker("recorder-patient", window));
            listener.patience = PATIENCE;
            copy_from(window, "table");
            // Longer than one try to open the clipboard takes.
            let reader = keep_open(|| std::thread::sleep(Duration::from_millis(1200)));
            let source = by_user("C:\\sheets.exe");
            note(&mut listener, &mut worker, source, 1000);
            reader.join().unwrap();
            assert_eq!(recorded(&worker), [entry("table", "sheets", 1000)]);
        });
    }

    #[test]
    fn a_paste_that_had_to_wait_for_the_clipboard_does_not_come_as_a_surprise() {
        with_private_clipboard(|window| {
            let mut listener = listener();
            listener.patience = PATIENCE;
            let pressed = Instant::now();
            copy_from(window, "table");
            let wait = SUDDEN + Duration::from_millis(300);
            let reader = keep_open(move || std::thread::sleep(wait));
            assert!(listener.take(nobody(), 1000).unwrap().content.is_some());
            reader.join().unwrap();
            assert!(listener.was_held_up(pressed));
            assert!(!listener.was_held_up(Instant::now()));
        });
    }

    #[test]
    fn an_entry_that_could_not_be_pasted_is_the_next_one_again() {
        with_private_clipboard(|window| {
            let (mut listener, mut worker) = (listener(), worker("recorder-turn", window));
            for (text, time) in [("first", 1), ("second", 2)] {
                copy(text);
                let time = now_ms() + time;
                note(&mut listener, &mut worker, nobody(), time);
            }
            assert!(while_nobody_can_read(|| worker.paste_next()).is_err());
            // Another copy still belongs to the same round.
            copy("third");
            note(&mut listener, &mut worker, nobody(), now_ms() + 3);
            for (index, text) in ["first", "second", "third"].into_iter().enumerate() {
                let (content, _, progress) = worker.next_content().unwrap().unwrap();
                assert_eq!(content.text.as_deref(), Some(text));
                assert_eq!(progress, Hint::Progress(index + 1, 3));
            }
        });
    }

    #[test]
    fn what_happens_while_the_history_is_moved_is_in_the_new_place() {
        with_private_clipboard(|window| {
            initialize_com();
            let home = Home::new(&test_dir("recorder-moved"));
            let target = test_dir("recorder-moved-to").join("new");
            let recorder = Recorder::start(home.clone(), Settings::default(), window);
            let store = Store::open(&home.data()).unwrap();
            let lock = Lock::wait(STORE_LOCK).unwrap();
            store.copy_to(&home.data(), &target).unwrap();
            copy("meanwhile");
            recorder.send(Job::Copied(nobody()));
            recorder.pause(true);
            std::thread::sleep(Duration::from_millis(300));
            assert!(recorder.has_unsaved_pause());
            let old = home.data();
            home.set_data(&target).unwrap();
            drop(store);
            crate::store::remove_files(&old);
            drop(lock);
            let start = Instant::now();
            while recorder.has_unsaved_pause() {
                assert!(start.elapsed() < Duration::from_secs(10));
                std::thread::sleep(Duration::from_millis(5));
            }
            recorder.stop();
            let store = Store::open(&target).unwrap();
            assert_eq!(store.entries().unwrap()[0].preview, "meanwhile");
            assert!(Settings::load(&store).unwrap().paused);
            assert!(!crate::store::exists(&old));
        });
    }

    #[test]
    fn a_pause_that_cannot_be_stored_counts_until_it_is() {
        with_private_clipboard(|window| {
            let mut worker = worker("recorder-pause-later", window);
            let data = worker.home.data();
            // Nothing can be opened below a file.
            std::fs::write(&data, "in the way").unwrap();
            worker.settings.paused = true;
            for unsaved in 1..=2 {
                worker.unsaved.fetch_add(1, Ordering::AcqRel);
                worker.unstored += 1;
                worker.store_pause();
                assert_eq!(worker.unsaved.load(Ordering::Acquire), unsaved);
                assert!(worker.retry.is_some());
            }
            std::fs::remove_file(&data).unwrap();
            worker.store_pause();
            assert_eq!(worker.unsaved.load(Ordering::Acquire), 0);
            assert!(worker.retry.is_none());
            let store = Store::open(&data).unwrap();
            assert!(Settings::load(&store).unwrap().paused);
        });
    }

    #[test]
    fn xuan_ends_only_when_a_pause_is_stored_that_has_failed_before() {
        with_private_clipboard(|window| {
            initialize_com();
            let home = Home::new(&test_dir("recorder-pause-end"));
            std::fs::write(home.data(), "in the way").unwrap();
            let recorder = Recorder::start(home.clone(), Settings::default(), window);
            recorder.pause(true);
            std::thread::sleep(Duration::from_millis(500));
            let lock = Lock::wait(STORE_LOCK).unwrap();
            assert!(recorder.has_unsaved_pause());
            std::fs::remove_file(home.data()).unwrap();
            let ending = std::thread::spawn(move || recorder.stop());
            std::thread::sleep(ENDING + Duration::from_millis(500));
            assert!(!ending.is_finished());
            drop(lock);
            ending.join().unwrap();
            let store = Store::open(&home.data()).unwrap();
            assert!(Settings::load(&store).unwrap().paused);
        });
    }

    #[test]
    fn what_could_not_be_read_is_not_recorded_later_if_it_may_be_secret() {
        with_private_clipboard(|window| {
            // The copy of the user, what was there at the start, or what the tool has put back.
            for unread in ["copy", "start", "back"] {
                let name = format!("recorder-unread-{unread}");
                let (mut listener, mut worker) = (listener(), worker(&name, window));
                listener.settings.excluded = vec!["C:\\secret.exe".into()];
                let mut secret = || {
                    if unread == "start" {
                        let found = listener.find(Origin::now(), 1000);
                        worker.record(found).unwrap();
                    } else {
                        note(&mut listener, &mut worker, by_user("C:\\secret.exe"), 1000);
                    }
                };
                copy_from(window, "secret");
                if unread == "back" {
                    secret();
                } else {
                    while_nobody_can_read(secret);
                }
                copy_from(window, "typed");
                note(&mut listener, &mut worker, by_tool(), 60_000);
                let tool = promising_program();
                let mut back = || note(&mut listener, &mut worker, by_tool(), 60_300);
                if unread == "back" {
                    while_nobody_can_read(back);
                } else {
                    back();
                }
                unsafe { DestroyWindow(tool).unwrap() };
                assert_eq!(clipboard::read().unwrap().text.unwrap(), "secret");
                note(&mut listener, &mut worker, by_nobody(), 70_000);
                // What the tool has pasted may have been secret as well.
                let mut expected = Vec::new();
                expected.extend((unread == "back").then(|| entry("typed", "typist", 60_000)));
                assert_eq!(recorded(&worker), expected, "{unread}");
                copy_from(window, "next");
                note(
                    &mut listener,
                    &mut worker,
                    by_user("C:\\editor.exe"),
                    80_000,
                );
                assert_eq!(recorded(&worker)[0], entry("next", "editor", 80_000));
            }
        });
    }

    #[test]
    fn a_copy_without_a_window_is_recorded_after_the_program_before_has_ended() {
        with_private_clipboard(|window| {
            for case in ["start", "excluded"] {
                let name = format!("recorder-next-{case}");
                let (mut listener, mut worker) = (listener(), worker(&name, window));
                listener.settings.excluded = vec!["C:\\secret.exe".into()];
                let program = new_window();
                copy_from(program, "old");
                let before = clipboard::state();
                let end = || unsafe { DestroyWindow(program).unwrap() };
                if case == "start" {
                    worker.record(listener.find(Origin::now(), 1000)).unwrap();
                    end();
                } else {
                    let source = by_user("C:\\secret.exe");
                    end();
                    note(&mut listener, &mut worker, source, 1000);
                }
                // It has left nothing behind.
                assert_eq!(clipboard::state(), before);
                copy("new");
                note(&mut listener, &mut worker, by_nobody(), 60_000);
                assert_eq!(recorded(&worker), [entry("new", "reader", 60_000)]);
            }
        });
    }

    #[test]
    fn a_copy_that_is_made_while_xuan_starts_is_recorded() {
        with_private_clipboard(|window| unsafe {
            let (mut listener, mut worker) = (listener(), worker("recorder-early", window));
            copy_from(window, "old");
            let origin = Origin::now();
            // The program is about to copy again.
            OpenClipboard(Some(window)).unwrap();
            let finder = std::thread::spawn(move || {
                let found = listener.find(origin, 1000);
                (listener, found)
            });
            std::thread::sleep(Duration::from_millis(150));
            EmptyClipboard().unwrap();
            give(13, &units("new"));
            CloseClipboard().unwrap();
            let (mut listener, found) = finder.join().unwrap();
            assert_eq!(found.content, None);
            worker.record(found).unwrap();
            note(&mut listener, &mut worker, by_user("C:\\editor.exe"), 1100);
            assert_eq!(recorded(&worker), [entry("new", "editor", 1100)]);
        });
    }

    #[test]
    fn what_was_there_at_the_start_is_no_copy_when_a_tool_puts_it_back() {
        with_private_clipboard(|window| {
            let mut worker = worker("recorder-start", window);
            copy("user");
            note(
                &mut listener(),
                &mut worker,
                by_user("C:\\editor.exe"),
                1000,
            );
            // Xuan starts again.
            worker.trail = Trail::default();
            let mut listener = listener();
            worker.record(listener.find(Origin::now(), 5000)).unwrap();
            // Reading it was no copy.
            assert!(listener.take(nobody(), 5001).is_none());
            copy("user");
            note(&mut listener, &mut worker, by_tool(), 9000);
            assert_eq!(recorded(&worker), [entry("user", "editor", 1000)]);

            // Neither is what a program leaves behind that ends after that.
            let program = promising_program();
            let found = listener.find(Origin::now(), 9100);
            worker.record(found).unwrap();
            unsafe { DestroyWindow(program).unwrap() };
            assert_eq!(clipboard::read().unwrap().text.unwrap(), "secret");
            note(&mut listener, &mut worker, by_nobody(), 9200);
            assert_eq!(recorded(&worker).len(), 1);

            // A copy that comes first is not mistaken for what was there.
            let origin = Origin::now();
            copy("new");
            assert_eq!(listener.find(origin, 10_000).content, None);
            note(
                &mut listener,
                &mut worker,
                by_user("C:\\editor.exe"),
                10_000,
            );
            assert_eq!(recorded(&worker)[0], entry("new", "editor", 10_000));
        });
    }

    #[test]
    fn records_copies_with_source_but_not_its_own_or_excluded_ones() {
        with_private_clipboard(|window| {
            let (mut listener, mut worker) = (listener(), worker("recorder", window));
            listener.settings.excluded = vec!["C:\\secret.exe".into()];
            let notepad = || by_user("C:\\Windows\\notepad.exe");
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
            let secret = by_user("c:\\SECRET.exe");
            note(&mut listener, &mut worker, secret, 3000);
            // Neither what a part of an excluded app copies, nor what an excluded part does.
            for path in ["C:\\typist\\typist.exe", "C:\\typist\\helper.exe"] {
                listener.settings.excluded = vec![path.into()];
                copy("typed");
                note(&mut listener, &mut worker, by_tool(), 3500);
            }
            listener.settings.paused = true;
            copy("paused");
            note(&mut listener, &mut worker, notepad(), 4000);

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
                let program = by_user(&format!("C:\\{name}.exe"));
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
                let source = by_user("C:\\editor.exe");
                let copied = listener.take(source, start + index as i64 * 1000);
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
                seen: None,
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
                    seen: None,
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
            Task::Record(copy) => worker.record(*copy).unwrap(),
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
            pass(&mut worker, Task::Record(copied.into()));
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
                Task::Record(listener.take(nobody(), 3).unwrap().into()),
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
            let paste = Job::PasteNext(Instant::now());
            for job in [Job::Copied(nobody()), paste, Job::Stop] {
                jobs.send(job).unwrap();
            }
            listener.run(&queue, &tasks);
            let order: Vec<_> = work
                .try_iter()
                .map(|task| match task {
                    Task::Record(_) => "record",
                    Task::Attach(..) => "attach",
                    Task::Complete(_) => "complete",
                    Task::Written(_) => "written",
                    Task::PasteNext => "paste",
                    Task::PasteTooLate => "too late",
                    Task::Settings(_) => "settings",
                    Task::Pause(_) => "pause",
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
            assert_eq!(copied.content.unwrap().text.as_deref(), Some("slow"));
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
                Task::Record(copy) => copy.content.unwrap().text,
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
        // A pause that waits behind something else counts as well.
        for (is_recording, pauses) in [(true, 0), (false, 1), (false, 0)] {
            let records = Arc::new(AtomicBool::new(is_recording));
            let unsaved = Arc::new(AtomicU64::new(pauses));
            let (recording, saving) = (records.clone(), unsaved.clone());
            let worker = std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(500));
                recording.store(false, Ordering::Release);
                saving.store(0, Ordering::Release);
            });
            let threads = [worker];
            await_end(&threads, &records, &unsaved, limit);
            assert_eq!(threads[0].is_finished(), is_recording || pauses > 0);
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
                assert_eq!(copied.content.unwrap().text.as_deref(), Some("copied"));
            }
        });
    }

    /// Makes what it has copied when somebody asks for it, or when it ends.
    extern "system" fn ending_source(
        window: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        if message == WM_RENDERFORMAT {
            give(wparam.0 as u32, &units("secret"));
            return LRESULT(0);
        }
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

    fn new_window() -> HWND {
        let (style, more) = (WINDOW_STYLE(0), WINDOW_EX_STYLE(0));
        let (class, none) = (w!("STATIC"), None);
        unsafe {
            CreateWindowExW(more, class, none, style, 0, 0, 0, 0, None, None, None, None).unwrap()
        }
    }

    /// The window of a program that has promised "secret" in two formats. Nobody asks for the second
    /// one until the program ends.
    fn promising_program() -> HWND {
        let window = new_window();
        unsafe {
            SetWindowLongPtrW(window, GWLP_WNDPROC, ending_source as *const () as isize);
            OpenClipboard(Some(window)).unwrap();
            EmptyClipboard().unwrap();
            for format in [13, RegisterClipboardFormatW(w!("Xuan Test"))] {
                let _ = SetClipboardData(format, None);
            }
            CloseClipboard().unwrap();
            window
        }
    }

    #[test]
    fn what_was_left_out_is_not_recorded_when_its_program_ends() {
        with_private_clipboard(|window| unsafe {
            for was_paused in [false, true] {
                let name = format!("recorder-left-{was_paused}");
                let (mut listener, mut worker) = (listener(), worker(&name, window));
                listener.settings.excluded = vec!["C:\\secret.exe".into()];
                listener.settings.paused = was_paused;
                let program = promising_program();
                let name = if was_paused { "other" } else { "secret" };
                let source = by_user(&format!("C:\\{name}.exe"));
                note(&mut listener, &mut worker, source, 1000);
                listener.settings.paused = false;

                let before = clipboard::state();
                DestroyWindow(program).unwrap();
                assert_ne!(clipboard::state(), before);
                assert_eq!(clipboard::read().unwrap().text.unwrap(), "secret");
                // Now it looks like a copy of the program that the user has gone to.
                note(&mut listener, &mut worker, by_nobody(), 9000);
                assert_eq!(recorded(&worker), []);
                copy("next");
                note(&mut listener, &mut worker, by_nobody(), 9500);
                assert_eq!(recorded(&worker), [entry("next", "reader", 9500)]);
            }
        });
    }

    #[test]
    fn a_copy_keeps_its_source_when_its_program_ends() {
        with_private_clipboard(|window| unsafe {
            let (mut listener, mut worker) = (listener(), worker("recorder-ended", window));
            let program = promising_program();
            note(&mut listener, &mut worker, by_user("C:\\editor.exe"), 1000);
            let before = clipboard::state();
            DestroyWindow(program).unwrap();
            assert_ne!(clipboard::state(), before);
            assert_eq!(clipboard::read().unwrap().text.unwrap(), "secret");
            // Now it looks like a copy of the program that the user has gone to.
            note(&mut listener, &mut worker, by_nobody(), 9000);
            assert_eq!(recorded(&worker), [entry("secret", "editor", 1000)]);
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
            assert_eq!(listener.take(first, 1).unwrap().content, None);
            let copied = listener.take(second, 2).unwrap();
            assert_eq!(copied.content.unwrap().text.as_deref(), Some("second"));
        });
    }

    #[test]
    fn what_another_program_copies_meanwhile_does_not_belong_to_the_first() {
        with_private_clipboard(|window| unsafe {
            let from = |name: &str| by_user(&format!("C:\\{name}.exe"));
            let other = new_window();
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
                    (listener, copied.unwrap().content)
                });
                if has_waited {
                    std::thread::sleep(Duration::from_millis(30));
                    copy_from(other, "secret");
                }
                let (mut listener, copied) = taker.join().unwrap();
                assert_eq!(copied, None);
                assert!(listener.take(from("secret"), 2).unwrap().is_left_out);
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
            let taker =
                std::thread::spawn(|| listener().take(nobody(), 1).unwrap().content.unwrap().text);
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
