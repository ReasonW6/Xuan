//! A panel of glass that is painted as a whole.
//!
//! All of it, its middle and its bent rim, comes from the same picture of the desktop and is shown at
//! once, so that no part of it can be behind another one. A thread of its own takes the pictures, and
//! paints the panel when something below it changes. When the panel itself changes, it is painted right
//! away by whoever draws it. Why it is done like that is in docs/adr/0008.

use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::*;
use windows::Win32::System::StationsAndDesktops::*;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::WindowsAndMessaging::*;

use super::desktop::Screen;
use super::glass::{Lens, is_empty, overlap};
use super::live::{Painter, Rim};
use super::magnifier::{MOST_HIDDEN, Magnifier, Session};
use super::{BELOW, screen_around};
use crate::paste::is_shown;
use crate::win::Result;

/// From one picture to the next while something below the panel changes or the panel moves, while
/// nothing did for a moment, for a while, and for long.
const PACES: [Duration; 4] = [
    Duration::from_millis(16),
    Duration::from_millis(33),
    Duration::from_millis(50),
    Duration::from_millis(100),
];
/// How long nothing has to change for the slower ones.
const MOMENT: Duration = Duration::from_secs(1);
const WHILE: Duration = Duration::from_secs(5);
const LONG: Duration = Duration::from_secs(30);
/// The panel does not move any more if it did not for this long.
const REST: Duration = Duration::from_millis(100);
/// How much of the desktop around the panel is in the pictures, so that it can be moved without waiting
/// for another one.
const MARGIN: i32 = 160;
/// Pictures get larger in such steps, as another size takes long.
const STEP: i32 = 64;
/// How long it may fail to take one before the compositor has to do, and how long to wait after each time.
const PATIENCE: Duration = Duration::from_secs(5);
/// How often it has to fail at least, because the computer may also have slept for longer than that.
const TRIES: u32 = 10;
const PAUSE: Duration = Duration::from_millis(250);

/// Where the panel is, and how it is made.
#[derive(Clone, Copy, PartialEq)]
pub struct Place {
    pub panel: HWND,
    /// Belongs to the panel and is below it.
    pub shadow: Option<HWND>,
    pub area: RECT,
    pub lens: Lens,
    pub scale: f32,
}

// Windows can be asked about from every thread.
unsafe impl Send for Place {}

impl Place {
    fn size(&self) -> (u32, u32) {
        let RECT {
            left,
            top,
            right,
            bottom,
        } = self.area;
        ((right - left).max(1) as u32, (bottom - top).max(1) as u32)
    }

    /// Whether the glass looks the same there.
    fn is_like(&self, other: &Self) -> bool {
        (self.area, self.lens, self.scale) == (other.area, other.lens, other.scale)
    }

    fn windows(&self) -> Vec<HWND> {
        [Some(self.panel), self.shadow]
            .into_iter()
            .flatten()
            .collect()
    }
}

#[derive(Default)]
struct State {
    /// Nothing while the panel does not have to be followed.
    place: Option<Place>,
    /// When that changed last, and whether much may look different soon.
    moved: Option<Instant>,
    hurries: bool,
    /// The last picture. Each has another number.
    picture: Option<(u64, Arc<Screen>)>,
    /// What the panel looks like at a place, until it takes that.
    painted: Option<(Place, u64, Rim)>,
    /// One that is not shown any more, for its memory.
    spare: Option<Rim>,
    has_failed: bool,
    ends: bool,
    /// To wake the thread, once it can be.
    thread: u32,
}

pub struct Scene {
    state: Arc<Mutex<State>>,
    thread: Option<JoinHandle<()>>,
    painter: Option<Painter>,
    /// What the panel shows, and from which picture.
    shown: Option<(Place, u64)>,
}

/// The first picture and what was painted from it, before the panel has appeared.
pub struct Begun {
    pub painter: Painter,
    pub screen: Screen,
    pub rim: Rim,
}

fn lock(state: &Mutex<State>) -> MutexGuard<'_, State> {
    state.lock().unwrap_or_else(|error| error.into_inner())
}

