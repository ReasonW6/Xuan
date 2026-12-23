//! The page on which the content of an entry can be changed.

use std::time::{Duration, Instant};

use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::{
    IDC_CROSS, IDC_SIZEALL, IDC_SIZENESW, IDC_SIZENS, IDC_SIZENWSE, IDC_SIZEWE,
};
use windows::core::PCWSTR;

use super::app::{Action, App, Focus, View};
use super::canvas::{Align, Bitmap, Canvas, Color, Layout, Place, Rect, Style, rect};
use super::field::{Edit, Field};
use super::frame::Growth;
use super::html::MAX_LENGTH;
use super::icons::Icon;
use super::loader::{Original, Request};
use super::look::{is_code, is_picture};
use super::motion::{FAST, SMOOTH};
use super::overlay::{Dialog, DialogKind};
use super::preview::{AROUND, Preview, picture_radius};
use super::sketch::{Area, Point, Sketch, Step, arrow, frame};
use super::widgets::{BUTTON, Button, CARET, MARGIN};
use super::{Event, KeyPress};
use crate::clipboard::Content;
use crate::image::{self, Pixels};
use crate::store::{Entry, Format, Kind, NewEntry};
use crate::win::{Result, now_ms};

const PADDING: f32 = 14.0;
/// How thick lines are drawn and how large the blocks of a mosaic are, as seen on the panel.
const LINE: f32 = 3.5;
const BLOCK: f32 = 9.0;
/// How close to an edge of the crop the mouse has to be to drag it.
const REACH: f32 = 11.0;
const INKS: [u32; 6] = [0xe5484d, 0xf5b52e, 0x35a566, 0x2f7fe6, 0x1d232b, 0xffffff];
/// Small pictures are enlarged up to this factor.
const LARGEST: f32 = 4.0;
/// Room for one color.
const INK: f32 = 28.0;
/// Height of a bar that contains only the colors.
const INK_BAR: f32 = 35.0;
/// Size of the tools, and the space for a line between them and other things.
const CELL: f32 = 36.0;
const DIVIDE: f32 = 17.0;
/// Distance of the tools. The colors below them have the same, so that they form columns.
const PITCH: f32 = 38.0;
const TOOLS: f32 = 6.0 * PITCH;
/// Width of the button to save.
const SAVE: f32 = 110.0;
const TOOLBAR: f32 = TOOLS + DIVIDE + INKS.len() as f32 * INK + 4.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Tool {
    Crop,
    Pen,
    Arrow,
    Frame,
    Mosaic,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Command {
    Save,
    Undo,
    Redo,
    Tool(Tool),
    Turn,
    /// One of [`INKS`].
    Ink(usize),
    ApplyCrop,
    /// The picture, on which the mouse draws.
    Surface,
}

/// A picture that is being read to change it.
pub struct Opening {
    pub entry: i64,
    ticket: u64,
    /// The page on which the user wants that. `None` after they went on to something else.
    pub from: Option<View>,
}

impl Opening {
    /// The picture is still read, but does not open any more if the user does something else.
    pub fn follow(&mut self, event: &Event) {
        let goes_on = match event {
            // A key that repeats may be the one that asked for the picture.
            Event::Key(press) => !press.repeated,
            Event::MouseDown(..) | Event::RightClick(..) => true,
            _ => false,
        };
        if goes_on {
            self.from = None;
        }
    }
}

/// A changed picture that is being prepared for the history.
struct Saving {
    ticket: u64,
    /// The user wants to close the panel after that.
    closes: bool,
}

pub struct Editor {
    pub entry: i64,
    /// The page to return to.
    from: View,
    pub scroll: f32,
    pub height: f32,
    body: Body,
    /// The panel grew for the picture.
    pub growth: Option<Growth>,
    /// Nothing can be changed as long as this is set.
    saving: Option<Saving>,
}

enum Body {
    Text(Box<TextBody>),
    Picture(Box<PictureBody>),
}

struct TextBody {
    field: Field,
    original: String,
    /// Line breaks are single characters while the text is changed.
    has_long_breaks: bool,
    is_code: bool,
    is_rich: bool,
    layout: Option<Layout>,
    past: Vec<Field>,
    future: Vec<Field>,
    /// Letters typed one after another are undone together.
    typed: Option<Instant>,
    /// The caret is behind the last character of a wrapped line, not before the next one.
    ends_line: bool,
    /// Where the caret goes in lines above and below, however short the ones between are.
    column: Option<f32>,
    /// The caret moved and has to be scrolled into view.
    reveal: bool,
}

struct PictureBody {
    sketch: Sketch,
    bitmap: Option<Bitmap>,
    tool: Tool,
    ink: usize,
    /// The part to keep: left, top, right and bottom in pixels of the picture.
    crop: [f32; 4],
    gesture: Option<Gesture>,
    /// Where the picture was drawn, in window coordinates.
    area: Rect,
}

/// What the mouse does until it is released.
enum Gesture {
    /// Moves some edges as in `Frame::edges_at`, or without any the whole crop.
    Crop {
        edges: (i32, i32),
        from: Point,
        before: [f32; 4],
    },
    Draw(Vec<Point>),
}

/// Whether this sort of entry can be changed. Files are only named in the history, but a picture
/// file can become a picture.
pub fn can_change(entry: &Entry) -> bool {
    entry.kind != Kind::Files || (entry.length == 1 && is_picture(entry))
}

impl TextBody {
    fn new(text: &str, is_rich: bool) -> Self {
        let mut field = Field::with_lines(text);
        field.click(0, false);
        Self {
            original: field.text(),
            field,
            // Text without any gets those of Windows.
            has_long_breaks: text.contains("\r\n") || !text.contains('\n'),
            is_code: is_code(text),
            is_rich,
            layout: None,
            past: Vec::new(),
            future: Vec::new(),
            typed: None,
            ends_line: false,
            column: None,
            reveal: false,
        }
    }

    /// Some of the text with its own line breaks.
    fn stored(&self, text: String) -> String {
        if self.has_long_breaks {
            text.replace('\n', "\r\n")
        } else {
            text
        }
    }

    fn caret(&self) -> Place {
        Place {
            unit: self.field.caret_unit(),
            ends_line: self.ends_line,
        }
    }

    /// Takes note of a change to the field, which was `before`.
    fn changed(&mut self, mut before: Field, edit: Edit) {
        let composed = before.composition != self.field.composition;
        if edit == Edit::Ignored && !composed {
            return;
        }
        (self.reveal, self.column, self.ends_line) = (true, None, false);
        if edit == Edit::Changed || composed {
            self.layout = None;
        }
        if edit != Edit::Changed {
            self.typed = None;
            return;
        }
        let now = Instant::now();
        let is_letter = self.field.length() == before.length() + 1 && !self.field.follows_space();
        let continues = is_letter
            && self
                .typed
                .is_some_and(|last| now - last < Duration::from_secs(1));
        self.typed = is_letter.then_some(now);
        self.future.clear();
        if !continues {
            before.composition.clear();
            self.past.push(before);
            if self.past.len() > 200 {
                self.past.remove(0);
            }
        }
    }

    fn travel(&mut self, back: bool) {
        let (from, to) = if back {
            (&mut self.past, &mut self.future)
        } else {
            (&mut self.future, &mut self.past)
        };
        let Some(field) = from.pop() else { return };
        to.push(std::mem::replace(&mut self.field, field));
        (self.layout, self.typed, self.column) = (None, None, None);
        (self.reveal, self.ends_line) = (true, false);
    }

    fn line_height(&self) -> f32 {
        self.style().line_height()
    }

    fn style(&self) -> Style {
        if self.is_code {
            Style::ReadingCode
        } else {
            Style::Reading
        }
    }

    /// Moves the caret by some lines, to the start or end of its line, or not at all.
    fn move_caret(&mut self, key: VIRTUAL_KEY, page: f32, select: bool, control: bool) -> bool {
        let Some(layout) = &self.layout else {
            return false;
        };
        let line = self.line_height();
        let (x, y) = layout.position(self.caret());
        let middle = y + line / 2.0;
        let column = self.column.unwrap_or(x);
        let by_lines = |distance: f32| match middle + distance {
            above if above < 0.0 => 0.into(),
            below if below > layout.height => usize::MAX.into(),
            at => layout.place_at(column, at),
        };
        let lines_per_page = (page / line).floor().max(1.0);
        let (place, keeps_column): (Place, bool) = match key {
            VK_UP => (by_lines(-line), true),
            VK_DOWN => (by_lines(line), true),
            VK_PRIOR => (by_lines(-line * lines_per_page), true),
            VK_NEXT => (by_lines(line * lines_per_page), true),
            VK_HOME if control => (0.into(), false),
            VK_END if control => (usize::MAX.into(), false),
            VK_HOME => (layout.place_at(0.0, middle), false),
            VK_END => (layout.place_at(f32::MAX, middle), false),
            _ => return false,
        };
        self.field.click(place.unit, select);
        self.ends_line = place.ends_line;
        self.column = keeps_column.then_some(column);
        (self.reveal, self.typed) = (true, None);
        true
    }
}

impl PictureBody {
    fn new(sketch: Sketch) -> Self {
        let mut body = Self {
            sketch,
            bitmap: None,
            tool: Tool::Crop,
            ink: 0,
            crop: [0.0; 4],
            gesture: None,
            area: Rect::default(),
        };
        body.reset_crop();
        body
    }

    /// Whether the tool draws in a color.
    fn draws(&self) -> bool {
        matches!(self.tool, Tool::Pen | Tool::Arrow | Tool::Frame)
    }

    fn whole(&self) -> [f32; 4] {
        let (width, height) = self.sketch.size();
        [0.0, 0.0, width as f32, height as f32]
    }

    /// The picture has changed.
    fn reset_crop(&mut self) {
        self.crop = self.whole();
        self.bitmap = None;
        // What the mouse was doing refers to the picture as it was.
        self.gesture = None;
    }

    /// The part that the crop would keep, unless that is everything.
    fn pending_crop(&self) -> Option<Area> {
        let [left, top, right, bottom] = self.crop.map(|value| value.round() as u32);
        let area = Area {
            x: left,
            y: top,
            width: (right - left).max(1),
            height: (bottom - top).max(1),
        };
        ((area.width, area.height) != self.sketch.size()).then_some(area)
    }

    fn add(&mut self, step: Step) {
        self.sketch.add(step);
        self.reset_crop();
    }

    fn apply_crop(&mut self) {
        if let Some(area) = self.pending_crop() {
            self.add(Step::Crop(area));
        }
    }

    /// Pixels of the panel per pixel of the picture.
    fn factor(&self) -> f32 {
        self.area.width / self.sketch.size().0 as f32
    }

    fn point(&self, (x, y): Point) -> Point {
        let factor = self.factor().max(0.0001);
        ((x - self.area.x) / factor, (y - self.area.y) / factor)
    }

    /// The edges of the crop at a point of the window, or `None` outside of it.
    fn crop_edges(&self, mouse: Point) -> Option<(i32, i32)> {
        let (x, y) = self.point(mouse);
        let reach = REACH / self.factor().max(0.0001);
        let [left, top, right, bottom] = self.crop;
        let inside = |at: f32, from: f32, to: f32| at >= from - reach && at <= to + reach;
        if !inside(x, left, right) || !inside(y, top, bottom) {
            return None;
        }
        let side = |at: f32, from: f32, to: f32| {
            // Edges that are close together share the space between them.
            let reach = reach.min((to - from) / 3.0);
            i32::from(at > to - reach) - i32::from(at < from + reach)
        };
        Some((side(x, left, right), side(y, top, bottom)))
    }

    fn begin(&mut self, mouse: Point) {
        let from = self.point(mouse);
        self.gesture = Some(if self.tool == Tool::Crop {
            let everything = self.pending_crop().is_none();
            match self.crop_edges(mouse) {
                Some(edges) if edges != (0, 0) || !everything => Gesture::Crop {
                    edges,
                    from,
                    before: self.crop,
                },
                // Drags open a new part.
                _ => {
                    let [_, _, width, height] = self.whole();
                    let (x, y) = (from.0.clamp(0.0, width), from.1.clamp(0.0, height));
                    Gesture::Crop {
                        edges: (1, 1),
                        from: (x, y),
                        before: [x, y, x, y],
                    }
                }
            }
        } else {
            Gesture::Draw(vec![from])
        });
    }

    fn drag(&mut self, mouse: Point) {
        let to = self.point(mouse);
        let [_, _, width, height] = self.whole();
        match &mut self.gesture {
            Some(Gesture::Crop {
                edges,
                from,
                before,
            }) => {
                let distance = (to.0 - from.0, to.1 - from.1);
                self.crop = dragged_crop(*before, *edges, distance, (width, height));
            }
            Some(Gesture::Draw(points)) => {
                if self.tool == Tool::Pen {
                    points.push(to);
                } else {
                    points.truncate(1);
                    points.push(to);
                }
            }
            None => {}
        }
    }

    fn finish(&mut self) {
        match self.gesture.take() {
            Some(Gesture::Crop { .. }) => {
                let [left, top, right, bottom] = self.crop;
                // A click is no part to keep.
                let least = 6.0 / self.factor().max(0.0001);
                if right - left < least.min(self.whole()[2])
                    || bottom - top < least.min(self.whole()[3])
                {
                    self.crop = self.whole();
                }
            }
            Some(Gesture::Draw(points)) => {
                if let Some(step) = self.step(&points) {
                    self.add(step);
                }
            }
            None => {}
        }
    }

    /// What the tool makes of the points that the mouse went through.
    fn step(&self, points: &[Point]) -> Option<Step> {
        let (from, to) = (*points.first()?, *points.last()?);
        let factor = self.factor().max(0.0001);
        let width = LINE / factor;
        let is_click = (to.0 - from.0).hypot(to.1 - from.1) * factor < 3.0;
        let lines = match self.tool {
            Tool::Crop => return None,
            Tool::Pen => vec![points.to_vec()],
            _ if is_click => return None,
            Tool::Arrow => arrow(from, to, width),
            Tool::Frame => frame(from, to),
            Tool::Mosaic => {
                let [_, _, right, bottom] = self.whole();
                let x = [from.0.min(to.0), from.0.max(to.0)].map(|x| x.clamp(0.0, right).round());
                let y = [from.1.min(to.1), from.1.max(to.1)].map(|y| y.clamp(0.0, bottom).round());
                let area = Area {
                    x: x[0] as u32,
                    y: y[0] as u32,
                    width: (x[1] - x[0]) as u32,
                    height: (y[1] - y[0]) as u32,
                };
                let block = (BLOCK / factor).round().max(4.0) as u32;
                return (area.width > 0 && area.height > 0).then_some(Step::Mosaic(area, block));
            }
        };
        Some(Step::Lines {
            lines,
            width,
            color: Color::hex(INKS[self.ink]),
        })
    }
}

/// The crop after some of its edges were moved, or all of it. It never leaves the picture.
fn dragged_crop(
    [left, top, right, bottom]: [f32; 4],
    edges: (i32, i32),
    (dx, dy): Point,
    (width, height): (f32, f32),
) -> [f32; 4] {
    let side = |from: f32, to: f32, edge: i32, distance: f32, length: f32| match edge {
        // Edges may be pulled past each other.
        -1 => {
            let moved = (from + distance).clamp(0.0, length);
            (moved.min(to), moved.max(to))
        }
        1 => {
            let moved = (to + distance).clamp(0.0, length);
            (moved.min(from), moved.max(from))
        }
        _ if edges == (0, 0) => {
            let distance = distance.max(-from).min(length - to);
            (from + distance, to + distance)
        }
        _ => (from, to),
    };
    let (left, right) = side(left, right, edges.0, dx, width);
    let (top, bottom) = side(top, bottom, edges.1, dy, height);
    [left, top, right, bottom]
}

impl Editor {
    pub fn field(&mut self) -> Option<&mut Field> {
        match &mut self.body {
            Body::Text(body) => Some(&mut body.field),
            Body::Picture(_) => None,
        }
    }

    /// Takes note of a change to the field, which was `before`.
    pub fn field_changed(&mut self, before: Field, edit: Edit) {
        if let Body::Text(body) = &mut self.body {
            body.changed(before, edit);
        }
    }

    /// The mouse has put the caret somewhere.
    pub fn caret_placed(&mut self, place: Place) {
        if let Body::Text(body) = &mut self.body {
            (body.reveal, body.column, body.typed) = (true, None, None);
            body.ends_line = place.ends_line;
        }
    }

    /// Whether the text was changed since its lines were measured.
    pub fn lacks_lines(&self) -> bool {
        matches!(&self.body, Body::Text(body) if body.layout.is_none())
    }

    /// Some of the text as other programs should get it.
    pub fn stored(&self, text: String) -> String {
        match &self.body {
            Body::Text(body) => body.stored(text),
            Body::Picture(_) => text,
        }
    }

    pub fn is_text(&self) -> bool {
        matches!(self.body, Body::Text(_))
    }

    fn is_changed(&self) -> bool {
        match &self.body {
            Body::Text(body) => body.field.text() != body.original,
            Body::Picture(body) => body.sketch.can_undo() || body.pending_crop().is_some(),
        }
    }

    fn can_travel(&self, back: bool) -> bool {
        match (&self.body, back) {
            (Body::Text(body), true) => !body.past.is_empty(),
            (Body::Text(body), false) => !body.future.is_empty(),
            (Body::Picture(body), true) => body.sketch.can_undo() || body.pending_crop().is_some(),
            (Body::Picture(body), false) => body.sketch.can_redo(),
        }
    }

    fn travel(&mut self, back: bool) {
        match &mut self.body {
            Body::Text(body) => body.travel(back),
            Body::Picture(body) => {
                // A crop that was not applied yet is the last thing that was done.
                if back && body.pending_crop().is_none() {
                    body.sketch.undo();
                } else if !back {
                    body.sketch.redo();
                }
                body.reset_crop();
            }
        }
    }
}

impl App {
    // ---- opening, saving and leaving ----

    pub fn open_editor(&mut self, id: i64) {
        let Some(entry) = self.entry(id).cloned() else {
            return;
        };
        if !can_change(&entry) {
            return self.notify("文件不能在这里修改");
        }
        let from = Some(self.view);
        if let Some(opening) = self.opening.as_mut().filter(|opening| opening.entry == id) {
            // Still being read since the user asked for it before.
            opening.from = from;
            return;
        }
        let original = match entry.kind {
            Kind::Text | Kind::Link => {
                if entry.length > MAX_LENGTH {
                    return self.notify("内容太长，不能在这里修改");
                }
                return match self.store.payload(id, Format::Text) {
                    Ok(text) => {
                        let text = text.unwrap_or_default();
                        let text = String::from_utf8_lossy(&text);
                        let body = TextBody::new(&text, entry.rich);
                        self.show_editor(id, Body::Text(Box::new(body)));
                    }
                    Err(error) => self.notify(error.to_string()),
                };
            }
            Kind::Image => match self.store.picture(id) {
                Ok(file) => Original::Data(file.unwrap_or_default()),
                Err(error) => return self.notify(error.to_string()),
            },
            Kind::Files => Original::File(entry.preview.into()),
        };
        // Reading a picture can take a while. The page opens when that is done.
        let ticket = self.ticket();
        self.opening = Some(Opening {
            entry: id,
            ticket,
            from,
        });
        self.loader.request(Request::Open(ticket, original));
    }

    /// The picture that the user wants to change has been read.
    pub fn picture_opened(&mut self, ticket: u64, picture: std::result::Result<Pixels, &str>) {
        let Some(opening) = self.opening.take_if(|opening| opening.ticket == ticket) else {
            return;
        };
        // Meanwhile the user may have done something else.
        let id = opening.entry;
        if opening.from != Some(self.view) || self.entry(id).is_none() {
            return;
        }
        match picture {
            Ok(pixels) => {
                let body = PictureBody::new(Sketch::new(pixels));
                self.show_editor(id, Body::Picture(Box::new(body)));
            }
            Err(message) => self.notify(message),
        }
    }

    fn show_editor(&mut self, id: i64, body: Body) {
        let size = match &body {
            Body::Picture(body) => Some(body.sketch.size()),
            Body::Text(_) => None,
        };
        self.close_menu();
        self.select_entry(id);
        self.editor = Some(Editor {
            entry: id,
            from: self.view,
            scroll: 0.0,
            height: 0.0,
            body,
            growth: None,
            saving: None,
        });
        self.view = View::Edit;
        self.set_focus(self.page_focus());
        let growth = size.and_then(|size| self.grow_for(size));
        if let Some(editor) = &mut self.editor {
            editor.growth = growth;
        }
    }

    fn editor_is_changed(&self) -> bool {
        self.view == View::Edit && self.editor.as_ref().is_some_and(Editor::is_changed)
    }

    fn saving(&mut self) -> Option<&mut Saving> {
        self.editor.as_mut()?.saving.as_mut()
    }

    /// Goes back, or closes the panel. Changes are not thrown away without asking.
    pub fn leave_editor(&mut self, close: bool) {
        if let Some(saving) = self.saving() {
            // The page is left as soon as that is done.
            saving.closes |= close;
        } else if self.editor_is_changed() {
            let kind = DialogKind::DiscardChanges(close);
            let message = "刚才的修改还没有保存。";
            let dialog = Dialog::confirm(kind, "放弃修改？", message, "放弃");
            self.open_dialog(dialog.danger());
        } else {
            self.discard_changes(close);
        }
    }

    pub fn discard_changes(&mut self, close: bool) {
        if close {
            return self.close();
        }
        let Some(editor) = &mut self.editor else {
            return;
        };
        let (id, from, growth) = (editor.entry, editor.from, editor.growth.take());
        if let Some(growth) = growth {
            self.shrink(growth);
        }
        self.view = View::List;
        if from == View::Preview
            && let Some(entry) = self.entry(id).cloned()
            && let missing = self.files_missing(&entry)
            && let Ok(preview) = Preview::load(&self.store, &entry, missing)
        {
            self.preview = Some(preview);
            self.view = View::Preview;
        }
        self.set_focus(self.page_focus());
    }

    fn save_changes(&mut self) {
        if self.saving().is_some() {
            return;
        }
        if !self.editor_is_changed() {
            return self.discard_changes(false);
        }
        let ticket = self.ticket();
        let Some(editor) = &mut self.editor else {
            return;
        };
        match &mut editor.body {
            Body::Text(body) => {
                let content = Content {
                    text: Some(body.stored(body.field.text())),
                    ..Default::default()
                };
                let entry = content.into_entry();
                let entry = entry.and_then(|entry| Ok(entry.ok_or("内容不能为空")?));
                self.store_changes(entry, false);
            }
            Body::Picture(body) => {
                body.apply_crop();
                body.gesture = None;
                // Preparing a large picture takes seconds. The page stays until that is done.
                editor.saving = Some(Saving {
                    ticket,
                    closes: false,
                });
                let pixels = body.sketch.pixels().clone();
                self.loader.request(Request::Save(ticket, pixels));
            }
        }
    }

    /// The changed picture is ready for the history.
    pub fn picture_saved(&mut self, ticket: u64, entry: Result<NewEntry>) {
        let editor = self.editor.as_mut();
        let saving = editor.and_then(|editor| editor.saving.take_if(|it| it.ticket == ticket));
        if let Some(saving) = saving {
            // The page to return to would have closed when the user clicked somewhere else.
            let closes = saving.closes || self.is_left();
            self.store_changes(entry, closes);
        }
    }

    fn store_changes(&mut self, entry: Result<NewEntry>, closes: bool) {
        let Some(id) = self.editor.as_ref().map(|editor| editor.entry) else {
            return;
        };
        let result = entry.and_then(|entry| {
            let limit = self.settings.limit();
            // Cleaned up meanwhile, it comes back as a new entry.
            if !self.store.replace(id, &entry, limit)? {
                self.store.add(&entry, None, now_ms(), limit)?;
            }
            self.forget(id);
            self.load()
        });
        match result {
            Ok(()) => {
                self.discard_changes(closes);
                self.notify("已保存");
            }
            Err(error) => self.notify(error.to_string()),
        }
    }

    pub fn edit_command(&mut self, command: Command) {
        if command == Command::Save {
            return self.save_changes();
        }
        if self.saving().is_some() {
            return;
        }
        let Some(editor) = &mut self.editor else {
            return;
        };
        match (command, &mut editor.body) {
            (Command::Undo, _) => editor.travel(true),
            (Command::Redo, _) => editor.travel(false),
            (Command::Tool(tool), Body::Picture(body)) => {
                body.apply_crop();
                (body.tool, body.gesture) = (tool, None);
            }
            (Command::Turn, Body::Picture(body)) => {
                body.apply_crop();
                body.add(Step::Turn);
                editor.scroll = 0.0;
            }
            (Command::Ink(ink), Body::Picture(body)) => body.ink = ink,
            (Command::ApplyCrop, Body::Picture(body)) => {
                body.apply_crop();
                editor.scroll = 0.0;
            }
            _ => {}
        }
    }

    // ---- input ----

    /// Keys of this page. Returns whether the key was used.
    pub fn editor_key(&mut self, press: KeyPress) -> bool {
        let KeyPress {
            key,
            repeated,
            shift,
            control,
            ..
        } = press;
        if self.saving().is_some() {
            return true;
        }
        match key {
            VK_S if control => {
                if !repeated {
                    self.save_changes();
                }
                return true;
            }
            VK_RETURN if control => {
                self.save_changes();
                return true;
            }
            VK_Z if control => {
                self.edit_command(if shift { Command::Redo } else { Command::Undo });
                return true;
            }
            VK_Y if control => {
                self.edit_command(Command::Redo);
                return true;
            }
            _ => {}
        }
        let page = self.frame.sheet().height - 2.0 * PADDING;
        let Some(editor) = &mut self.editor else {
            return false;
        };
        match (&mut editor.body, key) {
            (Body::Picture(body), VK_ESCAPE) if body.pending_crop().is_some() => {
                (body.crop, body.gesture) = (body.whole(), None);
            }
            (_, VK_ESCAPE) => self.leave_editor(false),
            (Body::Picture(body), VK_RETURN) => body.apply_crop(),
            (Body::Text(_), VK_RETURN) => self.edit(|field| field.insert("\n")),
            (Body::Text(_), VK_TAB) => self.edit(|field| field.insert("\t")),
            (Body::Text(body), _) => {
                self.caret_visible = true;
                return body.move_caret(key, page, shift, control);
            }
            _ => return false,
        }
        true
    }

    pub fn begin_gesture(&mut self, x: f32, y: f32) {
        if self.saving().is_some() {
            return;
        }
        if let Some(Body::Picture(body)) = self.editor.as_mut().map(|editor| &mut editor.body) {
            body.begin((x, y));
        }
    }

    pub fn drag_gesture(&mut self, x: f32, y: f32) {
        if let Some(Body::Picture(body)) = self.editor.as_mut().map(|editor| &mut editor.body) {
            body.drag((x, y));
        }
    }

    pub fn finish_gesture(&mut self) {
        if let Some(Body::Picture(body)) = self.editor.as_mut().map(|editor| &mut editor.body) {
            body.finish();
        }
    }

    /// The mouse pointer above the picture.
    pub fn editor_cursor(&self) -> Option<PCWSTR> {
        let mouse = self.mouse?;
        let Body::Picture(body) = &self
            .editor
            .as_ref()
            .filter(|_| self.view == View::Edit)?
            .body
        else {
            return None;
        };
        let edges = match &body.gesture {
            Some(Gesture::Crop { edges, .. }) => Some(*edges),
            Some(Gesture::Draw(_)) => None,
            None if self.action_at(mouse.0, mouse.1)? != Action::Editor(Command::Surface) => {
                return None;
            }
            None => body.crop_edges(mouse).filter(|_| body.tool == Tool::Crop),
        };
        Some(match edges {
            Some((0, 0)) if body.pending_crop().is_some() => IDC_SIZEALL,
            None | Some((0, 0)) => IDC_CROSS,
            Some((0, _)) => IDC_SIZENS,
            Some((_, 0)) => IDC_SIZEWE,
            Some((x, y)) if x == y => IDC_SIZENWSE,
            _ => IDC_SIZENESW,
        })
    }

    // ---- drawing ----

    pub fn draw_editor(&mut self, canvas: &mut Canvas) {
        let theme = self.theme;
        let Some(mut editor) = self.editor.take() else {
            return;
        };
        let sheet = self.frame.sheet();
        let limit = (editor.height - sheet.height).max(0.0);
        editor.scroll = editor.scroll.clamp(0.0, limit);
        let clip = self.clip;
        self.clip = clip.intersect(&sheet);
        if editor.is_text() {
            canvas.fill(sheet, theme.slip, theme.sheet);
            canvas.stroke(sheet, theme.slip, theme.edge, 1.0);
        }
        let scroll = match &mut editor.body {
            Body::Text(body) => {
                self.draw_text(canvas, body, &mut editor.scroll, &mut editor.height)
            }
            Body::Picture(body) => {
                let scroll = self.motion.follow("editor", editor.scroll, SMOOTH);
                editor.height = self.draw_sketch(canvas, body, scroll);
                scroll
            }
        };
        self.clip = clip;
        self.draw_sheet_scrollbar(canvas, scroll, editor.height);
        self.draw_editor_header(canvas, &editor);
        self.draw_editor_footer(canvas, &editor);
        self.editor = Some(editor);
    }

    /// Returns how far the text is scrolled at the moment.
    fn draw_text(
        &mut self,
        canvas: &mut Canvas,
        body: &mut TextBody,
        target: &mut f32,
        height: &mut f32,
    ) -> f32 {
        let theme = self.theme;
        let sheet = self.frame.sheet();
        let width = sheet.width - 2.0 * PADDING;
        let (line, caret) = (body.line_height(), body.caret());
        let layout = body.layout.get_or_insert_with(|| {
            let text = body.field.display();
            if body.is_code {
                canvas.code_document(&text, width)
            } else {
                canvas.document(&text, Style::Reading, width)
            }
        });
        layout.fit(width);
        let layout = &*layout;
        let (caret_x, caret_y) = layout.position(caret);
        *height = layout.height.max(line) + 2.0 * PADDING;
        if std::mem::take(&mut body.reveal) {
            *target = target
                .min(caret_y)
                .max(caret_y + line + 2.0 * PADDING - sheet.height)
                .min(*height - sheet.height)
                .max(0.0);
        }
        let scroll = self.motion.follow("editor", *target, SMOOTH);
        let (x, y) = (sheet.x + PADDING, sheet.y + PADDING - scroll);
        let (offset_x, offset_y) = canvas.offset();
        self.on_click(canvas, sheet, Action::Edit(Focus::Content));
        self.text_layouts
            .push((Focus::Content, layout.clone(), (x + offset_x, y + offset_y)));
        let focused = self.focus == Some(Focus::Content);
        let caret_visible = self.caret_visible;
        let visible = rect(sheet.x, sheet.y + 6.0, sheet.width, sheet.height - 12.0);
        canvas.clip(visible, |canvas| {
            if let Some((from, to)) = body.field.selection_units().filter(|_| focused) {
                for area in layout.areas(from, to) {
                    // Selected line breaks are visible as well.
                    let area = rect(x + area.x, y + area.y, area.width.max(5.0), area.height);
                    canvas.fill(area, 2.0, theme.primary.alpha(0.3));
                }
            }
            canvas.draw_layout(layout, x, y, theme.text);
            if !body.field.composition.is_empty() {
                let (from, to) = body.field.composition_units();
                for area in layout.areas(from, to) {
                    let line = rect(x + area.x, y + area.bottom() - 1.5, area.width, 1.5);
                    canvas.fill(line, 0.75, theme.accent);
                }
            }
            if focused && caret_visible {
                let height = (line - 5.0).min(18.0);
                let top = y + caret_y + (line - height) / 2.0;
                // Before the first character there is room for some distance.
                let left = if caret_x == 0.0 { 3.0 } else { -0.5 };
                let caret = canvas.snap(rect(x + caret_x - left, top, CARET, height));
                canvas.fill(caret, 0.5, theme.accent);
            }
        });
        if focused {
            self.caret = Some(rect(
                x + caret_x + offset_x,
                y + caret_y + offset_y,
                1.0,
                line,
            ));
        }
        scroll
    }

    /// Returns the height of the content.
    fn draw_sketch(&mut self, canvas: &mut Canvas, body: &mut PictureBody, scroll: f32) -> f32 {
        let theme = self.theme;
        let stage = self.stage();
        canvas.fill(stage, theme.slip, theme.sheet);
        canvas.stroke(stage, theme.slip, theme.edge, 1.0);
        let sheet = stage.inset(AROUND);
        let size = self.picture_size(body.sketch.size(), LARGEST, sheet);
        // Scrolling counts on all of the sheet.
        let height = size[1] + self.frame.sheet().height - sheet.height;
        let pixels = size.map(|length| (length * self.scale).round().max(1.0) as u32);
        let fits = body.bitmap.as_ref().is_some_and(|bitmap| {
            let size = unsafe { bitmap.GetPixelSize() };
            // While the panel changes its size, the old one is stretched.
            [size.width, size.height] == pixels || (self.resizes() && !self.motion.is_moving())
        });
        if !fits {
            body.bitmap = image::scale(body.sketch.pixels(), (pixels[0], pixels[1]))
                .and_then(|pixels| canvas.create_bitmap(&pixels))
                .ok();
        }
        let snap = |value: f32| (value * self.scale).round() / self.scale;
        // It is where the preview has it, unless the colors would cover it there.
        let whole = self.frame.sheet();
        let y = whole.y + (whole.height - size[1]) / 2.0;
        let y = y.min(sheet.bottom() - size[1]).max(sheet.y);
        let area = rect(
            snap(sheet.x + (sheet.width - size[0]) / 2.0),
            snap(y - scroll),
            size[0],
            size[1],
        );
        let (offset_x, offset_y) = canvas.offset();
        body.area = area.offset(offset_x, offset_y);
        // The edges of a crop can be taken from outside as well.
        self.on_click(canvas, stage, Action::Editor(Command::Surface));
        let Some(bitmap) = &body.bitmap else {
            canvas.icon(Icon::Image, 40.0, sheet, theme.icon);
            return height;
        };
        let factor = body.factor();
        // The edge of the crop lies around the picture.
        canvas.clip(sheet.inset(-1.0), |canvas| {
            if body.tool == Tool::Crop {
                canvas.bitmap(bitmap, area, 0.0);
                draw_crop(canvas, area, body.crop.map(|value| value * factor));
                return;
            }
            let radius = picture_radius(size, theme.inner);
            canvas.bitmap(bitmap, area, radius);
            canvas.stroke(area, radius, theme.outline, 1.0);
            let Some(Gesture::Draw(points)) = &body.gesture else {
                return;
            };
            // What is outside of the picture will not be part of it.
            canvas.clip(area, |canvas| match body.step(points) {
                Some(Step::Lines {
                    lines,
                    width,
                    color,
                }) => {
                    let place = |(x, y): Point| (area.x + x * factor, area.y + y * factor);
                    for line in lines {
                        let line: Vec<Point> = line.into_iter().map(place).collect();
                        canvas.line(&line, width * factor, color);
                    }
                }
                Some(Step::Mosaic(part, _)) => {
                    let [x, y, width, height] = [part.x, part.y, part.width, part.height]
                        .map(|value| value as f32 * factor);
                    let part = rect(area.x + x, area.y + y, width, height);
                    canvas.fill(part, 0.0, Color::hex(0x7d8794).alpha(0.55));
                    canvas.stroke(part, 0.0, Color::hex(0xffffff).alpha(0.9), 1.0);
                }
                _ => {}
            });
        });
        height
    }

    fn draw_editor_header(&mut self, canvas: &mut Canvas, editor: &Editor) {
        let theme = self.theme;
        let header = self.frame.header();
        let back = self.frame.back();
        self.draw_header_button(canvas, back, Icon::Back, "返回\tEsc", Action::Back);
        let redo = rect(header.right() - 38.0, header.y + 3.0, 32.0, 32.0);
        let undo = redo.offset(-34.0, 0.0);
        for (area, icon, tip, back) in [
            (undo, Icon::Undo, "撤销\tCtrl+Z", true),
            (redo, Icon::Redo, "重做\tCtrl+Y", false),
        ] {
            if editor.can_travel(back) {
                let command = if back { Command::Undo } else { Command::Redo };
                self.draw_icon_button(canvas, "editor", area, icon, tip, Action::Editor(command));
            } else {
                canvas.icon(
                    icon,
                    16.0,
                    area,
                    theme.icon.fade(if theme.dark { 0.45 } else { 0.65 }),
                );
            }
        }
        let mut right = undo.x - 6.0;
        let (title, details) = match &editor.body {
            Body::Text(_) => {
                let is_link = self
                    .entry(editor.entry)
                    .is_some_and(|entry| entry.kind == Kind::Link);
                let title = if is_link {
                    "修改链接"
                } else {
                    "修改文本"
                };
                (title, String::new())
            }
            Body::Picture(body) => {
                let (width, height) = body
                    .pending_crop()
                    .map_or(body.sketch.size(), |area| (area.width, area.height));
                if body.pending_crop().is_some() {
                    let button = rect(right - 58.0, header.y + 3.0, 58.0, 32.0);
                    let action = Action::Editor(Command::ApplyCrop);
                    self.draw_button(canvas, button, "裁剪", Button::Primary, action);
                    right = button.x - 6.0;
                }
                ("修改图片", format!("{width}×{height}"))
            }
        };
        let x = back.right() + self.theme.beside_back();
        for (text, style, y, height, color) in [
            (title, Style::Name, -1.0, 22.0, theme.text),
            (&details, Style::Caption, 22.0, 16.0, theme.tertiary),
        ] {
            let line = rect(x, header.y + y, right - x, height);
            canvas.text(text, style, line, Align::Start, color);
        }
        if details.is_empty()
            && let Some(entry) = self.entry(editor.entry).cloned()
        {
            let line = rect(x, header.y + 22.0, right - x, 16.0);
            self.draw_origin(canvas, &entry, line);
        }
    }

    /// Colors to draw with, `pitch` apart. Not all tools `use` them.
    fn draw_inks(
        &mut self,
        canvas: &mut Canvas,
        chosen: usize,
        (left, top): (f32, f32),
        pitch: f32,
        used: bool,
    ) {
        let theme = self.theme;
        let opacity = canvas.opacity;
        let used_now = self.motion.toggle("inks", used, FAST);
        canvas.opacity *= 0.3 + 0.7 * used_now;
        for (index, color) in INKS.into_iter().enumerate() {
            let cell = canvas.snap(rect(left + pitch * index as f32, top, INK, INK));
            let hover = if used {
                self.hover(canvas, ("ink", index), cell)
            } else {
                0.0
            };
            let chosen = self
                .motion
                .toggle(("ink chosen", index), index == chosen, FAST);
            let dot = cell.inset(5.5 + 1.0 * chosen - 0.5 * hover * (1.0 - chosen));
            canvas.fill(dot, dot.width / 2.0, Color::hex(color));
            let line = theme.text.alpha(if theme.dark { 0.42 } else { 0.36 });
            canvas.stroke(dot, dot.width / 2.0, line, 1.0);
            let ring = cell.inset(2.5);
            canvas.stroke(
                ring,
                ring.width / 2.0,
                theme.primary.fade(chosen * used_now),
                1.8,
            );
            if used {
                self.on_click(canvas, cell, Action::Editor(Command::Ink(index)));
            }
        }
        canvas.opacity = opacity;
    }

    fn draw_editor_footer(&mut self, canvas: &mut Canvas, editor: &Editor) {
        let theme = self.theme;
        // In the narrowest panels there is only room for its name beside the tools.
        let room = match &editor.body {
            Body::Picture(_) if !self.has_toolbar() => {
                self.frame.width - 2.0 * MARGIN - TOOLS - 12.0
            }
            _ => SAVE,
        };
        let width = room.min(SAVE);
        let save = rect(
            self.frame.width - MARGIN - width,
            self.frame.height - MARGIN - BUTTON,
            width,
            BUTTON,
        );
        let label = match &editor.saving {
            Some(_) => "正在保存",
            None if width < SAVE => "保存",
            None => "保存\tCtrl+S",
        };
        let kind = if editor.saving.is_none() && editor.is_changed() {
            Button::Primary
        } else {
            Button::Off
        };
        let action = Action::Editor(Command::Save);
        self.draw_button(canvas, save, label, kind, action);
        match &editor.body {
            Body::Text(body) => {
                let left = MARGIN + PADDING;
                let line = rect(left, save.y, save.x - 10.0 - left, save.height);
                let note = if body.is_rich {
                    "保存后只保留文字，不保留格式".to_owned()
                } else {
                    format!("{} 个字符", body.field.length())
                };
                canvas.text(&note, Style::Caption, line, Align::Start, theme.tertiary);
            }
            Body::Picture(body) => {
                let (mut x, mut y) = (MARGIN, save.y);
                if self.has_toolbar() {
                    // Everything for drawing is together, close to the picture.
                    let bar = rect((self.frame.width - TOOLBAR) / 2.0, save.y, TOOLBAR, CELL);
                    canvas.fill(bar, theme.slip, theme.sheet);
                    canvas.stroke(bar, theme.slip, theme.edge, 1.0);
                    let inks = TOOLS + DIVIDE;
                    let line = rect(bar.x + inks - DIVIDE / 2.0, bar.y + 10.0, 1.0, CELL - 20.0);
                    canvas.fill(canvas.snap(line), 0.0, theme.outline.fade(1.5));
                    let place = (bar.x + inks, bar.y + (CELL - INK) / 2.0);
                    self.draw_inks(canvas, body.ink, place, INK, body.draws());
                    x = bar.x;
                } else {
                    // The colors are below the tools, each one in the column of a tool.
                    let bar = rect(MARGIN, save.y - INK_BAR, TOOLS, INK_BAR + CELL);
                    canvas.fill(bar, theme.slip, theme.sheet);
                    canvas.stroke(bar, theme.slip, theme.edge, 1.0);
                    y = bar.y;
                    let line = rect(bar.x + 9.0, bar.y + CELL, bar.width - 18.0, 1.0);
                    canvas.fill(line, 0.0, theme.divider);
                    let place = (
                        bar.x + (PITCH - INK) / 2.0,
                        bar.y + CELL + (INK_BAR - INK) / 2.0,
                    );
                    self.draw_inks(canvas, body.ink, place, PITCH, body.draws());
                }
                // The first two change the whole picture, the others draw on it.
                let line = rect(x + 2.0 * PITCH, y + 10.0, 1.0, CELL - 20.0);
                canvas.fill(canvas.snap(line), 0.0, theme.outline.fade(1.5));
                for (icon, tip, command) in [
                    (Icon::Crop, "裁剪", Command::Tool(Tool::Crop)),
                    (Icon::Turn, "旋转", Command::Turn),
                    (Icon::Pen, "画笔", Command::Tool(Tool::Pen)),
                    (Icon::Arrow, "箭头", Command::Tool(Tool::Arrow)),
                    (Icon::Frame, "方框", Command::Tool(Tool::Frame)),
                    (Icon::Mosaic, "马赛克", Command::Tool(Tool::Mosaic)),
                ] {
                    let cell = rect(x + (PITCH - CELL) / 2.0, y, CELL, CELL).inset(3.5);
                    x += PITCH;
                    let chosen = command == Command::Tool(body.tool);
                    let chosen = self.motion.toggle(("tool", icon), chosen, FAST);
                    let hover = self.hover(canvas, ("tool", icon), cell);
                    self.explain(canvas, cell, tip);
                    let hover_fill = theme.control_hover.fade(hover * (1.0 - chosen));
                    canvas.fill(cell, 6.0, hover_fill);
                    canvas.fill(cell, 6.0, theme.tinted.fade(chosen));
                    let color = theme.icon.mix(theme.accent, hover.max(chosen));
                    canvas.icon(icon, 18.0, cell, color);
                    self.on_click(canvas, cell, Action::Editor(command));
                }
            }
        }
    }

    /// Where the picture is.
    fn stage(&self) -> Rect {
        let mut stage = self.frame.sheet();
        stage.height -= space_for_inks(self.frame.width);
        stage
    }

    /// Whether tools and colors fit into one bar in the middle. Otherwise the colors have their
    /// own one.
    fn has_toolbar(&self) -> bool {
        space_for_inks(self.frame.width) == 0.0
    }
}

/// How much less high pictures are in a panel of this width, because the colors have their own
/// bar below them.
pub fn space_for_inks(width: f32) -> f32 {
    // The button to save stands beside the bar for everything.
    if (width - TOOLBAR) / 2.0 >= MARGIN + SAVE + 12.0 {
        0.0
    } else {
        INK_BAR
    }
}

/// Darkens what will be cut off and shows where the rest can be grabbed.
fn draw_crop(canvas: &mut Canvas, area: Rect, [left, top, right, bottom]: [f32; 4]) {
    let part = rect(area.x + left, area.y + top, right - left, bottom - top);
    let shade = Color::hex(0x0b0e12).alpha(0.56);
    for outside in [
        rect(area.x, area.y, area.width, part.y - area.y),
        rect(
            area.x,
            part.bottom(),
            area.width,
            area.bottom() - part.bottom(),
        ),
        rect(area.x, part.y, part.x - area.x, part.height),
        rect(
            part.right(),
            part.y,
            area.right() - part.right(),
            part.height,
        ),
    ] {
        if outside.width > 0.0 && outside.height > 0.0 {
            canvas.fill(outside, 0.0, shade);
        }
    }
    // Dark and white lines are visible on every picture.
    let dark = Color::hex(0x0b0e12).alpha(0.4);
    let white = Color::hex(0xffffff);
    canvas.stroke(part.inset(-1.0), 0.0, dark, 1.0);
    canvas.stroke(part, 0.0, white.alpha(0.95), 1.0);
    let length = 14.0_f32.min(part.width / 3.0).min(part.height / 3.0);
    const THICK: f32 = 3.0;
    for (x, y, across, down) in [
        (part.x, part.y, 1.0, 1.0),
        (part.right(), part.y, -1.0, 1.0),
        (part.x, part.bottom(), 1.0, -1.0),
        (part.right(), part.bottom(), -1.0, -1.0),
    ] {
        let span =
            |from: f32, direction: f32, length: f32| (from.min(from + direction * length), length);
        let (long_x, long) = span(x, across, length);
        let (thin_y, thin) = span(y, down, THICK);
        let flat = rect(long_x, thin_y, long, thin);
        let (thin_x, thin) = span(x, across, THICK);
        let (long_y, long) = span(y, down, length);
        let upright = rect(thin_x, long_y, thin, long);
        for (grow, color) in [(1.0, dark), (0.0, white)] {
            canvas.fill(flat.inset(-grow), 0.0, color);
            canvas.fill(upright.inset(-grow), 0.0, color);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::field::Key;

    #[test]
    fn a_picture_opens_while_its_key_is_held() {
        let mut opening = Opening {
            entry: 1,
            ticket: 1,
            from: Some(View::List),
        };
        let press = |repeated| {
            Event::Key(KeyPress {
                key: VK_E,
                repeated,
                shift: false,
                control: true,
                alt: false,
            })
        };
        opening.follow(&Event::MouseMove(1.0, 1.0));
        opening.follow(&press(true));
        assert!(opening.from.is_some());
        opening.follow(&press(false));
        assert!(opening.from.is_none());
    }

    const PICTURE: (f32, f32) = (100.0, 50.0);

    fn picture() -> PictureBody {
        let mut body = PictureBody::new(Sketch::new(Pixels {
            width: 100,
            height: 50,
            data: vec![255; 100 * 50 * 4],
        }));
        // Shown at twice its size.
        body.area = rect(10.0, 20.0, 200.0, 100.0);
        body
    }

    #[test]
    fn crops_stay_within_the_picture() {
        let part = [10.0, 10.0, 60.0, 40.0];
        let drag = |edges, distance| dragged_crop(part, edges, distance, PICTURE);
        assert_eq!(drag((0, 0), (5.0, -5.0)), [15.0, 5.0, 65.0, 35.0]);
        assert_eq!(drag((0, 0), (900.0, 900.0)), [50.0, 20.0, 100.0, 50.0]);
        assert_eq!(drag((-1, 0), (-90.0, 7.0)), [0.0, 10.0, 60.0, 40.0]);
        assert_eq!(drag((1, 1), (5.0, 5.0)), [10.0, 10.0, 65.0, 45.0]);
        // Past the opposite edge.
        assert_eq!(drag((1, 0), (-55.0, 0.0)), [5.0, 10.0, 10.0, 40.0]);
    }

    #[test]
    fn the_mouse_chooses_a_part_and_applies_it() {
        let mut body = picture();
        assert_eq!(body.pending_crop(), None);
        body.begin((50.0, 40.0));
        body.drag((150.0, 100.0));
        body.finish();
        let area = Area {
            x: 20,
            y: 10,
            width: 50,
            height: 30,
        };
        assert_eq!(body.pending_crop(), Some(area));
        assert_eq!(body.crop_edges((100.0, 70.0)), Some((0, 0)));
        assert_eq!(body.crop_edges((51.0, 41.0)), Some((-1, -1)));
        assert_eq!(body.crop_edges((200.0, 110.0)), None);
        body.apply_crop();
        assert_eq!(body.sketch.size(), (50, 30));
        assert_eq!(body.pending_crop(), None);
    }

    #[test]
    fn a_new_crop_begins_at_the_edge_of_the_picture() {
        let mut body = picture();
        // 40 pixels of the panel to the left of the picture.
        body.begin((-30.0, 40.0));
        body.drag((110.0, 100.0));
        assert_eq!(body.crop, [0.0, 10.0, 50.0, 40.0]);
    }

    #[test]
    fn keys_that_change_the_picture_end_the_gesture() {
        let mut body = picture();
        body.crop = [10.6, 0.0, 60.4, 50.0];
        body.begin((80.0, 70.0));
        assert!(body.gesture.is_some());
        // Enter, while the mouse still moves the crop.
        body.apply_crop();
        assert_eq!(body.sketch.size(), (49, 50));
        body.drag((10.0, 70.0));
        body.finish();
        assert_eq!(body.pending_crop(), None);
        // Even a crop that is larger than the picture is no reason to fail.
        dragged_crop([10.0, 0.0, 60.0, 50.0], (0, 0), (5.0, 0.0), (49.0, 50.0));
    }

    #[test]
    fn a_click_does_not_crop_or_draw_shapes() {
        let mut body = picture();
        for tool in [Tool::Crop, Tool::Arrow, Tool::Frame, Tool::Mosaic] {
            body.tool = tool;
            body.begin((50.0, 40.0));
            body.finish();
            assert!(body.pending_crop().is_none() && !body.sketch.can_undo());
        }
        body.tool = Tool::Pen;
        body.begin((50.0, 40.0));
        body.finish();
        assert!(body.sketch.can_undo());
    }

    #[test]
    fn line_breaks_stay_as_they_were() {
        for (text, expected) in [("a", "\r\n"), ("a\nb", "\n"), ("a\r\nb", "\r\n")] {
            assert_eq!(TextBody::new(text, false).stored("\n".into()), expected);
        }
    }

    fn change(body: &mut TextBody, change: impl FnOnce(&mut Field) -> Edit) {
        let before = body.field.clone();
        let edit = change(&mut body.field);
        body.changed(before, edit);
    }

    #[test]
    fn typed_words_are_undone_together() {
        let mut body = TextBody::new("一\r\n二", false);
        assert_eq!(body.original, "一\n二");
        for letter in ["a", "b", "\n", "c"] {
            change(&mut body, |field| field.insert(letter));
        }
        let stored = |body: &TextBody| body.stored(body.field.text());
        assert_eq!(stored(&body), "ab\r\nc一\r\n二");
        body.travel(true);
        assert_eq!(body.field.text(), "ab\n一\n二");
        body.travel(true);
        body.travel(true);
        assert_eq!(stored(&body), "一\r\n二");
        assert!(body.past.is_empty());
        body.travel(false);
        assert_eq!(body.field.text(), "ab一\n二");
        change(&mut body, |field| field.key(Key::Backspace, false, false));
        assert!(body.future.is_empty());
        assert_eq!(body.field.text(), "a一\n二");
    }
}
