//! Size of the panel, where its parts are, and how the mouse changes it.

use windows::Win32::Foundation::{POINT, RECT};
use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONEAREST, MonitorFromWindow};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::PCWSTR;

use super::app::{Action, App, Drag, View};
use super::canvas::{Canvas, Rect, rect};
use super::desktop::move_panel;
use super::edit::space_for_inks;
use super::list::SIDE;
use super::preview::AROUND;
use super::widgets::MARGIN;
use super::work_area;
use crate::settings::PanelSize;

/// Everything still fits at this size.
pub const MINIMUM: PanelSize = PanelSize {
    width: 340,
    height: 400,
};
/// How close to an edge the mouse has to be to drag it.
pub const BORDER: f32 = 4.0;
/// The same along the edges near a corner, which moves both.
const CORNER: f32 = 14.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Frame {
    pub width: f32,
    pub height: f32,
}

impl Frame {
    pub fn new((width, height): (u32, u32), scale: f32) -> Self {
        Self {
            width: width as f32 / scale,
            height: height as f32 / scale,
        }
    }

    pub fn full(&self) -> Rect {
        rect(0.0, 0.0, self.width, self.height)
    }

    /// Strip above everything else by which the panel can be moved.
    fn grip(&self) -> Rect {
        rect(0.0, 0.0, self.width, self.header().y)
    }

    /// The row at the top of every page.
    pub fn header(&self) -> Rect {
        rect(MARGIN, 18.0, self.width - 2.0 * MARGIN, 38.0)
    }

    /// The button at its left end that leads back to the list.
    pub fn back(&self) -> Rect {
        let Rect { x, y, height, .. } = self.header();
        // Its arrow is above the start of the texts on the sheets.
        rect(x - 1.0, y, height, height)
    }

    /// The row of tabs below it.
    pub fn tabs(&self) -> Rect {
        rect(MARGIN, 64.0, self.width - 2.0 * MARGIN, 28.0)
    }

    /// What scrolls below the tabs.
    pub fn list(&self) -> Rect {
        rect(0.0, 98.0, self.width, self.height - 98.0)
    }

    /// The sheet that the content of the preview lies on.
    pub fn sheet(&self) -> Rect {
        rect(
            MARGIN,
            66.0,
            self.width - 2.0 * MARGIN,
            self.height - 66.0 - 60.0,
        )
    }

    /// How many lines of text and of code entries show at most.
    pub fn most_lines(&self) -> (u32, u32) {
        if self.height >= 700.0 { (3, 6) } else { (2, 4) }
    }

    /// Space to the left and right of the text of the filters, whose texts and the gap between them
    /// have this width in all.
    /// Narrow panels have less of it. The first one always has [`SIDE`], so that its text stands
    /// above those of the entries.
    pub fn tab_padding(&self, texts: f32) -> f32 {
        ((self.tabs().width - texts - 2.0 * SIDE) / 12.0).clamp(5.0, SIDE)
    }

    /// The edges at a point: -1 for left or top, 1 for right or bottom. `round` is the radius of the
    /// corners that the panel draws itself.
    fn edges_at(&self, (x, y): (f32, f32), round: f32) -> (i32, i32) {
        let side = |at: f32, length: f32, reach: f32| {
            i32::from(at >= length - reach) - i32::from(at < reach)
        };
        let near = |reach| (side(x, self.width, reach), side(y, self.height, reach));
        // What can be seen of a round corner is further inside.
        let beyond = |at: f32, length: f32| (at - length / 2.0).abs() - length / 2.0 + round;
        let (across, down) = (beyond(x, self.width), beyond(y, self.height));
        let is_on_rim = across > 0.0 && down > 0.0 && across.hypot(down) > round - BORDER;
        if near(BORDER) == (0, 0) && !is_on_rim {
            return (0, 0);
        }
        near(CORNER.max(round))
    }
}

/// The panel follows the mouse, or some of its edges do.
pub struct WindowDrag {
    /// As in [`Frame::edges_at`]; without any, the whole panel moves.
    edges: (i32, i32),
    /// Mouse and window on the screen when the drag began.
    from: POINT,
    area: RECT,
    /// Size of the panel at that time.
    before: Frame,
}

/// The panel was made larger for a picture.
pub struct Growth {
    before: RECT,
    after: RECT,
    scale: f32,
}

/// The size to remember. A side that was not changed may be shorter than the remembered one only
/// because the screen is too small for it.
fn changed_size(stored: PanelSize, before: Frame, after: Frame) -> PanelSize {
    let side = |stored: i32, before: f32, after: f32| {
        if before.round() == after.round() {
            stored
        } else {
            after.round() as i32
        }
    };
    PanelSize {
        width: side(stored.width, before.width, after.width),
        height: side(stored.height, before.height, after.height),
    }
}