/// Something is waiting for the panel.
fn tell(panel: HWND) {
    let _ = unsafe { PostMessageW(Some(panel), BELOW, WPARAM(0), LPARAM(0)) };
}

/// Looks at what is below the panel at `place`, and returns whether the glass looks different with it.
fn look_below(painter: &mut Painter, place: &Place, screen: &Screen) -> bool {
    match screen.from(place.area) {
        Some((data, stride)) => painter.look_from(data, stride),
        // Beyond the edges of the screen they continue.
        None => painter.look(&screen.below(place.area)),
    }
}

/// Paints the panel at `place` above a picture.
fn paint(painter: &mut Option<Painter>, place: &Place, screen: &Screen, spare: Option<Rim>) -> Rim {
    let size = place.size();
    let painter = match painter {
        Some(painter) if painter.fits(place.scale, size) => painter,
        painter => painter.insert(Painter::of_all(&place.lens, place.scale, size)),
    };
    painter.set_color(&place.lens);
    look_below(painter, place, screen);
    painter.paint_over(spare)
}

/// Which part of the screen there should be a picture of.
fn around(panel: RECT, screen: RECT) -> RECT {
    let along = |start: i32, end: i32, first: i32, last: i32| {
        let wanted = end - start + 2 * MARGIN;
        let length = ((wanted + STEP - 1) / STEP * STEP).min(last - first);
        let from = ((start + end - length) / 2).clamp(first, last - length);
        (from, from + length)
    };
    let (left, right) = along(panel.left, panel.right, screen.left, screen.right);
    let (top, bottom) = along(panel.top, panel.bottom, screen.top, screen.bottom);
    RECT {
        left,
        top,
        right,
        bottom,
    }
}

/// Whether a picture of `area` is still enough for the panel, with some of the desktop around that.
fn is_enough(area: RECT, panel: RECT, screen: RECT, margin: i32) -> bool {
    let wanted = RECT {
        left: panel.left - margin,
        top: panel.top - margin,
        right: panel.right + margin,
        bottom: panel.bottom + margin,
    };
    let wanted = overlap(wanted, screen);
    is_empty(wanted) || overlap(wanted, area) == wanted
}

impl Scene {
    /// What takes the pictures is not reliable with several screens.
    pub fn is_possible() -> bool {
        unsafe { GetSystemMetrics(SM_CMONITORS) == 1 }
    }

    pub fn new() -> Self {
        Self {
            state: Arc::default(),
            thread: None,
            painter: None,
            shown: None,
        }
    }

    /// Takes the first picture for a panel at `area` before it covers that.
    pub fn begin(lens: &Lens, area: RECT, scale: f32) -> Result<Begun> {
        let screen = screen_around(area);
        let screen = Screen::capture_below(around(area, screen), screen, &[])?;
        let place = Place {
            panel: HWND::default(),
            shadow: None,
            area,
            lens: *lens,
            scale,
        };
        let mut painter = None;
        let rim = paint(&mut painter, &place, &screen, None);
        Ok(Begun {
            painter: painter.ok_or("没有画出面板")?,
            screen,
            rim,
        })
    }

    /// Goes on with that. `place` is where it was.
    pub fn go_on(&mut self, begun: Begun, place: Place) {
        self.painter = Some(begun.painter);
        let mut state = lock(&self.state);
        state.picture = Some((1, Arc::new(begun.screen)));
        state.painted = Some((place, 1, begun.rim));
    }

