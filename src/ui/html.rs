//! Reduces copied HTML to calm rich text: bold, italic, lists, links and pictures, nothing else. A
//! copy that is only a table keeps its cells.

use super::figures::{self, Figure, Named};
use super::table::{Cell, Table};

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
    /// In the order of their places.
    pub figures: Vec<Figure>,
}

/// Characters shown at most; longer texts would make the panel slow.
pub const MAX_LENGTH: usize = 40_000;

/// Parses the clipboard's `HTML Format`: a header followed by the page.
pub fn parse(data: &[u8]) -> Document {
    let source = String::from_utf8_lossy(page(data));
    let parser = Parser {
        page: origin(data),
        ..Default::default()
    };
    parser.run(split(&source).1)
}

/// The address of the page, if the header tells it.
fn origin(data: &[u8]) -> String {
    let header = &data[..page_start(data)];
    let mut lines = header.split(|byte| matches!(byte, b'\r' | b'\n'));
    let address = lines.find_map(|line| {
        let (name, value) = header_line(line)?;
        (name == "sourceurl").then(|| String::from_utf8_lossy(value).trim().to_owned())
    });
    address.unwrap_or_default()
}

/// The page without the header, as a file has it. It keeps what surrounds the copied part, because
/// there are the styles. It is empty if there are no tags at all.
pub fn page(data: &[u8]) -> &[u8] {
    &data[page_start(data)..]
}

/// Where the page begins. What is before that is about the clipboard, and tells where the page is
/// from.
fn page_start(data: &[u8]) -> usize {
    const MOST_LINES: usize = 30;
    const MARK: &[u8] = "\u{feff}".as_bytes();
    let behind_mark = |place: usize| {
        let has_mark = data[place..].starts_with(MARK);
        if has_mark { place + MARK.len() } else { place }
    };
    let first_tag = |place: usize| {
        let found = data[place..].iter().position(|byte| *byte == b'<');
        found.map_or(data.len(), |found| place + found)
    };
    let (mut html, mut html_end, mut fragment) = (None, None, None);
    let mut place = behind_mark(0);
    // The last line with a name that every header has, and the end of all that look like one.
    let (mut last, mut end) = (place..place, place);
    let mut names = Vec::new();
    let mut same_line = None;
    for line in data[place..].split_inclusive(|byte| matches!(byte, b'\r' | b'\n')) {
        let next = place + line.len();
        if !line.trim_ascii().is_empty() {
            let Some((name, value)) = header_line(line) else {
                break;
            };
            // A page can begin like a header.
            if names.contains(&name) || names.len() == MOST_LINES {
                break;
            }
            // The page can follow in the same line, but some addresses have such a sign, too.
            let is_odd_address = name == "sourceurl"
                && !value
                    .trim_ascii_start()
                    .get(..4)
                    .is_some_and(|start| start.eq_ignore_ascii_case(b"http"));
            if !is_odd_address && line.contains(&b'<') {
                same_line = Some(first_tag(place));
                (last, end, place) = (place..next, next, next);
                break;
            }
            let number = std::str::from_utf8(value.trim_ascii()).ok();
            let number = number.and_then(|number| number.parse::<usize>().ok());
            let number = number.filter(|number| *number > 0);
            match name.as_str() {
                "starthtml" => html = number,
                "endhtml" => html_end = number,
                "startfragment" => fragment = number,
                _ => {}
            }
            if NAMES.contains(&&*name) {
                last = place..next;
            }
            names.push(name);
            end = next;
        }
        place = next;
    }
    let tag = first_tag(last.end);
    // Text can come before the first tag, and only the numbers tell. Some programs count wrong, but
    // hardly so that the end is right.
    let written = data.trim_ascii_end();
    let written = written
        .iter()
        .rposition(|byte| *byte != 0)
        .map_or(0, |at| at + 1);
    let is_right = |start: &usize| {
        if *start <= last.start || *start > tag {
            return false;
        }
        let has_tag = tag < data.len();
        data[behind_mark(*start)..].starts_with(b"<")
            || has_tag
                && match html_end {
                    Some(html_end) => {
                        *start >= last.end && (written..=data.len()).contains(&html_end)
                    }
                    None => (end..=place).contains(start),
                }
    };
    let start = html.filter(is_right).or(fragment.filter(is_right));
    start.map_or(same_line.unwrap_or(tag), behind_mark)
}

/// What every header can have.
const NAMES: [&str; 8] = [
    "version",
    "starthtml",
    "endhtml",
    "startfragment",
    "endfragment",
    "startselection",
    "endselection",
    "sourceurl",
];

/// Name and value of a line that belongs to the header.
fn header_line(line: &[u8]) -> Option<(String, &[u8])> {
    let line = line.trim_ascii_start();
    let colon = line.iter().take(32).position(|byte| *byte == b':')?;
    let (name, value) = (&line[..colon], &line[colon + 1..]);
    if name.is_empty() || !name.iter().all(u8::is_ascii_alphanumeric) {
        return None;
    }
    let name = String::from_utf8_lossy(name).to_ascii_lowercase();
    // Some programs have lines of their own. A sentence or an address is none.
    let is_like_one = || {
        let begins_text = |byte: &u8| byte.is_ascii_whitespace() || *byte == b'/';
        !value.first().is_none_or(begins_text) && !value.contains(&b'<')
    };
    (NAMES.contains(&&*name) || is_like_one()).then_some((name, value))
}

