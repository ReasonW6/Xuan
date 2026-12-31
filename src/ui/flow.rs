//! A long text in blocks of some lines. They are laid out when they are needed and drawn when they
//! are visible. All lines of a style are equally high, so nothing shows where a block ends.
//!
//! Its pictures are blocks as well. They are looked for when they are nearly visible, and only then
//! it is known how high they are.

use std::ops::Range;
use std::time::{Duration, Instant};

use super::canvas::{Align, Canvas, Ink, Layout, Rect, Style, rect};
use super::figures::{Album, Figure, Found, Source};
use super::html::{Document, Emphasis};
use super::icons::Icon;
use super::loader::View;
use super::look::highlight;
use super::preview::{MAX_PICTURE, Picture, picture_radius};
use super::sites::{Interest, Order};
use super::theme::Theme;

/// Bytes of a block at most. That is about as much as is visible at a time.
const BLOCK: usize = 1200;
/// Less than the empty line that separates them in the text.
const BETWEEN_PARAGRAPHS: f32 = 11.0;
/// Height of a picture as long as nobody knows it, and of the line that tells that there is none.
const UNKNOWN_PICTURE: f32 = 120.0;
const NO_PICTURE: f32 = 36.0;

/// Something that stands out in a text.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Mark {
    Emphasis(Emphasis),
    Ink(Ink),
}

/// A text and how it looks. It can be made on another thread.
#[derive(Debug, PartialEq)]
pub struct Script {
    text: String,
    style: Style,
    /// Ranges in UTF-16 units, one after another: start, length.
    marks: Vec<(usize, usize, Mark)>,
    /// Empty lines are a space between paragraphs. Otherwise they are shown as they are.
    has_paragraphs: bool,
    figures: Vec<Figure>,
}

impl Script {
    pub fn text(document: Document, has_paragraphs: bool) -> Self {
        let marks = document.runs.into_iter();
        let marks = marks.map(|(start, length, run)| (start, length, Mark::Emphasis(run)));
        Self {
            text: document.text,
            style: Style::Reading,
            marks: marks.collect(),
            has_paragraphs,
            figures: document.figures,
        }
    }

    pub fn code(text: String) -> Self {
        let marks = highlight(&text).into_iter();
        let marks = marks.map(|(start, length, ink)| (start, length, Mark::Ink(ink)));
        Self {
            marks: marks.collect(),
            text,
            style: Style::ReadingCode,
            has_paragraphs: false,
            figures: Vec::new(),
        }
    }
}

/// Where a picture of the text is, as far as that is known.
enum State {
    /// Nobody has looked for it yet.
    Unseen,
    /// The loader looks for it, with this ticket.
    Awaited(u64),
    Found(Picture),
    Lost,
}

/// A picture and its place in the text.
pub struct Plate {
    figure: Figure,
    state: State,
    /// Width and height as it is shown. It takes no space if there is nothing to show.
    size: [f32; 2],
    /// How large the file was before the text was copied again, so that not everything moves.
    earlier: Option<(u32, u32)>,
}

impl Plate {
    fn new(figure: Figure) -> Self {
        Self {
            figure,
            state: State::Unseen,
            size: [0.0; 2],
            earlier: None,
        }
    }

    /// What to look for if that was not done yet.
    pub fn look_for(&mut self, ticket: impl FnOnce() -> u64) -> Option<(u64, Figure)> {
        if !matches!(self.state, State::Unseen) {
            return None;
        }
        let ticket = ticket();
        self.state = State::Awaited(ticket);
        Some((ticket, self.figure.clone()))
    }

    /// The picture if it was found, and how large it has to be in device pixels.
    pub fn picture(&mut self, scale: f32) -> Option<(&mut Picture, [u32; 2])> {
        let pixels = self.size.map(|length| (length * scale).round() as u32);
        match &mut self.state {
            State::Found(picture) => Some((picture, pixels)),
            _ => None,
        }
    }