    /// Has to be called whenever the panel is drawn. Returns what its glass looks like, if that is not
    /// what it shows already. From now on it is followed if it `is_there`, and otherwise stays as it is.
    pub fn follow(&mut self, place: Place, is_there: bool) -> Option<Rim> {
        let mut state = lock(&self.state);
        let is_same = |known: Option<&Place>| known.is_some_and(|known| known.is_like(&place));
        let has_moved = !is_same(self.shown.as_ref().map(|(known, _)| known));
        let wanted = is_there.then_some(place);
        if state.place != wanted {
            state.place = wanted;
            if has_moved {
                state.moved = Some(Instant::now());
            }
            wake(&state);
        }
        if !has_moved {
            drop(state);
            self.start(is_there);
            return None;
        }
        let ready = state.painted.take();
        if let Some((known, number, rim)) = ready.filter(|(known, ..)| known.is_like(&place)) {
            self.shown = Some((known, number));
            return Some(rim);
        }
        let picture = state.picture.clone();
        drop(state);
        let (number, screen) = picture.unwrap_or_else(|| {
            let around = around(place.area, screen_around(place.area));
            let screen = Screen::capture_without(around, &place.windows())
                .unwrap_or_else(|_| Screen::plain(place.area, place.lens.color));
            let screen = Arc::new(screen);
            lock(&self.state).picture.get_or_insert((1, screen)).clone()
        });
        let spare = lock(&self.state).spare.take();
        let rim = paint(&mut self.painter, &place, &screen, spare);
        self.shown = Some((place, number));
        self.start(is_there);
        Some(rim)
    }

    /// Loading what takes the pictures is a lot of work, so it waits until the panel has appeared.
    fn start(&mut self, is_there: bool) {
        if is_there && self.thread.is_none() {
            let state = Arc::clone(&self.state);
            self.thread = Some(std::thread::spawn(move || {
                if watch(&state).is_err() {
                    let mut state = lock(&state);
                    state.has_failed = true;
                    if let Some(place) = state.place {
                        tell(place.panel);
                    }
                }
            }));
        }
    }

    /// What the glass looks like by now, if something below it has changed.
    pub fn next(&mut self) -> Option<Rim> {
        let (place, number) = self.shown?;
        let mut state = lock(&self.state);
        // It was painted for where the panel has been.
        let painted = state.painted.take();
        if let Some((_, number, rim)) = painted.filter(|(at, ..)| at.is_like(&place)) {
            self.shown = Some((place, number));
            return Some(rim);
        }
        // While the panel moves, that is not done by the thread, which would always be late.
        let is_moving = state.moved.is_some_and(|at| at.elapsed() < REST);
        let (newer, screen) = state.picture.clone().filter(|_| is_moving)?;
        if newer == number {
            return None;
        }
        let spare = state.spare.take();
        drop(state);
        let rim = paint(&mut self.painter, &place, &screen, spare);
        self.shown = Some((place, newer));
        Some(rim)
    }

    /// Takes back what is not shown any more.
    pub fn reuse(&self, rim: Option<Rim>) {
        if rim.is_some() {
            lock(&self.state).spare = rim;
        }
    }

    /// The panel keeps the glass that it has, until it is followed again.
    pub fn stop(&mut self) {
        let mut state = lock(&self.state);
        (state.place, state.painted) = (None, None);
        wake(&state);
    }

    /// Looks at once, because something is about to change.
    pub fn hurry(&self) {
        let mut state = lock(&self.state);
        state.hurries = true;
        wake(&state);
    }

    /// No pictures can be taken.
    pub fn has_failed(&self) -> bool {
        lock(&self.state).has_failed
    }
}