fn dragged(area: RECT, edges: (i32, i32), (dx, dy): (i32, i32), minimum: (i32, i32)) -> RECT {
    let RECT {
        mut left,
        mut top,
        mut right,
        mut bottom,
    } = area;
    if edges == (0, 0) {
        return RECT {
            left: left + dx,
            top: top + dy,
            right: right + dx,
            bottom: bottom + dy,
        };
    }
    match edges.0 {
        -1 => left = (left + dx).min(right - minimum.0),
        1 => right = (right + dx).max(left + minimum.0),
        _ => {}
    }
    match edges.1 {
        -1 => top = (top + dy).min(bottom - minimum.1),
        1 => bottom = (bottom + dy).max(top + minimum.1),
        _ => {}
    }
    RECT {
        left,
        top,
        right,
        bottom,
    }
}

/// The panel with enough room for a picture, around the same middle. Without need it stays as it
/// is.
/// Where something with this length begins if it has the same middle, but within some limits.
fn around_middle((from, to): (i32, i32), length: i32, (start, end): (i32, i32)) -> i32 {
    ((from + to) / 2 - length / 2).min(end - length).max(start)
}

/// A panel that shrinks where the user moved it: below the same point of its upper edge.
fn shrunk(area: RECT, work: RECT, (width, height): (i32, i32)) -> RECT {
    let left = around_middle((area.left, area.right), width, (work.left, work.right));
    let top = area.top.min(work.bottom - height).max(work.top);
    RECT {
        left,
        top,
        right: left + width,
        bottom: top + height,
    }
}

fn grown(before: RECT, work: RECT, picture: (u32, u32), around: (i32, i32)) -> RECT {
    let (width, height) = (before.right - before.left, before.bottom - before.top);
    // Some of the screen stays visible around the panel.
    let most = |length: i32| (length as f32 * 0.84) as i32;
    let (most_width, most_height) = (
        most(work.right - work.left).max(width),
        most(work.bottom - work.top).max(height),
    );
    let (across, down) = (picture.0.max(1) as f32, picture.1.max(1) as f32);
    let fits = |space: i32, around: i32, length: f32| ((space - around) as f32 / length).min(1.0);
    let across_factor = fits(most_width, around.0, across);
    // Long pictures scroll.
    let factor = if down > 2.2 * across {
        across_factor
    } else {
        across_factor.min(fits(most_height, around.1, down))
    };
    let needed = |length: f32, around: i32| (length * factor).ceil() as i32 + around;
    let width = needed(across, around.0).clamp(width, most_width);
    let height = needed(down, around.1).clamp(height, most_height);
    let (left, top) = (
        around_middle((before.left, before.right), width, (work.left, work.right)),
        around_middle((before.top, before.bottom), height, (work.top, work.bottom)),
    );
    if (width, height) == (before.right - before.left, before.bottom - before.top) {
        return before;
    }
    RECT {
        left,
        top,
        right: left + width,
        bottom: top + height,
    }
}

fn mouse_on_screen() -> POINT {
    let mut mouse = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut mouse);
    }
    mouse
}

impl App {
    /// A short line that shows where the panel can be grabbed.
    pub fn draw_grip(&mut self, canvas: &mut Canvas) {
        let grip = self.frame.grip();
        let hover = self.hover(canvas, "grip", grip);
        let moving = matches!(&self.drag, Some(Drag::Window(drag)) if drag.edges == (0, 0));
        let strength = hover.max(f32::from(u8::from(moving)));
        let line = rect((self.frame.width - 28.0) / 2.0, 7.0, 28.0, 4.0);
        canvas.fill(line, 2.0, self.theme.text.alpha(0.14 + 0.2 * strength));
        self.on_click(canvas, grip, Action::Move);
    }

    /// The introduction is laid out for one size only.
    fn edges(&self, mouse: (f32, f32)) -> (i32, i32) {
        if self.view == View::Welcome {
            (0, 0)
        } else {
            self.frame.edges_at(mouse, self.theme.corner)
        }
    }

    /// Whether pressing the mouse here drags the panel and not something in it.
    pub fn window_drag_at(&self, mouse: (f32, f32), action: Option<&Action>) -> Option<Drag> {
        let edges = self.edges(mouse);
        // Between the controls at the top, there is nothing else to press.
        let moves = match action {
            Some(Action::Move) => true,
            None => mouse.1 < self.frame.list().y,
            _ => false,
        };
        if edges == (0, 0) && !moves {
            return None;
        }
        Some(Drag::Window(WindowDrag {
            edges,
            from: mouse_on_screen(),
            area: self.window_area(),
            before: self.frame,
        }))
    }