    fn measure(&mut self, width: f32, scale: f32) {
        let written = self.figure.size;
        let file = match &self.state {
            State::Found(picture) => Some(picture.size),
            State::Lost => None,
            State::Unseen | State::Awaited(_) => self.earlier,
        };
        let [mut across, mut down] = match (file, &self.state, written) {
            (Some((across, down)), ..) => {
                let (across, down) = (across as f32, down as f32);
                let factor = match written {
                    [Some(width), _] => width / across,
                    [None, Some(height)] => height / down,
                    // Pages show them like that.
                    [None, None] => 1.0,
                };
                [across * factor, down * factor]
            }
            _ if self.figure.is_extra => [0.0; 2],
            (_, State::Lost, _) => [width, NO_PICTURE],
            (.., [Some(width), Some(height)]) => [width, height],
            _ => [width, UNKNOWN_PICTURE],
        };
        if down > 0.0 {
            let most = (width / across).min(MAX_PICTURE / scale / down);
            (across, down) = (across * most.min(1.0), down * most.min(1.0));
            // Whole pixels, so that all edges are sharp.
            let whole = |length: f32| (length * scale).round().max(1.0) / scale;
            (across, down) = (whole(across), whole(down));
        }
        self.size = [across, down];
    }

    fn draw(&self, canvas: &mut Canvas, (x, y): (f32, f32), theme: &Theme, is_moving: bool) {
        let area = canvas.snap(rect(x, y, self.size[0], self.size[1]));
        let radius = picture_radius(self.size, theme.inner);
        if let State::Found(Picture {
            bitmap: Some(bitmap),
            is_awaited,
            ..
        }) = &self.state
        {
            canvas.part(bitmap, [area, area], radius, is_moving || *is_awaited);
            canvas.stroke(area, radius, theme.outline, 1.0);
            return;
        }
        canvas.fill(area, radius, theme.well);
        if !matches!(self.state, State::Lost) {
            canvas.icon(Icon::Image, 24.0, area, theme.icon);
            return;
        }
        let icon = rect(area.x + 10.0, area.y, 16.0, area.height);
        canvas.icon(Icon::Image, 16.0, icon, theme.icon);
        let line = rect(area.x + 34.0, area.y, area.width - 44.0, area.height);
        let words = match &self.figure.source {
            _ if !self.figure.name.is_empty() => &self.figure.name,
            Source::Web { .. } => "没有下载这张图片",
            Source::File(_) => "图片文件已移动或删除",
            _ => "无法显示这张图片",
        };
        canvas.text(words, Style::Label, line, Align::Start, theme.tertiary);
    }
}

enum Part {
    Lines(Layout),
    /// The picture with this index.
    Plate(usize),
}

struct Block {
    part: Part,
    top: f32,
    height: f32,
    /// Space below it.
    gap: f32,
}

pub struct Flow {
    script: Script,
    /// The lines are wrapped for this width.
    width: f32,
    blocks: Vec<Block>,
    /// Where the blocks end: in bytes, in UTF-16 units and in pixels, and the space that follows if
    /// there is another one.
    bytes: usize,
    units: usize,
    bottom: f32,
    gap: f32,
    is_complete: bool,
    plates: Vec<Plate>,
    /// Pictures that are in a block.
    placed: usize,
    /// More is known about pictures than when they were measured.
    is_outdated: bool,
    audience: Audience,
    album: Album,
}

/// Whoever sees the text. Without them, its pictures are not loaded any more.
#[derive(Default)]
struct Audience(Interest);

impl Drop for Audience {
    fn drop(&mut self) {
        self.0.end();
    }
}

impl Flow {
    pub fn new(script: Script) -> Self {
        Self {
            plates: script.figures.iter().cloned().map(Plate::new).collect(),
            script,
            width: 0.0,
            blocks: Vec::new(),
            bytes: 0,
            units: 0,
            bottom: 0.0,
            gap: 0.0,
            is_complete: false,
            placed: 0,
            is_outdated: false,
            audience: Audience::default(),
            album: Album::default(),
        }
    }

    /// Lays out what is above `bottom`, and more if there is some of the `time` left. Returns
    /// whether that was all.
    pub fn go_on(&mut self, canvas: &Canvas, width: f32, bottom: f32, time: Duration) -> bool {
        if self.width != width {
            self.width = width;
            self.blocks.clear();
            (self.bytes, self.units, self.placed) = (0, 0, 0);
            (self.bottom, self.gap) = (0.0, 0.0);
            self.is_complete = false;
            let plates = self.plates.iter_mut();
            plates.for_each(|plate| plate.measure(width, canvas.scale()));
        }
        let start = Instant::now();
        while !self.is_complete && (self.bottom < bottom || start.elapsed() < time) {
            self.add_block(canvas);
        }
        self.is_complete
    }