/// What is before the copied part of the page, and that part.
fn split(source: &str) -> (&str, &str) {
    let Some(start) = source.find("<!--StartFragment-->") else {
        return ("", source);
    };
    let (before, html) = source.split_at(start);
    let end = html.find("<!--EndFragment-->").unwrap_or(html.len());
    (before, &html[..end])
}

/// Cells with more characters than this are parts of a page that is made of tables.
const LONGEST_CELL: usize = 1000;

/// The table that was copied, if there is nothing else, and whether it goes on.
pub fn table(data: &[u8]) -> Option<(Table, bool)> {
    let source = String::from_utf8_lossy(page(data));
    let (before, mut html) = split(&source);
    let find = |html: &str, tag: &[u8]| {
        let mut places = html.as_bytes().windows(tag.len());
        places.rposition(|place| place[0] == b'<' && place.eq_ignore_ascii_case(tag))
    };
    // The copied part of a spreadsheet begins within its table.
    let is_inside = find(before, b"<table") > find(before, b"</table");
    // Most pages have none.
    if !is_inside && find(html, b"<table").is_none() {
        return None;
    }
    let bold_classes = bold_classes(before);
    let mut parser = TableParser {
        depth: usize::from(is_inside),
        ..Default::default()
    };
    while !html.is_empty() && parser.characters < MAX_LENGTH {
        let (text, rest) = html.split_at(html.find('<').unwrap_or(html.len()));
        parser.text(text)?;
        html = rest;
        if html.is_empty() {
            break;
        }
        if html.starts_with("<!--") {
            html = html.find("-->").map_or("", |end| &html[end + 3..]);
            continue;
        }
        let end = tag_end(html);
        let tag = html[1..end].trim_end_matches('/').trim();
        html = html.get(end + 1..).unwrap_or("");
        let name = tag.split(char::is_whitespace).next().unwrap_or("");
        let name = name.to_ascii_lowercase();
        if let Some(name) = name.strip_prefix('/') {
            parser.close(name);
        } else if matches!(
            name.as_str(),
            "style" | "script" | "head" | "title" | "template"
        ) {
            html = skip_past(html, &name);
        } else {
            parser.open(&name, tag, &bold_classes)?;
        }
    }
    let goes_on = parser.characters >= MAX_LENGTH && !parser.is_over;
    Some((parser.finish()?, goes_on))
}

/// Addresses of the icons that a page names. First those that are at least `length` pixels long,
/// beginning with the smallest, then the others, beginning with the largest.
pub fn icons(page: &str, length: u32) -> Vec<String> {
    let mut icons = Vec::new();
    let mut html = page;
    while let Some(start) = html.find('<') {
        html = &html[start..];
        if html.starts_with("<!--") {
            html = html.find("-->").map_or("", |end| &html[end + 3..]);
            continue;
        }
        let end = tag_end(html);
        let tag = html[1..end].trim_end_matches('/').trim();
        html = html.get(end + 1..).unwrap_or("");
        let name = tag.split(char::is_whitespace).next().unwrap_or("");
        match name.to_ascii_lowercase().as_str() {
            "body" => break,
            name @ ("script" | "style" | "noscript") => html = skip_past(html, name),
            "link" => icons.extend(icon(tag)),
            _ => {}
        }
    }
    icons.sort_by_key(|(size, _)| {
        if *size >= length {
            (false, *size)
        } else {
            (true, u32::MAX - size)
        }
    });
    icons.into_iter().map(|(_, address)| address).collect()
}

/// Size and address of the icon that a `link` names, if it is one that Windows can read.
fn icon(tag: &str) -> Option<(u32, String)> {
    let relation = attribute(tag, "rel")?.to_ascii_lowercase();
    let mut relations = relation.split_whitespace();
    // An icon for phones is large, others are small unless they tell.
    let usual = relations.find_map(|name| match name {
        "icon" => Some(32),
        "apple-touch-icon" | "apple-touch-icon-precomposed" => Some(180),
        _ => None,
    })?;
    let address = unescape(attribute(tag, "href")?.trim());
    let path = address.split(['?', '#']).next()?.to_ascii_lowercase();
    let kind = attribute(tag, "type").unwrap_or("");
    if path.is_empty()
        || path.starts_with("data:")
        || path.ends_with(".svg")
        || kind.contains("svg")
    {
        return None;
    }
    let sizes = attribute(tag, "sizes").unwrap_or("").split_whitespace();
    let sizes = sizes.filter_map(|size| size.split(['x', 'X']).next()?.parse().ok());
    Some((sizes.max().unwrap_or(usual), address))
}

/// Spreadsheets describe the looks of cells in front of them.
fn bold_classes(styles: &str) -> Vec<&str> {
    let rules = styles.split('}').filter_map(|rule| rule.split_once('{'));
    let bold = rules.filter(|(_, style)| is_bold(&style.to_ascii_lowercase()) == Some(true));
    let names = bold.flat_map(|(names, _)| names.split(','));
    names
        .filter_map(|name| name.trim().rsplit('.').next())
        .filter(|name| !name.is_empty())
        .collect()
}