    pub fn drag_window(&mut self) {
        let Some(Drag::Window(drag)) = &self.drag else {
            return;
        };
        let mouse = mouse_on_screen();
        let distance = (mouse.x - drag.from.x, mouse.y - drag.from.y);
        let area = dragged(drag.area, drag.edges, distance, self.pixels(MINIMUM));
        // The mouse can be reported more than once for a frame, and is where it was by then.
        if area != self.window_area() {
            self.place_window(area);
        }
    }

    pub fn finish_drag(&mut self) {
        match self.drag.take() {
            Some(Drag::Tint) => self.save_settings(),
            Some(Drag::Sketch) => self.finish_gesture(),
            // A panel that grew for a picture is not as large as the user wants it to be.
            Some(Drag::Window(_)) if self.has_grown() => {}
            Some(Drag::Window(drag)) if drag.edges != (0, 0) => {
                self.keep_size(changed_size(
                    self.settings.panel_size,
                    drag.before,
                    self.frame,
                ));
            }
            _ => {}
        }
    }

    fn has_grown(&self) -> bool {
        let editor = self.editor.as_ref();
        editor.is_some_and(|editor| editor.growth.is_some())
    }

    /// Whether the mouse is changing the size at the moment.
    pub fn resizes(&self) -> bool {
        matches!(&self.drag, Some(Drag::Window(drag)) if drag.edges != (0, 0))
    }

    /// Makes room for changing a picture, as far as the screen allows.
    pub fn grow_for(&mut self, picture: (u32, u32)) -> Option<Growth> {
        // A drag would go on from where the panel was.
        if matches!(self.drag, Some(Drag::Window(_))) {
            self.finish_drag();
        }
        let before = self.window_area();
        let work = work_area(unsafe { MonitorFromWindow(self.window, MONITOR_DEFAULTTONEAREST) });
        let sheet = self.frame.sheet();
        let around = (
            ((self.frame.width - sheet.width + 2.0 * AROUND) * self.scale) as i32,
            ((self.frame.height - sheet.height + 2.0 * AROUND) * self.scale) as i32,
        );
        let mut area = grown(before, work, picture, around);
        let width = (area.right - area.left) as f32 / self.scale;
        let inks = (space_for_inks(width) * self.scale) as i32;
        if inks > 0 {
            area = grown(before, work, picture, (around.0, around.1 + inks));
        }
        if area == before {
            return None;
        }
        self.place_window(area);
        Some(Growth {
            before,
            after: area,
            scale: self.scale,
        })
    }

    /// Undoes [`grow_for`](Self::grow_for).
    pub fn shrink(&mut self, growth: Growth) {
        // A drag would go on with the large panel, and its size would be remembered.
        self.drag.take_if(|drag| matches!(drag, Drag::Window(_)));
        let RECT {
            left,
            top,
            right,
            bottom,
        } = growth.before;
        let now = self.window_area();
        let area = if now == growth.after && self.scale == growth.scale {
            growth.before
        } else {
            // Moved, perhaps to a screen with another scale.
            let pixels = |length: i32| (length as f32 * self.scale / growth.scale).round() as i32;
            let monitor = unsafe { MonitorFromWindow(self.window, MONITOR_DEFAULTTONEAREST) };
            let size = (pixels(right - left), pixels(bottom - top));
            shrunk(now, work_area(monitor), size)
        };
        self.place_window(area);
        // Some may have been made for the large panel.
        self.pictures.clear();
    }

    /// The next panel gets this size.
    fn keep_size(&mut self, size: PanelSize) {
        // Pictures were stretched until now.
        self.pictures.clear();
        if size != self.settings.panel_size {
            self.settings.panel_size = size;
            self.save_settings();
        }
    }

    pub fn reset_size(&mut self) {
        let RECT { left, top, .. } = self.window_area();
        let (width, height) = self.pixels(PanelSize::default());
        let work = work_area(unsafe { MonitorFromWindow(self.window, MONITOR_DEFAULTTONEAREST) });
        let left = left.min(work.right - width).max(work.left);
        let top = top.min(work.bottom - height).max(work.top);
        self.place_window(RECT {
            left,
            top,
            right: left + width,
            bottom: top + height,
        });
        self.keep_size(PanelSize::default());
    }