    #[cfg(test)]
    pub fn text(&self) -> &str {
        &self.script.text
    }

    /// The size of each picture, and whether it can be seen.
    #[cfg(test)]
    pub fn shown_plates(&self) -> Vec<([f32; 2], bool)> {
        let is_seen = |plate: &Plate| match &plate.state {
            State::Found(picture) => picture.bitmap.is_some(),
            _ => false,
        };
        let plates = self.plates.iter();
        plates.map(|plate| (plate.size, is_seen(plate))).collect()
    }

    /// As if all pictures were found and had this many pixels in each direction.
    #[cfg(test)]
    pub fn find_plates(&mut self, side: u32) {
        for plate in &mut self.plates {
            let original = super::loader::Original::Data(Vec::new().into());
            plate.state = State::Found(Picture::new(Some(original), (side, side), None));
        }
        self.is_outdated = true;
    }

    /// The height of the whole text, estimated as long as some of it is left.
    pub fn height(&self) -> f32 {
        if self.is_complete {
            return self.bottom;
        }
        let height = |plates: &[Plate]| plates.iter().map(|plate| plate.size[1]).sum::<f32>();
        let lines = self.bottom - height(&self.plates[..self.placed]);
        let share = self.script.text.len() as f32 / self.bytes.max(1) as f32;
        height(&self.plates) + lines * share
    }

    /// Whether it says the same. Then it can stay with the pictures that it has.
    pub fn shows_same(&self, other: &Self) -> bool {
        self.script == other.script
    }

    /// Takes the place of an earlier copy, which may have had other pictures in its files.
    pub fn go_on_from(&mut self, before: Self) {
        if !self.shows_same(&before) {
            return;
        }
        for (plate, old) in self.plates.iter_mut().zip(before.plates) {
            if let State::Found(picture) = old.state {
                plate.earlier = Some(picture.size);
                // The same address leads to the same picture.
                if matches!(old.figure.source, Source::Web { .. } | Source::Data(_)) {
                    plate.state = State::Found(picture);
                }
            }
        }
    }

    pub fn order(&self) -> Order {
        self.audience.0.order()
    }

    pub fn album(&self) -> Album {
        self.album.clone()
    }

    /// Pictures that have a place, with their top and bottom.
    pub fn placed_plates(&mut self) -> impl Iterator<Item = (&mut Plate, f32, f32)> {
        let places = self.blocks.iter().filter_map(|block| match block.part {
            Part::Plate(_) => Some((block.top, block.top + block.height)),
            Part::Lines(_) => None,
        });
        let plates = self.plates.iter_mut().zip(places);
        plates.map(|(plate, (top, bottom))| (plate, top, bottom))
    }

    /// The loader has looked for a picture.
    pub fn figure_found(&mut self, ticket: u64, found: Option<Found>) {
        let is_it = |plate: &&mut Plate| matches!(plate.state, State::Awaited(it) if it == ticket);
        if let Some(plate) = self.plates.iter_mut().find(is_it) {
            plate.state = match found {
                // Such a dot only tells someone that the page was opened.
                Some((_, (width, height))) if width.min(height) <= 2 => {
                    plate.figure.is_extra = true;
                    State::Lost
                }
                Some((original, size)) => State::Found(Picture::new(Some(original), size, None)),
                None => State::Lost,
            };
            self.is_outdated = true;
        }
    }

    /// The loader has read a picture in the size that it was asked for.
    pub fn picture_loaded(&mut self, ticket: u64, view: Option<View>) {
        for plate in &mut self.plates {
            if let State::Found(picture) = &mut plate.state
                && picture.awaits(ticket)
            {
                if view.is_none() && picture.bitmap.is_none() {
                    plate.state = State::Lost;
                } else {
                    picture.take(view);
                }
                self.is_outdated = true;
                return;
            }
        }
    }