/// Whether a style makes text bold, if it says something about that.
fn is_bold(style: &str) -> Option<bool> {
    let weight = declaration(style, "font-weight")?;
    let number = weight.parse::<u32>();
    Some(matches!(weight, "bold" | "bolder") || number.is_ok_and(|weight| weight >= 600))
}

#[derive(Default)]
struct TableParser {
    rows: Vec<Vec<Cell>>,
    /// The cell that is being read, whether something in it is not bold, and whether a space
    /// follows if there is more text.
    cell: Option<Cell>,
    is_plain: bool,
    space: bool,
    /// Tables around the current place, and whether one has ended.
    depth: usize,
    is_over: bool,
    /// The row is not shown.
    is_hidden: bool,
    /// The cell is the title of the table.
    is_caption: bool,
    /// The first row with cells, and whether it has only headings.
    first: Option<usize>,
    has_head: bool,
    /// Names of the elements that make their text bold.
    bold: Vec<String>,
    characters: usize,
}

impl TableParser {
    /// `None` if there is something outside of the table.
    fn text(&mut self, raw: &str) -> Option<()> {
        if self.is_hidden {
            return Some(());
        }
        let text = unescape(raw);
        let is_space = |letter: char| letter.is_whitespace();
        let Some(cell) = &mut self.cell else {
            return text.chars().all(is_space).then_some(());
        };
        self.space |= text.starts_with(is_space);
        for word in text.split(is_space).filter(|word| !word.is_empty()) {
            if self.space && !cell.text.is_empty() && !cell.text.ends_with('\n') {
                cell.text.push(' ');
                self.characters += 1;
            }
            self.characters += word.chars().count();
            cell.text.push_str(word);
            self.is_plain |= self.bold.is_empty() && !cell.is_bold;
            self.space = true;
        }
        self.space = text.ends_with(is_space) || (text.is_empty() && self.space);
        (cell.text.len() <= 4 * LONGEST_CELL || cell.text.chars().count() <= LONGEST_CELL)
            .then_some(())
    }

    fn open(&mut self, name: &str, tag: &str, bold_classes: &[&str]) -> Option<()> {
        match name {
            "table" => {
                if self.is_over {
                    return None;
                }
                self.depth += 1;
            }
            "tr" if self.depth == 1 => {
                self.end_cell();
                let style = attribute(tag, "style").unwrap_or("").to_ascii_lowercase();
                self.is_hidden = declaration(&style, "display") == Some("none");
                // Merged cells count rows without cells too.
                self.rows.push(Vec::new());
            }
            // Shown as a row above the others.
            "caption" if self.depth == 1 => {
                self.end_cell();
                self.rows.push(Vec::new());
                self.first.get_or_insert(self.rows.len() - 1);
                self.is_caption = true;
                self.start_cell(Cell {
                    is_bold: true,
                    span: (usize::MAX, 1),
                    ..Cell::default()
                });
            }
            "td" | "th" if self.depth == 1 => {
                self.end_cell();
                if self.is_hidden {
                    return Some(());
                }
                let is_head = name == "th";
                if self.rows.is_empty() {
                    self.rows.push(Vec::new());
                }
                let row = self.rows.len() - 1;
                let is_first = self.first.is_none();
                if *self.first.get_or_insert(row) == row {
                    self.has_head = is_head && (is_first || self.has_head);
                }
                let style = attribute(tag, "style").unwrap_or("").to_ascii_lowercase();
                let mut classes = attribute(tag, "class").unwrap_or("").split_whitespace();
                let has_bold_class = classes.any(|class| bold_classes.contains(&class));
                let span = |name| attribute(tag, name)?.trim().parse().ok();
                self.start_cell(Cell {
                    is_bold: is_bold(&style).unwrap_or(is_head || has_bold_class),
                    span: (span("colspan").unwrap_or(1), span("rowspan").unwrap_or(1)),
                    ..Cell::default()
                });
            }
            "br" => self.start_line(),
            _ if is_block(name) => self.start_line(),
            "b" | "strong" => self.bold.push(name.to_owned()),
            _ => {
                let style = attribute(tag, "style").unwrap_or("").to_ascii_lowercase();
                if is_bold(&style) == Some(true) {
                    self.bold.push(name.to_owned());
                }
            }
        }
        // Cells of a table within a cell.
        self.space |= matches!(name, "td" | "th");
        Some(())
    }

    fn close(&mut self, name: &str) {
        match name {
            "table" => {
                self.depth = self.depth.saturating_sub(1);
                if self.depth == 0 {
                    self.end_cell();
                    (self.is_over, self.is_hidden) = (true, false);
                }
            }
            "td" | "th" | "tr" | "caption" if self.depth == 1 => {
                self.end_cell();
                self.is_hidden &= name != "tr";
            }
            _ if is_block(name) => self.start_line(),
            _ => {
                if let Some(at) = self.bold.iter().rposition(|open| open == name) {
                    self.bold.truncate(at);
                }
            }
        }
    }