    /// The panel is on a screen with another scale now, for which Windows suggests `area`.
    pub fn rescale(&mut self, scale: f32, area: RECT) {
        self.scale = scale;
        self.pictures.clear();
        // Pictures are as large as their pixels, so their rows change even if the panel does not.
        self.anchor_scroll();
        self.place_window(area);
        self.resized = true;
        if let Some(Drag::Window(drag)) = &mut self.drag {
            (drag.from, drag.area) = (mouse_on_screen(), area);
        }
    }

    fn pixels(&self, size: PanelSize) -> (i32, i32) {
        size.pixels(self.scale)
    }

    pub fn window_area(&self) -> RECT {
        let mut area = RECT::default();
        unsafe {
            let _ = GetWindowRect(self.window, &mut area);
        }
        area
    }

    fn place_window(&mut self, area: RECT) {
        let (width, height) = (area.right - area.left, area.bottom - area.top);
        // What the screen shows in the old place is not the panel any more.
        self.forget_page();
        move_panel(self.window, area, self.shadow.as_mut());
        self.size = (width as u32, height as u32);
        let frame = Frame::new(self.size, self.scale);
        if frame == self.frame {
            return;
        }
        if frame.width != self.frame.width || frame.most_lines() != self.frame.most_lines() {
            self.anchor_scroll();
        }
        self.frame = frame;
        self.resized = true;
    }