    /// Gives pictures the space that they need by now. If they need another one than before, it tells
    /// how far that moved what is visible below `top`.
    pub fn settle(&mut self, canvas: &Canvas, top: f32) -> Option<f32> {
        if !std::mem::take(&mut self.is_outdated) || self.width == 0.0 {
            return None;
        }
        let mut shift = 0.0;
        for plate in &mut self.plates {
            plate.measure(self.width, canvas.scale());
        }
        let blocks = std::mem::take(&mut self.blocks);
        (self.bottom, self.gap) = (0.0, 0.0);
        // What is below a picture stays in place, even if that is still visible.
        let mut moves_with_next = true;
        for mut block in blocks {
            let before = block.top;
            let is_plate = if let Part::Plate(index) = block.part {
                block.height = self.plates[index].size[1];
                true
            } else {
                false
            };
            self.put(block);
            let distance = self.blocks.last().map_or(0.0, |block| block.top - before);
            if before < top {
                (shift, moves_with_next) = (distance, is_plate);
            } else if std::mem::take(&mut moves_with_next) {
                shift = distance;
            }
        }
        Some(shift)
    }

    /// Puts a block below the others.
    fn put(&mut self, mut block: Block) {
        let is_plate = matches!(block.part, Part::Plate(_));
        if is_plate && block.height == 0.0 {
            block.top = self.bottom;
            self.blocks.push(block);
            return;
        }
        if is_plate && self.bottom > 0.0 {
            self.gap = self.gap.max(BETWEEN_PARAGRAPHS);
        }
        block.top = self.bottom + self.gap;
        self.bottom = block.top + block.height;
        self.gap = block.gap;
        self.blocks.push(block);
    }

    /// Draws what is between the top and the bottom of `visible`. While something is `moving`,
    /// pictures may be drawn in a hurry.
    pub fn draw(
        &self,
        canvas: &mut Canvas,
        (x, y): (f32, f32),
        visible: Rect,
        theme: &Theme,
        moving: bool,
    ) {
        let is_above = |block: &Block| y + block.top + block.height <= visible.y;
        let first = self.blocks.partition_point(is_above);
        let blocks = self.blocks[first..].iter();
        for block in blocks.take_while(|block| y + block.top < visible.bottom()) {
            let place = (x, y + block.top);
            match &block.part {
                Part::Lines(layout) => canvas.draw_layout(layout, place.0, place.1, theme.text),
                Part::Plate(_) if block.height == 0.0 => {}
                Part::Plate(index) => self.plates[*index].draw(canvas, place, theme, moving),
            }
        }
    }

    /// Goes behind this many bytes of the text.
    fn skip(&mut self, bytes: usize) {
        let skipped = &self.script.text[self.bytes..self.bytes + bytes];
        self.units += skipped.encode_utf16().count();
        self.bytes += bytes;
    }

    fn add_block(&mut self, canvas: &Canvas) {
        let text = &self.script.text;
        let figure = self.script.figures.get(self.placed);
        let end = figure.map_or(text.len(), |figure| figure.place);
        let is_line_end = |byte: &u8| matches!(byte, b'\r' | b'\n');
        let is_empty = |text: &str| text.as_bytes().iter().all(is_line_end);
        if figure.is_some() && (end <= self.bytes || is_empty(&text[self.bytes..end])) {
            let index = self.placed;
            self.placed += 1;
            self.put(Block {
                part: Part::Plate(index),
                top: 0.0,
                height: self.plates[index].size[1],
                gap: BETWEEN_PARAGRAPHS,
            });
            self.skip(end.saturating_sub(self.bytes));
            if self.script.has_paragraphs {
                let rest = self.script.text[self.bytes..].bytes();
                self.skip(rest.take_while(is_line_end).count());
            }
            let is_last = self.placed == self.plates.len();
            // There is an empty line at the end if the text is shown as it is.
            let has_line = !self.script.has_paragraphs && self.script.text.ends_with('\n');
            self.is_complete = is_last && !has_line && self.bytes == self.script.text.len();
            return;
        }
        let mut rest = &text[self.bytes..end];
        let mut has_gap = false;
        if figure.is_some() {
            // The line ends in front of the picture anyway.
            let whole = rest;
            rest = rest.strip_suffix('\n').unwrap_or(rest);
            rest = rest.strip_suffix('\r').unwrap_or(rest);
            if self.script.has_paragraphs {
                rest = rest.trim_end_matches(['\r', '\n']);
                // There may be nothing to show between this paragraph and the next one.
                let behind = text[end..].bytes().take_while(is_line_end);
                let ends = whole.bytes().skip(rest.len()).chain(behind);
                has_gap = ends.filter(|byte| *byte == b'\n').count() > 1;
            }
        }
        let paragraph = match self.script.has_paragraphs {
            true => rest.find("\n\n").unwrap_or(rest.len()),
            false => rest.len(),
        };
        let part = &rest[..paragraph];
        // How much is in the block, and how much of a line break follows it.
        let (length, skipped) = match part.floor_char_boundary(BLOCK) {
            end if end == part.len() => (end, 0),
            end => match part[..end].rfind('\n') {
                Some(end) => {
                    let line = part[..end].strip_suffix('\r').unwrap_or(&part[..end]);
                    (line.len(), end + 1 - line.len())
                }
                None => self.lines_of_long_one(canvas, part),
            },
        };
        let layout = self.layout(canvas, self.bytes..self.bytes + length, self.units);
        let (mut next, mut gap) = (length + skipped, 0.0);
        if next == paragraph && paragraph < rest.len() {
            next += "\n\n".len();
            gap = BETWEEN_PARAGRAPHS;
        } else if next == rest.len() && skipped == 0 {
            if has_gap {
                gap = BETWEEN_PARAGRAPHS;
            }
            next = end - self.bytes;
            self.is_complete = figure.is_none();
        }
        self.skip(next);
        self.put(Block {
            height: layout.height,
            part: Part::Lines(layout),
            top: 0.0,
            gap,
        });
    }