impl Drop for Scene {
    fn drop(&mut self) {
        {
            let mut state = lock(&self.state);
            state.ends = true;
            wake(&state);
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn wake(state: &State) {
    if state.thread != 0 {
        let _ = unsafe { PostThreadMessageW(state.thread, WM_NULL, WPARAM(0), LPARAM(0)) };
    }
}

/// The windows of this thread need their messages processed. Ends when it is woken.
fn wait(time: Option<Duration>) {
    let time = time.map_or(INFINITE, |time| time.as_millis() as u32);
    unsafe {
        MsgWaitForMultipleObjectsEx(None, time, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
        let mut message = MSG::default();
        while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
            DispatchMessageW(&message);
        }
    }
}

fn watch(shared: &Mutex<State>) -> Result<()> {
    unsafe {
        // There is a queue for messages from now on.
        let _ = PeekMessageW(&mut MSG::default(), None, 0, 0, PM_NOREMOVE);
        lock(shared).thread = GetCurrentThreadId();
    }
    let session = loop {
        match Session::new() {
            Ok(session) => break session,
            Err(error) if is_desktop_shown() => return Err(error),
            Err(_) => wait(Some(PAUSE)),
        }
        if lock(shared).ends {
            return Ok(());
        }
    };
    // For a panel that rests, and with more of the desktop around it for one that moves. The first one
    // has much less to do.
    let (mut near, mut wide): (Option<Magnifier>, Option<Magnifier>) = (None, None);
    let mut painter: Option<Painter> = None;
    // For what it was painted last, by this thread.
    let mut done: Option<(Place, u64)> = None;
    let mut source = RECT::default();
    let mut changed = Instant::now();
    // Since when no picture could be taken, and how often.
    let mut failed: Option<(Instant, u32)> = None;
    let begun = Instant::now();
    let mut prepared: Option<Instant> = None;
    loop {
        let start = Instant::now();
        let (place, is_moving) = {
            let mut state = lock(shared);
            if state.ends {
                return Ok(());
            }
            if std::mem::take(&mut state.hurries) {
                changed = start;
            }
            let is_moving = state.moved.is_some_and(|at| at.elapsed() < REST);
            (state.place, is_moving)
        };
        let Some(place) = place else {
            (done, failed) = (None, None);
            wait(None);
            continue;
        };
        let screen = screen_around(place.area);
        // It can be moved off the screen as a whole, or that is turned off.
        if is_empty(overlap(place.area, screen)) {
            failed = None;
            wait(Some(WHILE));
            continue;
        }
        // While Windows asks for permission or the screen is locked, a failure says nothing, and trying
        // again and again would load a graphics driver each time.
        if failed.is_some() && !is_desktop_shown() {
            failed = Some((start, 0));
            wait(Some(PAUSE));
            continue;
        }
        let used = if is_moving {
            // Another place makes the next picture take longer, and another size even more so.
            if !is_enough(source, place.area, screen, MARGIN / 3) {
                source = around(place.area, screen);
            }
            if let Some(near) = &mut near {
                near.forget();
            }
            &mut wide
        } else {
            source = overlap(place.area, screen);
            if let Some(wide) = &mut wide {
                wide.forget();
            }
            &mut near
        };
        let picture = match look(&session, used, source, &hidden_for(&place, source)) {
            Ok(picture) => picture,
            Err(error) => {
                let (since, tries) = failed.get_or_insert((start, 0));
                *tries += 1;
                if *tries >= TRIES && since.elapsed() > PATIENCE {
                    return Err(error);
                }
                wait(Some(PAUSE));
                continue;
            }
        };
        failed = None;
        let is_new = picture.is_some();
        let mut old = None;
        let (number, screen) = {
            let mut state = lock(shared);
            let number = state.picture.as_ref().map_or(0, |(number, _)| *number);
            match picture {
                Some(picture) => {
                    changed = start;
                    old = state.picture.take();
                    state.picture.insert((number + 1, picture)).clone()
                }
                None => match &state.picture {
                    Some(picture) => picture.clone(),
                    None => return Err("无法截取屏幕".into()),
                },
            }
        };
        if let (Some((_, old)), Some(used)) = (old, used) {
            used.reuse(old);
        }
        if is_moving {
            changed = start;
            // The panel is painted elsewhere meanwhile, so it shows something else by now.
            done = None;
            if is_new {
                tell(place.panel);
            }
        } else if done
            .as_ref()
            .is_none_or(|(at, before)| *before != number || !at.is_like(&place))
        {
            let is_there = |(at, _): &(Place, u64)| at.is_like(&place);
            let was_there = done.as_ref().is_some_and(is_there);
            let mut spare = lock(shared).spare.take();
            let rim = paint_if_new(&mut painter, &place, &screen, was_there, &mut spare);
            if spare.is_some() {
                lock(shared).spare = spare;
            }
            if let Some(rim) = rim {
                let mut state = lock(shared);
                if state.place.is_some_and(|now| now.is_like(&place)) {
                    state.painted = Some((place, number, rim));
                    tell(place.panel);
                }
            }
            done = Some((place, number));
        }
        drop(screen);
        // Making it takes a while, and the panel is not to wait for that when it is moved. Above a video
        // there is no better moment than any other.
        let is_time = changed.elapsed() > MOMENT / 2 || begun.elapsed() > 2 * MOMENT;
        let is_due = is_time && prepared.is_none_or(|at| at.elapsed() > WHILE);
        if !is_moving && wide.is_none() && is_due {
            prepared = Some(start);
            let area = around(place.area, screen_around(place.area));
            let size = (area.right - area.left, area.bottom - area.top);
            wide = session.magnifier(size).ok();
        }

        let pace = match changed.elapsed() {
            time if time < MOMENT => PACES[0],
            time if time < WHILE => PACES[1],
            time if time < LONG => PACES[2],
            _ => PACES[3],
        };
        let left = pace.saturating_sub(start.elapsed());
        if pace == PACES[0] {
            // Waiting for messages would take until the next tick of the clock.
            std::thread::sleep(left);
            wait(Some(Duration::ZERO));
        } else {
            wait(Some(left));
        }
    }
}

/// Takes a picture of an area, with something that can take pictures of this size.
fn look<'a>(
    session: &'a Session,
    used: &mut Option<Magnifier<'a>>,
    area: RECT,
    hidden: &[HWND],
) -> Result<Option<Arc<Screen>>> {
    let size = (area.right - area.left, area.bottom - area.top);
    if used.as_ref().is_none_or(|it| it.size() != size) {
        drop(used.take());
        *used = Some(session.magnifier(size)?);
    }
    let Some(magnifier) = used else {
        unreachable!("made above");
    };
    let result = magnifier.look(area, hidden);
    if result.is_err() {
        // Nobody knows what it would show the next time.
        *used = None;
    }
    result
}

/// Whether the screen shows the desktop of the user, and not one that belongs to Windows.
fn is_desktop_shown() -> bool {
    let name = |desktop: HDESK| unsafe {
        let mut name = [0u16; 64];
        let (to, size) = (Some(name.as_mut_ptr().cast()), size_of_val(&name) as u32);
        GetUserObjectInformationW(HANDLE(desktop.0), UOI_NAME, to, size, None).ok()?;
        Some(name)
    };
    unsafe {
        let shown = OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, DESKTOP_READOBJECTS);
        shown.is_ok_and(|shown| {
            let own = GetThreadDesktop(GetCurrentThreadId()).ok().and_then(name);
            let is_own = own.is_some() && name(shown) == own;
            let _ = CloseDesktop(shown);
            is_own
        })
    }
}

/// The same as [`paint`], but nothing if the glass still looks as it did, unless it is in another place.
fn paint_if_new(
    painter: &mut Option<Painter>,
    place: &Place,
    screen: &Screen,
    was_there: bool,
    spare: &mut Option<Rim>,
) -> Option<Rim> {
    let known = painter
        .as_mut()
        .filter(|painter| was_there && painter.fits(place.scale, place.size()));
    if let Some(painter) = known {
        return look_below(painter, place, screen).then(|| painter.paint_over(spare.take()));
    }
    Some(paint(painter, place, screen, spare.take()))
}

/// The panel and what is above it: the words that an input method offers, for example.
fn hidden_for(place: &Place, area: RECT) -> Vec<HWND> {
    let mut windows = place.windows();
    let mut window = place.panel;
    unsafe {
        while let Ok(above) = GetWindow(window, GW_HWNDPREV) {
            let mut covered = RECT::default();
            if windows.len() == MOST_HIDDEN {
                break;
            }
            let is_seen = is_shown(above)
                && GetWindowRect(above, &mut covered).is_ok()
                && !is_empty(overlap(covered, area));
            if is_seen && !windows.contains(&above) {
                windows.push(above);
            }
            window = above;
        }
    }
    windows
}

#[cfg(test)]
mod tests {
    use windows::Win32::Graphics::Gdi::*;
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::core::w;

