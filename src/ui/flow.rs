//! A long text in blocks of some lines. They are laid out when they are needed and drawn when they
//! are visible. All lines of a style are equally high, so nothing shows where a block ends.

use std::ops::Range;
use std::time::{Duration, Instant};

use super::canvas::{Canvas, Color, Ink, Layout, Rect, Style};
use super::html::{Document, Emphasis};
use super::look::highlight;

/// Bytes of a block at most. That is about as much as is visible at a time.
const BLOCK: usize = 1200;
/// Less than the empty line that separates them in the text.
const BETWEEN_PARAGRAPHS: f32 = 11.0;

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
        }
    }
}

struct Block {
    layout: Layout,
    top: f32,
}

pub struct Flow {
    script: Script,
    /// The lines are wrapped for this width.
    width: f32,
    blocks: Vec<Block>,
    /// Where the blocks end: in bytes, in UTF-16 units and in pixels.
    bytes: usize,
    units: usize,
    bottom: f32,
    is_complete: bool,
}

impl Flow {
    pub fn new(script: Script) -> Self {
        Self {
            script,
            width: 0.0,
            blocks: Vec::new(),
            bytes: 0,
            units: 0,
            bottom: 0.0,
            is_complete: false,
        }
    }

    /// Lays out what is above `bottom`, and more if there is some of the `time` left. Returns
    /// whether that was all.
    pub fn go_on(&mut self, canvas: &Canvas, width: f32, bottom: f32, time: Duration) -> bool {
        if self.width != width {
            self.width = width;
            self.blocks.clear();
            (self.bytes, self.units, self.bottom) = (0, 0, 0.0);
            self.is_complete = false;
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

    /// The height of the whole text, estimated as long as some of it is left.
    pub fn height(&self) -> f32 {
        if self.is_complete {
            return self.bottom;
        }
        self.bottom * (self.script.text.len() as f32 / self.bytes.max(1) as f32)
    }

    /// Draws the lines that are between the top and the bottom of `visible`.
    pub fn draw(&self, canvas: &Canvas, (x, y): (f32, f32), visible: Rect, color: Color) {
        let is_above = |block: &Block| y + block.top + block.layout.height <= visible.y;
        let first = self.blocks.partition_point(is_above);
        let blocks = self.blocks[first..].iter();
        for block in blocks.take_while(|block| y + block.top < visible.bottom()) {
            canvas.draw_layout(&block.layout, x, y + block.top, color);
        }
    }

    fn add_block(&mut self, canvas: &Canvas) {
        let text = &self.script.text;
        let rest = &text[self.bytes..];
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
        let mut next = length + skipped;
        let mut bottom = self.bottom + layout.height;
        let top = std::mem::replace(&mut self.bottom, bottom);
        if next == paragraph && paragraph < rest.len() {
            next += "\n\n".len();
            bottom += BETWEEN_PARAGRAPHS;
        } else if next == rest.len() {
            self.is_complete = skipped == 0;
        }
        self.units += rest[..next].encode_utf16().count();
        self.bytes += next;
        self.bottom = bottom;
        self.blocks.push(Block { layout, top });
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
    use super::super::app::tests::hidden_canvas;
    use super::super::html;
    use super::*;
    use crate::win::with_private_clipboard;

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
                    let parts: Vec<_> = blocks.flat_map(|block| lines(&block.layout)).collect();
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
                let start = blocks[place].layout.position(0).0;
                blocks[place].layout.position(4).0 - start
            };
            let plain = blocks("<p>🎉 word</p><p>word</p>");
            let bold = blocks("<p>🎉 word</p><p><b>word</b></p>");
            assert_eq!((plain.len(), bold.len()), (2, 2));
            assert_eq!(wide(0, &plain), wide(0, &bold));
            assert!(wide(1, &plain) < wide(1, &bold));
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
                let lines = first.layout.lines().len() as f32;
                assert_eq!(first.layout.height, lines * Style::Reading.line_height());
                assert_eq!(last.top, first.layout.height + BETWEEN_PARAGRAPHS);
                first.layout.height
            };
            let mut widths = (100..300).step_by(10).map(|width| width as f32);
            assert!(widths.any(|width| height("span", width) < height("b", width)));
        });
    }
}