    /// The first lines of a text that has no line break for long: their length, and that of a sign
    /// behind them that ends a line in another way.
    fn lines_of_long_one(&self, canvas: &Canvas, text: &str) -> (usize, usize) {
        let mut length = BLOCK;
        loop {
            let end = text.floor_char_boundary(length);
            let layout = self.layout(canvas, self.bytes..self.bytes + end, self.units);
            let lines = layout.lines();
            // What follows could still change the last ones.
            let kept = lines.len().saturating_sub(2);
            if kept > 1 {
                let units = lines[..kept].iter().map(|(length, _)| length).sum();
                let ending = lines[kept - 1].1;
                let bytes = |units| bytes_of(&text[..end], units);
                return (bytes(units - ending), bytes(units) - bytes(units - ending));
            }
            if end == text.len() {
                return (end, 0);
            }
            length *= 2;
        }
    }

    /// Lays out a part of the text, given in bytes. It begins at this unit of UTF-16.
    fn layout(&self, canvas: &Canvas, part: Range<usize>, start: usize) -> Layout {
        let Script { style, marks, .. } = &self.script;
        let text = &self.script.text[part];
        let mut layout = canvas.document(text, *style, self.width);
        let end = start + text.encode_utf16().count();
        let first = marks.partition_point(|(from, length, _)| from + length <= start);
        let marks = marks[first..].iter().take_while(|(from, ..)| *from < end);
        for (from, length, mark) in marks {
            let (from, to) = ((*from).max(start), (from + length).min(end));
            let (from, length) = (from - start, to - from);
            match mark {
                Mark::Emphasis(emphasis) => canvas.format(&layout, &[(from, length, *emphasis)]),
                Mark::Ink(ink) => canvas.color_range(&layout, from, length, *ink),
            }
        }
        // Emphasis can make lines longer.
        layout.measure();
        layout
    }
}

