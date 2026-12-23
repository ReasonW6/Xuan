//! Reduces copied HTML to calm rich text: bold, italic, lists and links, nothing else.

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Emphasis {
    pub bold: bool,
    pub italic: bool,
    pub link: bool,
    pub heading: bool,
}

/// Emphasized ranges of a text in UTF-16 units: start, length.
pub type Runs = Vec<(usize, usize, Emphasis)>;

#[derive(Debug, Default, PartialEq)]
pub struct Document {
    pub text: String,
    pub runs: Runs,
}

impl Document {
    /// The parts between empty lines, with what is emphasized in each.
    pub fn paragraphs(&self) -> Vec<(&str, Runs)> {
        let mut start = 0;
        let parts = self.text.split("\n\n").map(|text| {
            let end = start + text.encode_utf16().count();
            let inside = self.runs.iter().filter_map(|(from, length, emphasis)| {
                let (from, to) = ((*from).max(start), (from + length).min(end));
                (from < to).then(|| (from - start, to - from, *emphasis))
            });
            let part = (text, inside.collect());
            start = end + 2;
            part
        });
        parts.collect()
    }
}

/// Characters shown at most; longer texts would make the panel slow.
pub const MAX_LENGTH: usize = 40_000;

/// Parses the clipboard's `HTML Format`: a header followed by the page.
pub fn parse(data: &[u8]) -> Document {
    let source = String::from_utf8_lossy(data);
    let mut html = match source.find('<') {
        Some(start) => &source[start..],
        None => return Document::default(),
    };
    if let Some(start) = html.find("<!--StartFragment-->") {
        html = &html[start..];
        html = html
            .find("<!--EndFragment-->")
            .map_or(html, |end| &html[..end]);
    }
    Parser::default().run(html)
}

#[derive(Clone, Default)]
struct Element {
    name: String,
    emphasis: Emphasis,
    /// Number of the next list item in `ol`.
    counter: usize,
}

#[derive(Default)]
struct Parser {
    document: Document,
    units: usize,
    characters: usize,
    stack: Vec<Element>,
    /// A space that is only written if more text follows on the line.
    space: bool,
    preformatted: usize,
}

impl Parser {
    fn run(mut self, mut html: &str) -> Document {
        while !html.is_empty() && self.characters < MAX_LENGTH {
            let Some(start) = html.find('<') else {
                self.text(html);
                break;
            };
            self.text(&html[..start]);
            html = &html[start..];
            if html.starts_with("<!--") {
                html = html.find("-->").map_or("", |end| &html[end + 3..]);
                continue;
            }
            let end = tag_end(html);
            let tag = html[1..end].trim_end_matches('/').trim();
            html = html.get(end + 1..).unwrap_or("");
            if let Some(name) = tag.strip_prefix('/') {
                self.close(&name.trim().to_ascii_lowercase());
                continue;
            }
            let name = tag
                .split(|c: char| c.is_whitespace())
                .next()
                .unwrap_or("")
                .to_ascii_lowercase();
            // Their content is not text.
            if matches!(
                name.as_str(),
                "style" | "script" | "head" | "title" | "template"
            ) {
                html = skip_past(html, &format!("</{name}"));
                continue;
            }
            self.open(&name, tag);
        }
        self.document
            .text
            .truncate(self.document.text.trim_end().len());
        self.document
    }

    fn emphasis(&self) -> Emphasis {
        self.stack
            .last()
            .map(|element| element.emphasis)
            .unwrap_or_default()
    }