    fn start_line(&mut self) {
        self.space = false;
        if let Some(cell) = &mut self.cell
            && !cell.text.is_empty()
            && !cell.text.ends_with('\n')
        {
            cell.text.push('\n');
        }
    }

    fn start_cell(&mut self, cell: Cell) {
        self.cell = Some(cell);
        (self.is_plain, self.space) = (false, false);
        self.bold.clear();
    }

    fn end_cell(&mut self) {
        let is_caption = std::mem::take(&mut self.is_caption);
        if let (Some(mut cell), Some(row)) = (self.cell.take(), self.rows.last_mut()) {
            cell.text.truncate(cell.text.trim_end().len());
            cell.is_bold |= !self.is_plain && !cell.text.is_empty();
            if is_caption && cell.text.is_empty() {
                return;
            }
            row.push(cell);
            // Empty ones take time as well.
            self.characters += 1;
        }
    }

    fn finish(mut self) -> Option<Table> {
        self.end_cell();
        Table::from_cells(self.rows, self.has_head)
    }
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
    /// The address of the page.
    page: String,
    /// All that there were until now, also those that are not shown.
    pictures: usize,
    units: usize,
    characters: usize,
    stack: Vec<Element>,
    /// A space that is only written if more text follows on the line.
    space: bool,
    preformatted: usize,
    /// The sign in front of a list item, and the line ends behind it, as long as nothing else follows.
    /// They are not in the text yet, because a picture would leave the sign alone.
    sign: String,
    /// The sign of an item that begins with a picture. It waits for words.
    late_sign: Option<String>,
    /// Nothing but a picture was on this line yet.
    follows_picture: bool,
}