    use super::super::canvas::rect;
    use super::super::theme::Theme;
    use super::*;
    use crate::image::Pixels;
    use crate::settings::{Material, Settings, Theme as Choice};

    const SIZE: (i32, i32) = (380, 560);
    const SCREEN: RECT = RECT {
        left: 0,
        top: 0,
        right: 1920,
        bottom: 1080,
    };

    fn at(left: i32, top: i32) -> RECT {
        RECT {
            left,
            top,
            right: left + SIZE.0,
            bottom: top + SIZE.1,
        }
    }

    fn place(left: i32, top: i32) -> Place {
        let settings = Settings {
            material: Material::Glass,
            theme: Choice::Light,
            ..Default::default()
        };
        let whole = rect(0.0, 0.0, SIZE.0 as f32, SIZE.1 as f32);
        Place {
            panel: HWND::default(),
            shadow: None,
            area: at(left, top),
            lens: Theme::new(&settings).panel(whole, 0.2),
            scale: 1.0,
        }
    }

    /// Dark on the left and bright on the right of 960.
    fn screen(area: RECT) -> Arc<Screen> {
        let (width, height) = (area.right - area.left, area.bottom - area.top);
        let color = |x: i32| if x < 960 { [20; 4] } else { [240; 4] };
        let row: Vec<u8> = (area.left..area.right).flat_map(color).collect();
        let pixels = Pixels {
            width: width as u32,
            height: height as u32,
            data: row.repeat(height as usize),
        };
        Arc::new(Screen::new(area, pixels))
    }