    fn open(&mut self, name: &str, tag: &str) {
        let mut emphasis = self.emphasis();
        match name {
            "br" => return self.line_break(),
            "img" | "hr" | "meta" | "link" | "input" | "col" | "wbr" | "source" => return,
            "b" | "strong" | "th" => emphasis.bold = true,
            "i" | "em" | "cite" => emphasis.italic = true,
            "a" => emphasis.link = attribute(tag, "href").is_some(),
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                emphasis.bold = true;
                emphasis.heading = true;
            }
            "pre" => self.preformatted += 1,
            _ => {}
        }
        let style = attribute(tag, "style")
            .unwrap_or_default()
            .to_ascii_lowercase();
        if let Some(weight) = declaration(&style, "font-weight") {
            emphasis.bold = matches!(weight, "bold" | "bolder")
                || weight.parse::<u32>().is_ok_and(|weight| weight >= 600);
        }
        if let Some(slant) = declaration(&style, "font-style") {
            emphasis.italic = matches!(slant, "italic" | "oblique");
        }
        if is_block(name) {
            self.start_line();
        }
        if name == "li" {
            let depth = self
                .stack
                .iter()
                .filter(|e| matches!(e.name.as_str(), "ul" | "ol"))
                .count();
            let list = self
                .stack
                .iter_mut()
                .rev()
                .find(|e| matches!(e.name.as_str(), "ul" | "ol"));
            let marker = match list {
                Some(list) if list.name == "ol" => {
                    list.counter += 1;
                    format!("{}. ", list.counter)
                }
                _ => "•  ".to_owned(),
            };
            self.write(&"    ".repeat(depth.saturating_sub(1)), Emphasis::default());
            self.write(&marker, Emphasis::default());
        }
        // Cells of a row stay apart.
        if matches!(name, "td" | "th") && !self.at_line_start() {
            self.write("    ", Emphasis::default());
        }
        self.stack.push(Element {
            name: name.to_owned(),
            emphasis,
            counter: 0,
        });
    }

    fn close(&mut self, name: &str) {
        let Some(index) = self.stack.iter().rposition(|element| element.name == name) else {
            return;
        };
        for element in self.stack.split_off(index) {
            if element.name == "pre" {
                self.preformatted -= 1;
            }
        }
        if is_block(name) {
            self.start_line();
        }
        let is_list = |name: &str| matches!(name, "ul" | "ol");
        let ends_list = is_list(name) && !self.stack.iter().any(|element| is_list(&element.name));
        if ends_list || matches!(name, "p" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6") {
            self.paragraph_gap();
        }
    }

    fn at_line_start(&self) -> bool {
        self.document.text.is_empty() || self.document.text.ends_with('\n')
    }

    fn start_line(&mut self) {
        self.space = false;
        if !self.at_line_start() {
            self.write("\n", Emphasis::default());
        }
    }

    fn line_break(&mut self) {
        self.space = false;
        if !self.document.text.is_empty() && !self.document.text.ends_with("\n\n") {
            self.write("\n", Emphasis::default());
        }
    }

    fn paragraph_gap(&mut self) {
        if !self.document.text.is_empty() && !self.document.text.ends_with("\n\n") {
            self.write("\n", Emphasis::default());
        }
    }

    fn text(&mut self, raw: &str) {
        let text = unescape(raw);
        if self.preformatted > 0 {
            return self.write(&text.replace('\r', ""), self.emphasis());
        }
        let emphasis = self.emphasis();
        let collapsible = |c: char| matches!(c, ' ' | '\t' | '\n' | '\r');
        self.space |= text.starts_with(collapsible);
        for word in text.split(collapsible).filter(|word| !word.is_empty()) {
            if self.space && !self.at_line_start() {
                // The space before an emphasized part does not belong to it.
                let continues = matches!(self.document.runs.last(), Some((start, length, last))
                    if start + length == self.units && *last == emphasis);
                self.write(
                    " ",
                    if continues {
                        emphasis
                    } else {
                        Emphasis::default()
                    },
                );
            }
            self.write(word, emphasis);
            self.space = true;
        }
        self.space = if text.trim_matches(collapsible).is_empty() {
            self.space
        } else {
            text.ends_with(collapsible)
        };
    }

    fn write(&mut self, text: &str, emphasis: Emphasis) {
        let length = text.encode_utf16().count();
        if length == 0 {
            return;
        }
        if emphasis != Emphasis::default() {
            match self.document.runs.last_mut() {
                Some((start, run, last)) if *start + *run == self.units && *last == emphasis => {
                    *run += length;
                }
                _ => self.document.runs.push((self.units, length, emphasis)),
            }
        }
        self.document.text.push_str(text);
        self.units += length;
        self.characters += text.chars().count();
    }
}

fn is_block(name: &str) -> bool {
    matches!(
        name,
        "p" | "div"
            | "li"
            | "ul"
            | "ol"
            | "tr"
            | "table"
            | "pre"
            | "blockquote"
            | "section"
            | "article"
            | "header"
            | "footer"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "dt"
            | "dd"
    )
}

/// Index of the `>` that ends the tag at the start of `html`, ignoring quoted ones.
fn tag_end(html: &str) -> usize {
    let mut quote = None;
    for (index, byte) in html.bytes().enumerate() {
        match (quote, byte) {
            (None, b'>') => return index,
            (None, b'"' | b'\'') => quote = Some(byte),
            (Some(open), _) if open == byte => quote = None,
            _ => {}
        }
    }
    html.len()
}

fn skip_past<'a>(html: &'a str, marker: &str) -> &'a str {
    let lower = html.to_ascii_lowercase();
    let Some(start) = lower.find(marker) else {
        return "";
    };
    lower[start..]
        .find('>')
        .map_or("", |end| &html[start + end + 1..])
}

fn attribute<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let lower = tag.to_ascii_lowercase();
    let mut from = 0;
    loop {
        let start = from + lower[from..].find(name)?;
        from = start + name.len();
        let separated =
            lower[..start].ends_with(|c: char| c.is_whitespace() || c == '"' || c == '\'');
        let Some(value) = tag[from..].trim_start().strip_prefix('=') else {
            continue;
        };
        if !separated {
            continue;
        }
        let value = value.trim_start();
        return Some(match value.chars().next() {
            Some(quote @ ('"' | '\'')) => value[1..].split(quote).next().unwrap_or(""),
            _ => value.split_whitespace().next().unwrap_or(""),
        });
    }
}