/// How many bytes so many units of UTF-16 at the beginning of a text take.
fn bytes_of(text: &str, units: usize) -> usize {
    let mut unit = 0;
    let mut characters = text.char_indices();
    let end = characters.find(|(_, character)| {
        let is_behind = unit >= units;
        unit += character.len_utf16();
        is_behind
    });
    end.map_or(text.len(), |(at, _)| at)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::super::app::tests::hidden_canvas;
    use super::super::loader::Original;
    use super::super::{figures, html};
    use super::*;
    use crate::win::with_private_clipboard;

    fn layout(block: &Block) -> &Layout {
        match &block.part {
            Part::Lines(layout) => layout,
            Part::Plate(_) => panic!("a picture"),
        }
    }

    fn finish(flow: &mut Flow, canvas: &Canvas, width: f32) {
        assert!(flow.go_on(canvas, width, f32::MAX, Duration::ZERO));
    }

    #[test]
    fn blocks_have_the_same_lines_as_the_whole_text() {
        with_private_clipboard(|_| {
            let canvas = hidden_canvas();
            let words = "Some words, 一些文字。 and more ".repeat(300);
            for (name, text) in [
                ("empty", String::new()),
                ("short", "a".to_owned()),
                ("lines", "first\r\n\r\n\nsecond line\n".repeat(300)),
                ("ends with lines", format!("{}\n\n\n", "word\n".repeat(700))),
                ("one line", words.clone()),
                ("no spaces", "长".repeat(900) + &"x🎉".repeat(3000)),
                (
                    "other line breaks",
                    words.replace("。 ", "\r") + "\u{2028}end",
                ),
                ("both", format!("a\n{words}\nb\n{words}")),
            ] {
                for (width, style) in [(300.0, Style::Reading), (75.0, Style::ReadingCode)] {
                    let whole = canvas.document(&text, style, width);
                    let mut script = Script::code(text.clone());
                    script.style = style;
                    let mut flow = Flow::new(script);
                    finish(&mut flow, &canvas, width);
                    assert_eq!(flow.height(), whole.height, "{name}");
                    let lines = |layout: &Layout| -> Vec<usize> {
                        let lines = layout.lines().into_iter();
                        lines.map(|(length, ending)| length - ending).collect()
                    };
                    let blocks = flow.blocks.iter();
                    let parts: Vec<_> = blocks.flat_map(|block| lines(layout(block))).collect();
                    assert_eq!(parts, lines(&whole), "{name}");
                    let is_long = text.len() > 2 * BLOCK;
                    assert_eq!(flow.blocks.len() > 2, is_long, "{name}");
                }
            }
        });
    }

    #[test]
    fn paragraphs_keep_what_is_emphasized_in_them() {
        with_private_clipboard(|_| {
            let canvas = hidden_canvas();
            let blocks = |html: &str| {
                let mut flow = Flow::new(Script::text(html::parse(html.as_bytes()), true));
                finish(&mut flow, &canvas, 300.0);
                flow.blocks
            };
            let wide = |place: usize, blocks: &[Block]| {
                let start = layout(&blocks[place]).position(0).0;
                layout(&blocks[place]).position(4).0 - start
            };
            let plain = blocks("<p>🎉 word</p><p>word</p>");
            let bold = blocks("<p>🎉 word</p><p><b>word</b></p>");
            assert_eq!((plain.len(), bold.len()), (2, 2));
            assert_eq!(wide(0, &plain), wide(0, &bold));
            assert!(wide(1, &plain) < wide(1, &bold));
        });
    }

    /// What the blocks are, each with its top and its height.
    fn outline(flow: &Flow) -> Vec<(String, f32, f32)> {
        let mut text = flow.script.text.as_str();
        let blocks = flow.blocks.iter().map(|block| {
            let name = match &block.part {
                Part::Plate(index) => format!("picture {index}"),
                Part::Lines(layout) => {
                    let units = layout.lines().iter().map(|(length, _)| length).sum();
                    text = text.trim_start_matches('\n');
                    let (lines, rest) = text.split_at(bytes_of(text, units));
                    text = rest;
                    lines.to_owned()
                }
            };
            (name, block.top, block.height)
        });
        blocks.collect()
    }

    fn found(size: (u32, u32)) -> Option<Found> {
        Some((Original::Data(Arc::default()), size))
    }

    #[test]
    fn pictures_stand_between_the_lines_around_them() {
        with_private_clipboard(|_| {
            let canvas = hidden_canvas();
            let line = Style::Reading.line_height();
            let html = "<p>one</p><p><img src=https://a.example/1 width=600 height=300></p><p>two \
                <img src=https://a.example/2 height=50 alt=x>three</p>\
                <img src=https://a.example/3>";
            let mut flow = Flow::new(Script::text(html::parse(html.as_bytes()), true));
            finish(&mut flow, &canvas, 300.0);
            // Those of an unknown size are as wide as the text.
            let gap = BETWEEN_PARAGRAPHS;
            let mut expected = Vec::new();
            let mut top = 0.0;
            for (name, height) in [
                ("one", line),
                ("picture 0", 150.0),
                ("two", line),
                ("picture 1", UNKNOWN_PICTURE),
                ("three", line),
                ("picture 2", UNKNOWN_PICTURE),
            ] {
                expected.push((name.to_owned(), top, height));
                top += height + gap;
            }
            assert_eq!(outline(&flow), expected);
            assert_eq!(flow.height(), top - gap);

            // They get their own height once it is known, or a line that tells what is missing.
            let mut tickets = Vec::new();
            for (plate, ..) in flow.placed_plates() {
                tickets.extend(plate.look_for(|| 1));
                assert!(plate.look_for(|| 2).is_none());
                plate.state = State::Awaited(tickets.len() as u64);
            }
            assert_eq!(tickets.len(), 3);
            flow.figure_found(2, found((100, 100)));
            flow.figure_found(3, None);
            flow.figure_found(9, found((1, 1)));
            flow.settle(&canvas, 0.0);
            let heights = |flow: &Flow| {
                flow.plates
                    .iter()
                    .map(|plate| plate.size)
                    .collect::<Vec<_>>()
            };
            let expected = [[300.0, 150.0], [50.0, 50.0], [300.0, NO_PICTURE]];
            assert_eq!(heights(&flow), expected);
            let last = outline(&flow).pop().unwrap();
            let above = 3.0 * line + 200.0 + 5.0 * gap;
            assert_eq!(last, ("picture 2".to_owned(), above, NO_PICTURE));
            // A dot that only counts visitors leaves nothing, not even a space.
            flow.figure_found(1, found((1, 1)));
            flow.settle(&canvas, 0.0);
            assert_eq!(outline(&flow)[2].1, line + gap);
        });
    }

    #[test]
    fn a_text_that_names_pictures_looks_the_same_without_them() {
        with_private_clipboard(|_| {
            let canvas = hidden_canvas();
            let text = "one\n![a](D:\\a.png)\n\ntwo ![b](D:\\b.png)\nthree\n\n\n![c](D:\\c.png)";
            for has_paragraphs in [false, true] {
                let document = |figures| Document {
                    text: text.to_owned(),
                    figures,
                    ..Document::default()
                };
                let flow = |figures| {
                    let mut flow = Flow::new(Script::text(document(figures), has_paragraphs));
                    finish(&mut flow, &canvas, 300.0);
                    flow
                };
                let plain = flow(Vec::new());
                let mut named = flow(figures::in_markdown(text));
                assert_eq!(named.plates.len(), 3);
                assert_eq!(named.height(), plain.height(), "{has_paragraphs}");
                let line = Style::Reading.line_height();
                named.plates[1].state = State::Awaited(1);
                named.figure_found(1, found((30, 20)));
                // It is above what is visible, and that stays where it is.
                let top = named.blocks[3].top + 1.0;
                let shift = named.settle(&canvas, top + line);
                assert_eq!(
                    named.height() - plain.height(),
                    20.0 + 2.0 * BETWEEN_PARAGRAPHS
                );
                assert_eq!(shift, Some(20.0 + 2.0 * BETWEEN_PARAGRAPHS));
                for text in [
                    "one ![b](D:\\b.png)\r\ntwo",
                    "![b](D:\\b.png)\r\n",
                    "![b](D:\\b.png)\n\n",
                ] {
                    if has_paragraphs && text.ends_with('\n') {
                        continue;
                    }
                    let height = |figures| {
                        let document = Document {
                            text: text.to_owned(),
                            figures,
                            ..Document::default()
                        };
                        let mut flow = Flow::new(Script::text(document, has_paragraphs));
                        finish(&mut flow, &canvas, 300.0);
                        flow.height()
                    };
                    let figures = figures::in_markdown(text);
                    assert_eq!(figures.len(), 1);
                    assert_eq!(height(figures), height(Vec::new()), "{text:?}");
                }
            }
        });
    }

    #[test]
    fn a_text_that_is_copied_again_keeps_its_height_and_web_pictures() {
        with_private_clipboard(|_| {
            let canvas = hidden_canvas();
            let html = "<img src=https://a.example/1><p>one</p><img src=file:///C:/2.png>\
                <p>two</p><img src=https://a.example/3>";
            let flow = |html: &str| {
                let mut flow = Flow::new(Script::text(html::parse(html.as_bytes()), true));
                finish(&mut flow, &canvas, 300.0);
                flow
            };
            let mut before = flow(html);
            for (index, found) in [found((200, 400)), found((100, 50)), None]
                .into_iter()
                .enumerate()
            {
                before.plates[index].state = State::Awaited(1);
                before.figure_found(1, found);
            }
            before.settle(&canvas, 0.0);
            let heights = |flow: &Flow| flow.plates.iter().map(|it| it.size[1]).collect::<Vec<_>>();
            assert_eq!(heights(&before), [400.0, 50.0, NO_PICTURE]);
            let mut again = Flow::new(Script::text(html::parse(html.as_bytes()), true));
            again.go_on_from(before);
            finish(&mut again, &canvas, 300.0);
            assert_eq!(heights(&again), [400.0, 50.0, UNKNOWN_PICTURE]);
            assert!(matches!(again.plates[0].state, State::Found(_)));
            // Its file may have another picture in it now, and the last one may be there by now.
            assert!(matches!(again.plates[1].state, State::Unseen));
            assert!(matches!(again.plates[2].state, State::Unseen));
            again.plates[1].state = State::Awaited(1);
            again.figure_found(1, None);
            again.settle(&canvas, 0.0);
            assert_eq!(heights(&again), [400.0, NO_PICTURE, UNKNOWN_PICTURE]);
            let mut other = flow("<img src=https://a.example/4>");
            other.go_on_from(again);
            assert!(matches!(other.plates[0].state, State::Unseen));
        });
    }

    #[test]
    fn what_is_visible_stays_in_place_when_a_picture_above_it_gets_its_height() {
        with_private_clipboard(|_| {
            let canvas = hidden_canvas();
            let html = "<p>one</p><img src=https://a.example/1><p>two</p><img src=https://a.example/2>\
                <p>three</p>";
            for (top, moves) in [(-14.0, false), (30.0, false), (60.0, true), (200.0, true)] {
                let mut flow = Flow::new(Script::text(html::parse(html.as_bytes()), true));
                finish(&mut flow, &canvas, 300.0);
                flow.plates[0].state = State::Awaited(1);
                flow.figure_found(1, found((300, 400)));
                let expected = if moves { 400.0 - UNKNOWN_PICTURE } else { 0.0 };
                assert_eq!(flow.settle(&canvas, top), Some(expected), "{top}");
                assert_eq!(flow.settle(&canvas, top), None);
            }
        });
    }

    #[test]
    fn only_what_is_needed_is_laid_out() {
        with_private_clipboard(|_| {
            let canvas = hidden_canvas();
            let text = "one line of text\n".repeat(2000);
            let mut flow = Flow::new(Script::code(text));
            assert!(!flow.go_on(&canvas, 300.0, 500.0, Duration::ZERO));
            assert!(flow.bottom >= 500.0 && flow.bottom < 5000.0);
            let estimated = flow.height();
            finish(&mut flow, &canvas, 300.0);
            assert!((estimated / flow.height() - 1.0).abs() < 0.05);
            // Another width begins again.
            assert!(!flow.go_on(&canvas, 200.0, 500.0, Duration::ZERO));
        });
    }

    #[test]
    fn paragraphs_are_as_high_as_their_emphasized_lines() {
        with_private_clipboard(|_| {
            let canvas = hidden_canvas();
            let height = |tag: &str, width| {
                let text = "words that fill a line or two of it ".repeat(4);
                let html = format!("<p><{tag}>{text}</{tag}></p><p>end</p>");
                let mut flow = Flow::new(Script::text(html::parse(html.as_bytes()), true));
                finish(&mut flow, &canvas, width);
                let [first, last] = &flow.blocks[..] else {
                    panic!("{}", flow.blocks.len());
                };
                let lines = layout(first).lines().len() as f32;
                assert_eq!(first.height, lines * Style::Reading.line_height());
                assert_eq!(last.top, first.height + BETWEEN_PARAGRAPHS);
                first.height
            };
            let mut widths = (100..300).step_by(10).map(|width| width as f32);
            assert!(widths.any(|width| height("span", width) < height("b", width)));
        });
    }
}