    fn green(rim: &Rim, x: i32, y: i32) -> u8 {
        rim.pixel(x, y).unwrap()[1]
    }

    /// Next to the edges, where it bends, and in the middle.
    fn samples(rim: &Rim) -> [u8; 5] {
        [(3, 280), (20, 280), (190, 280), (376, 280), (190, 4)].map(|(x, y)| green(rim, x, y))
    }

    #[test]
    fn a_picture_has_room_to_move_the_panel_and_ends_with_the_screen() {
        for (left, top) in [(700, 300), (0, 0), (1540, 520), (-200, 900)] {
            let panel = at(left, top);
            let area = around(panel, SCREEN);
            assert_eq!(overlap(area, SCREEN), area);
            assert_eq!(
                (area.right - area.left, area.bottom - area.top),
                (704, 896),
                "all of them are as large"
            );
            assert!(is_enough(area, panel, SCREEN, MARGIN / 2), "{panel:?}");
        }
        let area = around(at(700, 300), SCREEN);
        assert!(is_enough(area, at(760, 300), SCREEN, MARGIN / 3));
        assert!(!is_enough(area, at(1000, 300), SCREEN, MARGIN / 3));
        // A screen that is hardly larger than the panel.
        let small = RECT {
            right: 400,
            bottom: 600,
            ..SCREEN
        };
        assert_eq!(around(at(10, 10), small), small);
    }

    #[test]
    fn glass_is_painted_at_once_where_the_panel_has_moved() {
        let mut scene = Scene::new();
        lock(&scene.state).picture = Some((1, screen(SCREEN)));
        let dark = samples(&scene.follow(place(400, 200), false).unwrap());
        assert!(dark.iter().all(|shade| *shade == dark[0]), "{dark:?}");
        assert!(scene.follow(place(400, 200), false).is_none());
        let bright = samples(&scene.follow(place(1200, 200), false).unwrap());
        assert!(
            bright
                .iter()
                .all(|shade| *shade == bright[0] && *shade > dark[0] + 50)
        );
        // Another color as well.
        let mut other = place(1200, 200);
        other.lens.tint = 0.9;
        assert!(scene.follow(other, false).is_some());
    }

    #[test]
    fn what_was_painted_for_another_place_is_not_shown() {
        let mut scene = Scene::new();
        lock(&scene.state).picture = Some((1, screen(SCREEN)));
        let (here, there) = (place(400, 200), place(1200, 200));
        let rim = scene.follow(here, false).unwrap();
        lock(&scene.state).painted = Some((there, 2, rim.clone()));
        assert!(scene.next().is_none());
        lock(&scene.state).painted = Some((here, 2, rim));
        assert!(scene.next().is_some() && scene.next().is_none());
    }