fn declaration<'a>(style: &'a str, name: &str) -> Option<&'a str> {
    style.split(';').find_map(|part| {
        let (key, value) = part.split_once(':')?;
        (key.trim() == name).then(|| value.trim())
    })
}

fn unescape(text: &str) -> String {
    let mut result = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find('&') {
        result.push_str(&rest[..start]);
        rest = &rest[start..];
        let entity = rest
            .find(';')
            .filter(|end| *end <= 10)
            .map(|end| &rest[1..end]);
        let character = entity.and_then(|entity| match entity {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            "nbsp" => Some('\u{a0}'),
            "mdash" => Some('—'),
            "ndash" => Some('–'),
            "hellip" => Some('…'),
            "middot" => Some('·'),
            "bull" => Some('•'),
            "ldquo" => Some('“'),
            "rdquo" => Some('”'),
            "lsquo" => Some('‘'),
            "rsquo" => Some('’'),
            "copy" => Some('©'),
            _ => {
                let number = entity.strip_prefix('#')?;
                let code = match number.strip_prefix(['x', 'X']) {
                    Some(hex) => u32::from_str_radix(hex, 16).ok()?,
                    None => number.parse().ok()?,
                };
                char::from_u32(code)
            }
        });
        match (character, entity) {
            (Some(character), Some(entity)) => {
                result.push(character);
                rest = &rest[entity.len() + 2..];
            }
            _ => {
                result.push('&');
                rest = &rest[1..];
            }
        }
    }
    result.push_str(rest);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn emphasized(document: &Document) -> Vec<(String, Emphasis)> {
        let units: Vec<u16> = document.text.encode_utf16().collect();
        document
            .runs
            .iter()
            .map(|(start, length, emphasis)| {
                (
                    String::from_utf16(&units[*start..start + length]).unwrap(),
                    *emphasis,
                )
            })
            .collect()
    }

    #[test]
    fn paragraphs_keep_what_is_emphasized_in_them() {
        let document = parse("<p>一<b>二</b></p><p><b>三</b>四</p>".as_bytes());
        let paragraphs = document.paragraphs();
        assert_eq!(paragraphs.len(), 2);
        for (index, (text, place)) in [("一二", 1), ("三四", 0)].into_iter().enumerate() {
            let (found, runs) = &paragraphs[index];
            assert_eq!(*found, text);
            assert_eq!((runs[0].0, runs[0].1), (place, 1));
            assert!(runs[0].2.bold);
        }
    }

    #[test]
    fn keeps_emphasis_and_drops_fonts_and_colors() {
        let html = "Version:0.9\r\nStartHTML:00\r\n<html><head><style>p{color:red}</style></head><body>\
            <!--StartFragment--><p style=\"font-family:Comic Sans;color:#f0f\">Hi 🎉 <b>bold</b> and \
            <span style='font-style: italic'>slanted</span>, <a href=\"https://a.b/?c>d\">link</a></p>\
            <!--EndFragment--></body></html>";
        let document = parse(html.as_bytes());
        assert_eq!(document.text, "Hi 🎉 bold and slanted, link");
        let bold = Emphasis {
            bold: true,
            ..Default::default()
        };
        let italic = Emphasis {
            italic: true,
            ..Default::default()
        };
        let link = Emphasis {
            link: true,
            ..Default::default()
        };
        assert_eq!(
            emphasized(&document),
            [
                ("bold".into(), bold),
                ("slanted".into(), italic),
                ("link".into(), link)
            ]
        );
    }

    #[test]
    fn lists_and_paragraphs_become_lines() {
        let html =
            "<p>one</p><p>two</p><ul><li>a</li><li>b<ol><li>x</li><li>y</li></ol></li></ul>end";
        let text = parse(html.as_bytes()).text;
        assert_eq!(text, "one\n\ntwo\n\n•  a\n•  b\n    1. x\n    2. y\n\nend");
    }

    #[test]
    fn whitespace_collapses_except_in_code() {
        assert_eq!(parse(b"<div> a \n  b<b> c</b> </div>").text, "a b c");
        assert_eq!(
            parse(b"<pre>fn x() {\r\n    1\r\n}</pre>").text,
            "fn x() {\n    1\n}"
        );
        assert_eq!(
            parse(b"<table><tr><td>1</td><td>2</td></tr><tr><td>3</td></tr></table>").text,
            "1    2\n3"
        );
    }

    #[test]
    fn entities_and_broken_markup_are_harmless() {
        assert_eq!(
            parse(b"<p>a &amp; b &#x4f60;&#22909; &unknown; & c").text,
            "a & b 你好 &unknown; & c"
        );
        for broken in [
            "<",
            "<b",
            "</",
            "<p style=\"",
            "<!--",
            "<style>x",
            "</b></i>",
            "<li>x",
        ] {
            parse(broken.as_bytes());
        }
    }

    #[test]
    fn bold_can_be_switched_off_inside() {
        let document = parse("<b>x<span style=\"font-weight:400\">y</span></b>".as_bytes());
        assert_eq!(emphasized(&document).len(), 1);
    }
}