    pub fn cursor(&self) -> PCWSTR {
        let edges = match (&self.drag, self.mouse) {
            (Some(Drag::Window(drag)), _) => drag.edges,
            (None, Some(mouse)) => self.edges(mouse),
            _ => (0, 0),
        };
        match edges {
            (0, 0) if self.over_text() => IDC_IBEAM,
            (0, 0) => self.editor_cursor().unwrap_or(IDC_ARROW),
            (0, _) => IDC_SIZENS,
            (_, 0) => IDC_SIZEWE,
            (x, y) if x == y => IDC_SIZENWSE,
            _ => IDC_SIZENESW,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::Event;
    use super::super::app::tests::{glass_app, hidden_canvas};
    use super::super::canvas::Backdrop;
    use super::*;
    use crate::win::with_private_clipboard;

    const FRAME: Frame = Frame {
        width: 380.0,
        height: 560.0,
    };
    const AREA: RECT = RECT {
        left: 100,
        top: 100,
        right: 480,
        bottom: 660,
    };

    fn drag(edges: (i32, i32), distance: (i32, i32)) -> [i32; 4] {
        let area = dragged(AREA, edges, distance, (340, 400));
        [area.left, area.top, area.right, area.bottom]
    }

    #[test]
    fn edges_and_corners_are_found() {
        for round in [0.0, 26.0] {
            assert_eq!(FRAME.edges_at((2.0, 300.0), round), (-1, 0));
            assert_eq!(FRAME.edges_at((379.0, 300.0), round), (1, 0));
            assert_eq!(FRAME.edges_at((200.0, 1.0), round), (0, -1));
            assert_eq!(FRAME.edges_at((370.0, 558.0), round), (1, 1));
            assert_eq!(FRAME.edges_at((2.0, 550.0), round), (-1, 1));
            // Buttons near a corner are not part of it.
            assert_eq!(FRAME.edges_at((14.0, 14.0), round), (0, 0));
            assert_eq!(FRAME.edges_at((190.0, 280.0), round), (0, 0));
        }
        assert_eq!(FRAME.edges_at((10.0, 10.0), 0.0), (0, 0));
    }

    #[test]
    fn round_corners_can_be_grabbed_where_they_are_seen() {
        for step in 1..90 {
            let (sin, cos) = (step as f32).to_radians().sin_cos();
            // One pixel inside of the rim.
            let (x, y) = (26.0 - 25.0 * cos, 26.0 - 25.0 * sin);
            assert_eq!(FRAME.edges_at((x, y), 26.0), (-1, -1), "{x} {y}");
            let opposite = (FRAME.width - x, FRAME.height - y);
            assert_eq!(FRAME.edges_at(opposite, 26.0), (1, 1), "{x} {y}");
        }
    }

    #[test]
    fn the_scrollbar_ends_before_a_round_corner() {
        with_private_clipboard(|window| {
            let mut app = glass_app("frame-scrollbar", window);
            let mut canvas = hidden_canvas();
            let list = app.frame.list();
            for height in [700.0, 40_000.0] {
                app.hits.clear();
                canvas
                    .frame(Backdrop::Glass(app.theme.corner), |canvas| {
                        app.draw_scrollbar(canvas, list, height - list.height, height);
                    })
                    .unwrap();
                let is_thumb = |hit: &&(Rect, Action)| hit.1 == Action::Scrollbar;
                let (thumb, _) = app.hits.iter().find(is_thumb).unwrap();
                assert!(thumb.bottom() > list.bottom() - 40.0);
                for x in [thumb.x, thumb.right() - 4.0, thumb.right() - 0.1] {
                    for y in [thumb.y, thumb.bottom() - 10.0, thumb.bottom() - 0.1] {
                        assert_eq!(app.edges((x, y)), (0, 0), "{x} {y}");
                    }
                }
            }
        });
    }

    #[test]
    fn the_scrollbar_stays_below_the_mouse_that_drags_it() {
        with_private_clipboard(|window| {
            let mut app = glass_app("frame-scrolling", window);
            let mut canvas = hidden_canvas();
            let list = app.frame.list();
            for (is_glass, height) in [(true, 900.0), (true, 40_000.0), (false, 40_000.0)] {
                app.theme.corner = if is_glass { 26.0 } else { 0.0 };
                let mut thumb = |app: &mut App| {
                    app.hits.clear();
                    let draw = |canvas: &mut Canvas| {
                        app.draw_scrollbar(canvas, list, app.scroll, height);
                    };
                    canvas.frame(Backdrop::Glass(26.0), draw).unwrap();
                    let is_thumb = |hit: &&(Rect, Action)| hit.1 == Action::Scrollbar;
                    app.hits.iter().find(is_thumb).unwrap().0
                };
                app.scroll = 0.0;
                let before = thumb(&mut app);
                let (x, y) = (before.x + 2.0, before.y + 10.0);
                app.handle(Event::MouseDown(x, y));
                app.handle(Event::MouseMove(x, y + 60.0));
                let moved = thumb(&mut app).y - before.y;
                app.handle(Event::MouseUp(x, y + 60.0));
                assert!((moved - 60.0).abs() < 0.1, "{height}: {moved}");
            }
        });
    }

    #[test]
    fn only_changed_sides_are_remembered() {
        let stored = PanelSize {
            width: 520,
            height: 1200,
        };
        let frame = |width, height| Frame { width, height };
        let size = |after| {
            let size = changed_size(stored, frame(520.0, 1024.0), after);
            (size.width, size.height)
        };
        assert_eq!(size(frame(520.0, 1024.0)), (520, 1200));
        assert_eq!(size(frame(600.0, 1024.0)), (600, 1200));
        assert_eq!(size(frame(520.0, 800.0)), (520, 800));
    }

    #[test]
    fn a_moved_panel_shrinks_where_it_is() {
        let work = RECT {
            left: 1920,
            top: 0,
            right: 5760,
            bottom: 2080,
        };
        let area = RECT {
            left: 2000,
            top: 300,
            right: 4000,
            bottom: 1900,
        };
        let shrunk = |area| {
            let area = shrunk(area, work, (760, 1120));
            [area.left, area.top, area.right, area.bottom]
        };
        assert_eq!(shrunk(area), [2620, 300, 3380, 1420]);
        let low = RECT { top: 1800, ..area };
        assert_eq!(shrunk(low), [2620, 960, 3380, 2080]);
    }

    #[test]
    fn the_panel_grows_for_pictures() {
        let work = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1040,
        };
        let grown = |picture| grown(AREA, work, picture, (52, 162));
        assert_eq!(grown((200, 100)), AREA);
        let wide = grown((1920, 1080));
        assert!(wide.right - wide.left > 1200 && wide.bottom - wide.top <= 873);
        assert!(wide.left >= 0 && wide.top >= 0 && wide.right <= 1920 && wide.bottom <= 1040);
        // The picture fits exactly.
        let factor = (wide.right - wide.left - 52) as f32 / 1920.0;
        assert!(((wide.bottom - wide.top - 162) as f32 - 1080.0 * factor).abs() < 3.0);
        let long = grown((700, 9000));
        assert_eq!((long.right - long.left, long.bottom - long.top), (752, 873));
    }

    #[test]
    fn the_opposite_edge_stays_while_dragging() {
        assert_eq!(drag((0, 0), (30, -20)), [130, 80, 510, 640]);
        assert_eq!(drag((1, 0), (50, 99)), [100, 100, 530, 660]);
        assert_eq!(drag((-1, -1), (-10, -20)), [90, 80, 480, 660]);
        assert_eq!(drag((-1, 1), (500, -500)), [140, 100, 480, 500]);
        assert_eq!(drag((1, -1), (-500, 500)), [100, 260, 440, 660]);
    }
}