    #[test]
    fn a_panel_that_moves_shows_what_changes_below_it() {
        let mut scene = Scene::new();
        lock(&scene.state).picture = Some((1, screen(SCREEN)));
        // Nobody takes pictures for it, but it is wanted.
        scene.thread = Some(std::thread::spawn(|| ()));
        scene.follow(place(400, 200), true).unwrap();
        assert!(scene.next().is_none());
        // However long painting has taken, it has moved just now.
        lock(&scene.state).moved = Some(Instant::now() + REST);
        lock(&scene.state).picture = Some((2, screen(SCREEN)));
        assert!(scene.next().is_some() && scene.next().is_none());
        // Once it rests, the thread does that.
        lock(&scene.state).moved = Instant::now().checked_sub(REST);
        lock(&scene.state).picture = Some((3, screen(SCREEN)));
        assert!(scene.next().is_none());
    }

    extern "system" fn window_proc(
        window: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        unsafe { DefWindowProcW(window, message, wparam, lparam) }
    }

    /// At the very bottom of all windows.
    fn window_at(area: RECT, is_shown: bool) -> HWND {
        unsafe {
            let instance = GetModuleHandleW(None).unwrap().into();
            let class = WNDCLASSW {
                lpfnWndProc: Some(window_proc),
                hInstance: instance,
                lpszClassName: w!("XuanBelow"),
                ..Default::default()
            };
            RegisterClassW(&class);
            let window = CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                w!("XuanBelow"),
                None,
                WS_POPUP,
                area.left,
                area.top,
                area.right - area.left,
                area.bottom - area.top,
                None,
                None,
                Some(instance),
                None,
            )
            .unwrap();
            let mut flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE;
            if is_shown {
                flags |= SWP_SHOWWINDOW;
            }
            SetWindowPos(window, Some(HWND_BOTTOM), 0, 0, 0, 0, flags).unwrap();
            window
        }
    }

    /// It takes pictures of the real screen, but keeps none of them. A window flashes behind all others,
    /// so one of those should cover the middle of the screen.
    #[test]
    #[ignore]
    fn all_of_the_glass_follows_the_desktop_at_once() {
        crate::win::initialize_com();
        assert!(is_desktop_shown());
        let large = RECT {
            left: 700,
            top: 150,
            right: 1500,
            bottom: 1010,
        };
        // The one that comes last is the lowest.
        let panel = window_at(at(900, 300), false);
        let below = window_at(large, true);
        let fill = |shade: u32| unsafe {
            let context = GetDC(Some(below));
            let brush = CreateSolidBrush(COLORREF(shade * 0x010101));
            let _ = FillRect(context, &whole_of(large), brush);
            let _ = DeleteObject(brush.into());
            ReleaseDC(Some(below), context);
            let _ = GdiFlush();
        };
        fill(0);
        let place = Place {
            panel,
            ..place(900, 300)
        };
        let mut scene = Scene::new();
        scene.follow(place, true).unwrap();
        for (still, shade) in [(1500, 255), (300, 0), (300, 255), (1500, 0), (6000, 255)] {
            std::thread::sleep(Duration::from_millis(still));
            while scene.next().is_some() {}
            fill(shade);
            let start = Instant::now();
            loop {
                assert!(start.elapsed() < Duration::from_secs(3) && !scene.has_failed());
                let Some(rim) = scene.next() else {
                    std::thread::sleep(Duration::from_millis(1));
                    continue;
                };
                let shades = samples(&rim);
                assert!(
                    shades.iter().all(|it| it.abs_diff(shades[0]) <= 1),
                    "{shades:?}"
                );
                if (shades[0] > 200) == (shade > 0) {
                    break;
                }
            }
            println!("{still} ms still: {:.1?}", start.elapsed());
        }
        drop(scene);
        unsafe {
            let _ = DestroyWindow(below);
            let _ = DestroyWindow(panel);
        }
    }

    fn whole_of(area: RECT) -> RECT {
        RECT {
            left: 0,
            top: 0,
            right: area.right - area.left,
            bottom: area.bottom - area.top,
        }
    }
}