impl Parser {
    fn run(mut self, mut html: &str) -> Document {
        while !html.is_empty() && self.characters < MAX_LENGTH {
            let Some(start) = html.find('<') else {
                self.text(beginning(html));
                break;
            };
            self.text(beginning(&html[..start]));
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
                "style" | "script" | "noscript" | "head" | "title" | "template"
            ) {
                html = skip_past(html, &name);
                continue;
            }
            self.open(&name, tag);
        }
        self.place_sign();
        let length = self.document.text.trim_end().len();
        self.document.text.truncate(length);
        // They are told apart by their number, so those that are not shown count as well.
        let is_picture = |tag: &&[u8]| tag.eq_ignore_ascii_case(b"<img");
        let rest = html.as_bytes().windows(4).filter(is_picture).count();
        for figure in &mut self.document.figures {
            figure.place = figure.place.min(length);
            figure.number.1 = self.pictures + rest;
        }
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
            "img" => return self.picture(tag),
            "hr" | "meta" | "link" | "input" | "col" | "wbr" | "source" => return,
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
        emphasis.bold = is_bold(&style).unwrap_or(emphasis.bold);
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
            self.place_sign();
            self.sign = "    ".repeat(depth.saturating_sub(1)) + &marker;
            self.characters += self.sign.chars().count();
            self.late_sign = None;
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
            match element.name.as_str() {
                "pre" => self.preformatted -= 1,
                "li" => {
                    self.place_sign();
                    self.late_sign = None;
                }
                _ => {}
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

    fn picture(&mut self, tag: &str) {
        self.pictures += 1;
        match Named::read(tag, &self.page) {
            Named::Figure(figure) if self.document.figures.len() < figures::MOST => {
                if !self.sign.is_empty() {
                    let sign = std::mem::take(&mut self.sign);
                    self.late_sign = Some(sign.trim_end_matches('\n').to_owned());
                }
                self.start_line();
                self.document.figures.push(Figure {
                    place: self.document.text.len(),
                    number: (self.pictures - 1, 0),
                    ..figure
                });
                self.follows_picture = true;
            }
            Named::Words(words) => self.put(&words),
            Named::Figure(_) | Named::Nothing => {}
        }
    }

    /// The end of all that there is until now.
    fn ending(&self) -> &str {
        match self.sign.as_str() {
            "" => &self.document.text,
            sign => sign,
        }
    }

    fn at_line_start(&self) -> bool {
        self.ending().is_empty() || self.ending().ends_with('\n')
    }

    fn end_line(&mut self) {
        if self.sign.is_empty() {
            self.write("\n", Emphasis::default());
        } else {
            self.sign.push('\n');
            self.characters += 1;
        }
    }

    fn place_sign(&mut self) {
        self.units += self.sign.encode_utf16().count();
        self.document.text.push_str(&self.sign);
        self.sign.clear();
    }

    fn start_line(&mut self) {
        (self.space, self.follows_picture) = (false, false);
        if !self.at_line_start() {
            self.end_line();
        }
    }

    fn line_break(&mut self) {
        self.space = false;
        // A picture has its line for itself, so that is already over.
        let is_over = std::mem::take(&mut self.follows_picture);
        if !is_over {
            self.paragraph_gap();
        }
    }

    fn paragraph_gap(&mut self) {
        if !self.ending().is_empty() && !self.ending().ends_with("\n\n") {
            self.end_line();
        }
    }

    fn text(&mut self, raw: &str) {
        self.put(&unescape(raw));
    }

    fn put(&mut self, text: &str) {
        if self.preformatted > 0 {
            return self.put_as_it_is(&text.replace('\r', ""));
        }
        let emphasis = self.emphasis();
        let collapsible = |c: char| matches!(c, ' ' | '\t' | '\n' | '\r');
        self.space |= text.starts_with(collapsible);
        let mut text = text;
        if self.follows_picture {
            // The space between a picture and the words behind it would indent their line.
            text = text.trim_start_matches(|c| collapsible(c) || c == '\u{a0}');
            self.follows_picture = text.is_empty();
        }
        if !text.trim_matches(collapsible).is_empty()
            && let Some(sign) = self.late_sign.take()
        {
            self.write(&sign, Emphasis::default());
            self.space = false;
        }
        for word in text.split(collapsible).filter(|word| !word.is_empty()) {
            if self.space && !self.at_line_start() {
                self.place_sign();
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

    fn put_as_it_is(&mut self, mut text: &str) {
        if text.is_empty() {
            return;
        }
        if std::mem::take(&mut self.follows_picture) {
            // The line of the picture is already over.
            text = text.strip_prefix('\n').unwrap_or(text);
        }
        let emphasis = self.emphasis();
        if !text.trim().is_empty()
            && let Some(sign) = self.late_sign.take()
        {
            let words = text.trim_start_matches('\n');
            self.write(&text[..text.len() - words.len()], emphasis);
            self.write(&sign, Emphasis::default());
            text = words;
        }
        self.write(text, emphasis);
    }

    fn write(&mut self, text: &str, emphasis: Emphasis) {
        let length = text.encode_utf16().count();
        if length == 0 {
            return;
        }
        self.place_sign();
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

/// As much of a text as can be shown. A long one without tags would be copied several times.
fn beginning(text: &str) -> &str {
    // Spaces and entities become fewer characters.
    let mut end = text.len().min(16 * MAX_LENGTH);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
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
            | "figure"
            | "figcaption"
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
pub fn tag_end(html: &str) -> usize {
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

/// What follows the closing tag of the element with this name.
fn skip_past<'a>(html: &'a str, name: &str) -> &'a str {
    let is_name = |at: usize| {
        let found = html.as_bytes().get(at..at + name.len());
        found.is_some_and(|found| found.eq_ignore_ascii_case(name.as_bytes()))
    };
    let mut tags = html.match_indices("</").map(|(at, _)| at + 2);
    let Some(start) = tags.find(|at| is_name(*at)) else {
        return "";
    };
    let end = html[start..].find('>');
    end.map_or("", |end| &html[start + end + 1..])
}

/// Names and values of all attributes. Tags of pictures can be so long that they should be read only
/// once.
pub fn attributes(tag: &str) -> Vec<(&str, &str)> {
    let is_space = |sign: char| sign.is_whitespace() || sign == '/';
    let mut attributes = Vec::new();
    let mut rest = tag.find(is_space).map_or("", |end| &tag[end..]);
    loop {
        rest = rest.trim_start_matches(is_space);
        if rest.is_empty() {
            return attributes;
        }
        let end = rest.find(|sign: char| sign.is_whitespace() || sign == '=');
        let (name, after) = rest.split_at(end.unwrap_or(rest.len()));
        let mut value = "";
        rest = after;
        if let Some(after) = after.trim_start().strip_prefix('=') {
            let after = after.trim_start();
            (value, rest) = match after.chars().next() {
                Some(quote @ ('"' | '\'')) => {
                    let inner = &after[1..];
                    inner.split_once(quote).unwrap_or((inner, ""))
                }
                _ => after.split_at(after.find(char::is_whitespace).unwrap_or(after.len())),
            };
        }
        attributes.push((name, value));
    }
}

fn attribute<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let mut from = 0;
    loop {
        // Tables have many cells, so nothing is copied for this.
        let mut places = tag.as_bytes()[from..].windows(name.len());
        let start = from + places.position(|place| place.eq_ignore_ascii_case(name.as_bytes()))?;
        from = start + name.len();
        let separated =
            tag[..start].ends_with(|c: char| c.is_whitespace() || c == '"' || c == '\'');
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

pub fn declaration<'a>(style: &'a str, name: &str) -> Option<&'a str> {
    style.split(';').find_map(|part| {
        let (key, value) = part.split_once(':')?;
        (key.trim() == name).then(|| value.trim())
    })
}

pub fn unescape(text: &str) -> String {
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
    fn a_page_begins_right_behind_the_header() {
        for (data, expected) in [
            ("Version:0.9\r\nStartHTML:0001\r\n\r\n<b>c</b>", "<b>c</b>"),
            (
                "Version:0.9\nStartHTML:0027\nhello <b>c</b>",
                "hello <b>c</b>",
            ),
            // These numbers are wrong.
            (
                "Version:0.9\nStartHTML:0012\nEndHTML:0050\n<b>c</b>",
                "<b>c</b>",
            ),
            (
                "Version:0.9\nStartHTML:-1\nSourceURL:https://a.b\n<b>c</b>",
                "<b>c</b>",
            ),
            ("Version:0.9\nStartHTML:9999\n<b>c</b>", "<b>c</b>"),
            // Not every program writes the header like others.
            ("\u{feff}Version:0.9\nSourceApp:Foo\n<b>c</b>", "<b>c</b>"),
            ("version:0.9 starthtml:12 <b>c</b>", "<b>c</b>"),
            (
                "Version:0.9\nStartHTML:0027\nSourceApp:Foo\n<b>c</b>",
                "<b>c</b>",
            ),
            (
                "Version:1\nStartHTML:34\nEndHTML:42\nX-App: Foo\n<b>c</b>",
                "<b>c</b>",
            ),
            // These are right, however unusual.
            (
                "Version:1\nStartHTML:34\nEndHTML:53\nTime:10:30\n<b>c</b>",
                "Time:10:30\n<b>c</b>",
            ),
            (
                "Version:1\nStartHTML:34\nEndHTML:44\na <b>c</b>\0",
                "a <b>c</b>\0",
            ),
            (
                "Version:1\nSourceURL:https://a<i>b</i>\n<b>c</b>",
                "<i>b</i>\n<b>c</b>",
            ),
            (
                "Version:1\nStartHTML:44\nSourceURL:about:blank<i>b</i>\n<b>c</b>",
                "<i>b</i>\n<b>c</b>",
            ),
            (
                "Version:0.9\nStartHTML:0000\nStartFragment:0046\na <b>c</b>",
                "a <b>c</b>",
            ),
            (
                "Version:0.9\nStartHTML:-1\nStartFragment:0044\na <b>c</b>",
                "a <b>c</b>",
            ),
            ("Version:0.9\rStartHTML:0027\ra <b>c</b>", "a <b>c</b>"),
            (
                "Version:0.9\nStartHTML:0027\nOf html: <b>c</b>",
                "Of html: <b>c</b>",
            ),
            (
                "Version:0.9\nStartHTML:0027\nhttps://a <b>c</b>",
                "https://a <b>c</b>",
            ),
            ("Version:0.9\nStartHTML:0027\n\u{feff}<b>c</b>", "<b>c</b>"),
            (
                "Version:0.9\nSourceURL:data:,<i>d</i>\n<b>c</b>",
                "<b>c</b>",
            ),
            (
                "Version:1\nStartHTML:23\nVersion:2 <b>c</b>",
                "Version:2 <b>c</b>",
            ),
            (
                "Version:1\nStartHTML:44\nSourceURL:about:blank<i>b</i>",
                "<i>b</i>",
            ),
            (
                "Version:1\nStartHTML:54\nSourceURL:https://a/?q=<i>&r=1\n<b>c</b>",
                "<b>c</b>",
            ),
            (
                "Version:1\nStartHTML:1\nStartFragment:39\na <b>c</b>",
                "a <b>c</b>",
            ),
            // Without tags, the plain text is better.
            ("Version:0.9\r\nfirst\r\nsecond", ""),
            ("", ""),
        ] {
            assert_eq!(page(data.as_bytes()), expected.as_bytes(), "{data}");
        }
        let text = parse(b"Version:0.9\nStartHTML:0027\nhello <b>c</b>").text;
        assert_eq!(text, "hello c");
        let long = format!("<pre>{}</pre>", "文".repeat(1 << 20));
        assert!(parse(long.as_bytes()).text.chars().count() >= MAX_LENGTH);
    }

    #[test]
    fn what_is_in_styles_and_scripts_is_no_text() {
        let html = "<STYLE>p > a {}</Style >一<script>'</p>' + a</b; 你</SCRIPT\n>二<style>rest";
        assert_eq!(parse(html.as_bytes()).text, "一二");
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
    fn pictures_keep_their_place_in_the_text() {
        let html = "Version:0.9\r\nStartHTML:00\r\nSourceURL:https://a.example/b\r\n<html><body>\
            <img src=https://a.example/no><!--StartFragment--><p>one <img src=https://a.example/1>&nbsp;two\
            </p><!-- <img src=https://a.example/no> --><noscript><img src=https://a.example/no>\
            </noscript><img width=1 src=https://a.example/no><figure><img src=https://a.example/2>\
            <figcaption>three <img alt=🎉 src=https://a.example/no></figcaption></figure>four\
            <img src=https://a.example/3> <!--EndFragment--></body></html>";
        let document = parse(html.as_bytes());
        assert_eq!(document.text, "one\ntwo\n\nthree 🎉\nfour");
        let figures = document.figures.iter().map(|figure| {
            let figures::Source::Web { address, page } = &figure.source else {
                panic!("{figure:?}");
            };
            assert_eq!(page, "https://a.example/b");
            let (before, after) = document.text.split_at(figure.place);
            let name = address.rsplit('/').next().unwrap();
            (
                name,
                before.lines().last(),
                after.lines().next(),
                figure.number,
            )
        });
        let expected = [
            ("1", Some("one"), Some("two"), (0, 5)),
            ("2", Some(""), Some("three 🎉"), (2, 5)),
            ("3", Some("four"), None, (4, 5)),
        ];
        assert_eq!(figures.collect::<Vec<_>>(), expected);
        // Only the space beside a picture is dropped, not that in front of a paragraph.
        for (html, expected) in [
            (
                "<p><img src=//a.example/1></p><p>&nbsp;&nbsp;a</p>",
                "\u{a0}\u{a0}a",
            ),
            ("<img src=//a.example/1> <b>&nbsp;a</b>", "a"),
            ("<i>a<img src=//a.example/1><br>&nbsp;b", "a\n\u{a0}b"),
            ("<i>a<img src=//a.example/1><br><br>b", "a\n\nb"),
        ] {
            assert_eq!(parse(html.as_bytes()).text, expected, "{html}");
        }
        // They are counted to the end, also where the text is not shown any more.
        let long = format!(
            "<img src=//a.example/1>{}<IMG><img>",
            "长".repeat(MAX_LENGTH + 1)
        );
        assert_eq!(parse(long.as_bytes()).figures[0].number, (0, 3));
        let many = "<img src=//a.example/1>".repeat(figures::MOST + 1);
        assert_eq!(parse(many.as_bytes()).figures.len(), figures::MOST);
    }

    #[test]
    fn a_picture_does_not_leave_the_sign_of_its_list_item_alone() {
        let picture = "<img src=//a.example/1>";
        let list = format!(
            "<ol><li>one{picture}</li><li>{picture}<b>two</b></li><li><p>{picture}{picture}</p>\
            <ul><li>{picture}</li><li>three</li></ul></li></ol>end"
        );
        let document = parse(list.as_bytes());
        assert_eq!(document.text, "1. one\n2. two\n\n    •  three\n\nend");
        let places = document.figures.iter().map(|figure| figure.place);
        assert_eq!(places.collect::<Vec<_>>(), [7, 7, 14, 14, 15]);
        assert_eq!(emphasized(&document)[0].0, "two");
        for (html, expected) in [
            ("<ul><li>PIC</ul><p>text</p>", "text"),
            // The sign of an item without anything stays where it is.
            ("<ul><li></li></ul><div>PIC</div><p>text</p>", "•  \n\ntext"),
            ("<ol><li>PIC<li><p>PIC</p><p>text</p></ol>", "2. text"),
            (
                "<ul><li>PIC<pre>\n\ncode</pre>text</li></ul>",
                "\n\n•  code\ntext",
            ),
            ("<pre>PIC\none<br>two<br>three</pre>", "one\ntwo\nthree"),
            ("<pre>PIC<br>one</pre>", "one"),
        ] {
            let html = html.replace("PIC", picture);
            assert_eq!(parse(html.as_bytes()).text, expected, "{html}");
        }
        // Emphasis stays with the words that it belongs to.
        let spaces = "<p><b>&nbsp;</b></p>";
        let list = format!(
            "<ul><li>{spaces}{spaces}<p>{picture}</p><p><b>a</b></p></li><li><p>b</p></li></ul><p>c</p>"
        );
        let document = parse(list.as_bytes());
        let emphasized = emphasized(&document);
        assert_eq!(emphasized.last().unwrap().0, "a");
        let list = format!("<ul><li><a href=x>&nbsp;{picture}</a>text</li></ul>");
        let document = parse(list.as_bytes());
        assert!(
            document
                .runs
                .iter()
                .all(|(start, length, _)| start + length <= 4)
        );
    }

    #[test]
    fn attributes_are_read_as_they_are_written() {
        let read = |tag| attributes(tag);
        assert_eq!(
            read("img  a=1 B = \"x y\"c='<\"' d e=/f/ g=\"open"),
            [
                ("a", "1"),
                ("B", "x y"),
                ("c", "<\""),
                ("d", ""),
                ("e", "/f/"),
                ("g", "open")
            ]
        );
        assert_eq!(read("img = == /"), [("", "=="),]);
        assert!(read("img").is_empty() && read("").is_empty());
    }

    #[test]
    fn a_page_names_its_icons() {
        let page = r#"<!DOCTYPE html><html><head><!-- <link rel="icon" href="/no.png"> -->
            <script>"<link rel=icon href=/no.png>"</script>
            <link rel="stylesheet" href="/a.css">
            <link rel="mask-icon" href="/mask.png">
            <link rel="icon" type="image/svg+xml" href="/icon">
            <link rel="icon" href="/icon.svg?a">
            <link rel="icon" href="data:image/png;base64,AA==">
            <LINK REL='shortcut icon' HREF='/small.ico' />
            <link rel="icon" sizes="16x16 48x48" href="/48.png">
            <link rel="icon" sizes="512x512" href="/512.png?a=1&amp;b=2">
            <link href=/phone.png rel=apple-touch-icon>
            </head><body><link rel="icon" href="/no.png"></body>"#;
        let icons = icons(page, 64);
        let expected = ["/phone.png", "/512.png?a=1&b=2", "/48.png", "/small.ico"];
        assert_eq!(icons, expected);
        assert!(super::icons("<", 64).is_empty() && super::icons("<link rel=icon", 64).is_empty());
    }

    #[test]
    fn a_copied_table_keeps_its_cells() {
        let excel = "Version:1.0\r\n<html><head><style>\r\n<!--td\r\n\t{padding:0;}\r\n.xl65\r\n\t{\
            font-weight:700;}\r\n.xl66\r\n\t{color:red;}\r\n--></style></head><body>\r\n<table border=0>\
            <!--StartFragment-->\r\n <col width=72>\r\n <tr height=19>\r\n  <td class=xl65 \
            colspan=2>合计 &amp; <br>\r\n  其他</td>\r\n </tr>\r\n <tr>\r\n  <td>&nbsp;</td>\r\n  <td \
            class=xl66 align=right>1</td>\r\n </tr>\r\n <![if supportMisalignedColumns]>\r\n \
            <tr height=0 style='display:none'>\r\n  <td width=72></td>\r\n </tr>\r\n <![endif]>\r\n\
            <!--EndFragment-->\r\n</table>";
        // Its fragment begins within the table.
        let found = table(excel.replace("<table border=0>", "").as_bytes());
        assert_eq!(found, None);
        let cell = |text: &str, is_bold, columns| Cell {
            is_bold,
            span: (columns, 1),
            ..Cell::new(text)
        };
        let expected = Table::from_cells(
            vec![
                vec![cell("合计 &\n其他", true, 2)],
                vec![cell("", false, 1), cell("1", false, 1)],
            ],
            false,
        );
        assert_eq!(
            table(excel.as_bytes()),
            expected.map(|table| (table, false))
        );
        let page = "<div><table><tr><th>a<th>b</tr><tr><td><p>1</p><p>2</p><td><b>x</b> y\
            <table><tr><td>c</td><td>d</td></tr></table></table> </div>";
        let expected = Table::from_cells(
            vec![
                vec![cell("a", true, 1), cell("b", true, 1)],
                vec![cell("1\n2", false, 1), cell("x y\nc d", false, 1)],
            ],
            true,
        );
        assert_eq!(table(page.as_bytes()), expected.map(|table| (table, false)));

        // Only what is shown counts, not the spaces around it.
        let space = " ".repeat(40);
        let row = format!("\n{space}<tr>\n{space}<td>a</td>\n{space}<td>\n{space}b</td></tr>");
        let page = format!("<table>{}</table>", row.repeat(2000));
        let (whole, goes_on) = table(page.as_bytes()).unwrap();
        assert_eq!((whole.size(), goes_on), ((2000, 2), false));
        let row = format!("<tr><td>{}</td><td>b</td></tr>", "a".repeat(99));
        let page = format!("<table>{}</table>", row.repeat(2000));
        let (part, goes_on) = table(page.as_bytes()).unwrap();
        let expected = MAX_LENGTH.div_ceil(102);
        assert_eq!((part.size(), goes_on), ((expected, 2), true));
    }

    #[test]
    fn rows_without_cells_of_their_own_do_not_move_others() {
        let shown = |rows: &str| {
            let (table, _) = table(format!("<table>{rows}</table>").as_bytes()).unwrap();
            table
        };
        let cell = |text: &str, rows| Cell {
            span: (1, rows),
            ..Cell::new(text)
        };
        let expected = |rows, has_head| Table::from_cells(rows, has_head).unwrap();
        assert_eq!(
            shown(
                "<tr></tr><tr><th rowspan=2>名称<th rowspan=2>数量</tr><tr></tr>\
                <tr><td>苹果<td>1</tr>"
            ),
            expected(
                vec![
                    ["名称", "数量"]
                        .map(|text| Cell {
                            is_bold: true,
                            ..cell(text, 1)
                        })
                        .into(),
                    vec![cell("苹果", 1), cell("1", 1)],
                ],
                true
            )
        );
        // The words of a hidden row are not shown, and it does not count for merged cells.
        assert_eq!(
            shown(
                "<tr><td rowspan=2>甲</td><td>1</td></tr> <tr style='display:none'>x<td>2\
                <table><tr><td>y</table></td></tr> <tr><td>乙</td><td>3</td></tr>"
            ),
            expected(
                vec![
                    vec![cell("甲", 1), cell("1", 1)],
                    vec![cell("乙", 1), cell("3", 1)],
                ],
                false
            )
        );
        let hidden = "<table><tr><td>a<td>b<tr style='display:none'><td>c</table>";
        assert!(table(hidden.as_bytes()).is_some());
        assert_eq!(table(format!("{hidden} d").as_bytes()), None);
    }

    #[test]
    fn the_caption_of_a_table_is_its_first_row() {
        let rows = "<tr><th>年</th><th>人数</th></tr><tr><td>2025</td><td>12</td></tr></table>";
        let shown = |caption: &str| {
            table(format!("<table>\n{caption}\n{rows}").as_bytes())
                .unwrap()
                .0
        };
        let table = shown("<caption>人口 <b>统计</b></caption>");
        assert_eq!(table.size(), (3, 2));
        assert_eq!(shown("<caption> </caption>").size(), (2, 2));
        assert_eq!(shown(""), shown("<caption></caption>"));
    }

    #[test]
    fn a_page_with_a_table_in_it_is_a_text() {
        let cells = "<table><tr><td>a</td><td>b</td></tr></table>";
        assert!(table(cells.as_bytes()).is_some());
        for page in [
            format!("<p>text</p>{cells}"),
            format!("{cells}text"),
            format!("{cells}{cells}"),
            cells.replace("b", &"long ".repeat(400)),
            "<table><tr><td>one</td></tr></table>".to_owned(),
            "<p>none</p>".to_owned(),
            "<table".to_owned(),
        ] {
            assert_eq!(table(page.as_bytes()), None, "{page}");
        }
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
