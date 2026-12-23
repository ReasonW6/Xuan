//! Recognizes what an entry is, so that each sort of content can look like itself.

use std::path::Path;

use super::canvas::{Color, Ink};
use crate::image;
use crate::store::{Entry, Kind};

/// Lines of text that are enough to fill an entry of the list, and lines of code that one shows at
/// most.
const MOST_LINES: usize = 12;
const MOST_CODE_LINES: usize = 6;

#[derive(Clone, Debug, PartialEq)]
pub enum Look {
    Text(String),
    Code(String),
    /// A color and how it was written.
    Color(Color, String),
    /// The site and the rest of the address.
    Link(String, String),
    Image,
    /// Several files that are pictures.
    Images,
    File,
    Files,
}

/// Whether the files of an entry are all pictures.
fn has_picture_files(entry: &Entry) -> bool {
    let mut files = entry.preview.lines();
    entry.kind == Kind::Files && files.all(|file| image::is_picture(Path::new(file)))
}

/// Whether an entry was copied as files, even if one of them is a picture in the history now.
pub fn has_files(entry: &Entry) -> bool {
    entry.kind == Kind::Files || (entry.kind == Kind::Image && !entry.preview.is_empty())
}

/// Whether an entry belongs to the pictures, no matter whether it was copied as one or as a file.
pub fn is_picture(entry: &Entry) -> bool {
    entry.kind == Kind::Image || has_picture_files(entry)
}

impl Look {
    pub fn of(entry: &Entry) -> Self {
        match entry.kind {
            Kind::Image => Self::Image,
            Kind::Files if has_picture_files(entry) => {
                if entry.length == 1 {
                    Self::Image
                } else {
                    Self::Images
                }
            }
            Kind::Files if entry.length == 1 => Self::File,
            Kind::Files => Self::Files,
            Kind::Link => {
                let (site, rest) = split_link(&entry.preview);
                Self::Link(site.to_owned(), rest.to_owned())
            }
            Kind::Text => {
                let text = entry.preview.trim();
                if let Some(color) = parse_color(text) {
                    Self::Color(color, text.to_owned())
                } else if is_code(text) {
                    Self::Code(tidy_code(&entry.preview, MOST_CODE_LINES))
                } else {
                    Self::Text(tidy(text, MOST_LINES))
                }
            }
        }
    }
}

/// Text as shown in the list: without empty lines and indentation.
fn tidy(text: &str, lines: usize) -> String {
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .take(lines)
        .collect();
    lines.join("\n").replace('\t', "  ")
}

/// Where `terms`, given in lower case, are in `text`: ranges of UTF-16 units that do not touch.
pub fn find_terms(text: &str, terms: &[String]) -> Vec<(usize, usize)> {
    // Lower case can have more characters, so each one remembers where it comes from.
    let mut characters = Vec::new();
    let mut unit = 0;
    for character in text.chars() {
        let end = unit + character.len_utf16();
        characters.extend(character.to_lowercase().map(|lower| (lower, unit, end)));
        unit = end;
    }
    let mut found = Vec::new();
    for term in terms {
        let term: Vec<char> = term.chars().collect();
        if term.is_empty() {
            continue;
        }
        let is_there =
            |part: &[(char, usize, usize)]| part.iter().map(|(lower, ..)| lower).eq(term.iter());
        for part in characters.windows(term.len()).filter(|part| is_there(part)) {
            found.push((part[0].1, part[part.len() - 1].2));
        }
    }
    found.sort_unstable();
    let mut ranges: Vec<(usize, usize)> = Vec::new();
    for (start, end) in found {
        match ranges.last_mut() {
            Some(last) if start <= last.1 => last.1 = last.1.max(end),
            _ => ranges.push((start, end)),
        }
    }
    ranges
}

/// Length of the first line, in units of UTF-16, if it looks like the heading of a formatted text:
/// short, without punctuation at its end, and with more text below. `width` is the space in
/// characters.
pub fn heading_length(text: &str, width: f32) -> Option<usize> {
    let (first, rest) = text.split_once('\n')?;
    let first = first.trim_end();
    let needed: f32 = first
        .chars()
        .map(|letter| if letter.is_ascii() { 0.65 } else { 1.05 })
        .sum();
    let ends = first.ends_with(|end: char| "，。、；：！？,.;:!?…".contains(end));
    let is_heading = !first.is_empty() && !ends && needed <= width * 0.9;
    // A list of short lines has no heading.
    let has_text = rest.chars().count() > first.chars().count() + 8;
    (is_heading && has_text).then(|| first.encode_utf16().count())
}

/// Lets the last of so many `lines` go on with everything behind it, so that none is left half
/// empty while there is more to show.
pub fn fold(text: &str, lines: usize) -> String {
    let mut folded = String::new();
    for (index, line) in text.lines().enumerate() {
        if index > 0 && index < lines {
            folded.push('\n');
        } else if index > 0 && !folded.ends_with(|end| "，。、；：！？".contains(end)) {
            // Punctuation of Chinese brings its own space.
            folded.push_str(" · ");
        }
        folded.push_str(line);
    }
    folded
}

/// The part of a text around the first found word, unless its first two lines show that already.
/// `width` is how many Chinese characters fit into a line.
pub fn excerpt(text: &str, terms: &[String], width: f32) -> Option<String> {
    let whole = tidy(text, usize::MAX);
    let (first, _) = *find_terms(&whole, terms).first()?;
    let (mut unit, mut line, mut column) = (0, 0, 0.0);
    // Characters of the same line before the found word.
    let mut before = Vec::new();
    let mut start = 0;
    for (at, character) in whole.char_indices() {
        if unit >= first {
            start = at;
            break;
        }
        unit += character.len_utf16();
        before.push(at);
        column += if character.is_ascii() { 0.5 } else { 1.0 };
        if character == '\n' {
            (line, column) = (line + 1, 0.0);
            before.clear();
        } else if column > width {
            (line, column) = (line + 1, 1.0);
        }
    }
    // The end of the second line may be covered by an ellipsis.
    if line == 0 || (line == 1 && column < width * 0.7) {
        return None;
    }
    let start = before
        .get(before.len().saturating_sub(8))
        .copied()
        .unwrap_or(start);
    Some(format!("…{}", &whole[start..]))
}

/// Code keeps its indentation, but only as far as lines differ in it.
fn tidy_code(text: &str, count: usize) -> String {
    let lines: Vec<String> = text
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| line.trim_end().replace('\t', "    "))
        .collect();
    let Some((first, others)) = lines.split_first() else {
        return String::new();
    };
    let indentation = |line: &String| line.len() - line.trim_start_matches(' ').len();
    // The history stores text without the indentation of its first line.
    let least = others.iter().map(indentation).min().unwrap_or(0);
    let closes = others
        .iter()
        .any(|line| indentation(line) == least && line.trim_start().starts_with(['}', ')', ']']));
    let shared = if first.ends_with(['{', ':', '(', '[']) && !closes {
        least.saturating_sub(4)
    } else {
        least
    };
    let lines: Vec<&str> = lines
        .iter()
        .take(count + 1)
        .map(|line| &line[shared.min(indentation(line))..])
        .collect();
    lines.join("\n")
}

/// The site and what follows it, without the scheme.
pub fn split_link(link: &str) -> (&str, &str) {
    let link = link.trim();
    let address = link.split_once("://").map_or(link, |(_, address)| address);
    let address = address.strip_prefix("www.").unwrap_or(address);
    let end = address.find(['/', '?', '#']).unwrap_or(address.len());
    let (site, rest) = address.split_at(end);
    (site, if rest == "/" { "" } else { rest })
}

/// What follows a site without its middle parts, if all of it does not fit. The end says more about
/// a page than the folders before it.
pub fn shorten_link(rest: &str, mut fits: impl FnMut(&str) -> bool) -> String {
    if fits(rest) {
        return rest.to_owned();
    }
    let inner = rest.strip_suffix('/').unwrap_or(rest);
    let mut short = None;
    for (at, _) in inner.match_indices('/').skip(1) {
        // Fonts for Chinese have the ellipsis in the middle of the line.
        let text = format!("/...{}", &rest[at..]);
        let done = fits(&text);
        short = Some(text);
        if done {
            break;
        }
    }
    short.unwrap_or_else(|| rest.to_owned())
}

/// Understands `#rgb`, `#rrggbb`, `#rrggbbaa` and `rgb(…)`.
pub fn parse_color(text: &str) -> Option<Color> {
    if let Some(digits) = text.strip_prefix('#') {
        if !digits.chars().all(|digit| digit.is_ascii_hexdigit()) {
            return None;
        }
        let value = u32::from_str_radix(digits, 16).ok()?;
        return match digits.len() {
            3 => {
                let [r, g, b] = [value >> 8, value >> 4 & 15, value & 15].map(|digit| digit * 17);
                Some(Color::hex(r << 16 | g << 8 | b))
            }
            6 => Some(Color::hex(value)),
            8 => Some(Color::hex(value >> 8)),
            _ => None,
        };
    }
    let lower = text.to_ascii_lowercase();
    let inner = lower
        .strip_prefix("rgba(")
        .or_else(|| lower.strip_prefix("rgb("))?
        .strip_suffix(')')?;
    let parts: Vec<u32> = inner
        .split([',', ' ', '/'])
        .filter(|part| !part.is_empty())
        .take(3)
        .map_while(|part| part.parse().ok().filter(|value| *value < 256))
        .collect();
    match parts[..] {
        [r, g, b] => Some(Color::hex(r << 16 | g << 8 | b)),
        _ => None,
    }
}

const KEYWORDS: [&str; 74] = [
    "abstract",
    "as",
    "async",
    "await",
    "bool",
    "boolean",
    "break",
    "case",
    "catch",
    "class",
    "const",
    "continue",
    "def",
    "default",
    "do",
    "elif",
    "else",
    "end",
    "enum",
    "export",
    "extends",
    "false",
    "finally",
    "fn",
    "for",
    "foreach",
    "from",
    "func",
    "function",
    "if",
    "impl",
    "import",
    "in",
    "int",
    "interface",
    "is",
    "lambda",
    "let",
    "loop",
    "match",
    "mod",
    "mut",
    "namespace",
    "new",
    "nil",
    "None",
    "null",
    "package",
    "private",
    "protected",
    "pub",
    "public",
    "raise",
    "return",
    "self",
    "static",
    "string",
    "struct",
    "super",
    "switch",
    "this",
    "throw",
    "true",
    "True",
    "False",
    "try",
    "type",
    "use",
    "using",
    "var",
    "void",
    "while",
    "with",
    "yield",
];

/// Programs that people copy commands for.
const COMMANDS: [&str; 28] = [
    "adb", "apt", "brew", "bun", "cargo", "cd", "choco", "cmake", "conda", "curl", "docker",
    "dotnet", "ffmpeg", "git", "kubectl", "mkdir", "mvn", "node", "npm", "npx", "pip", "pnpm",
    "python", "rustup", "ssh", "sudo", "winget", "yarn",
];

/// Whether `text` is source code or a command. Prose is the safer guess.
pub fn is_code(text: &str) -> bool {
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .take(12)
        .collect();
    let Some(first) = lines.first() else {
        return false;
    };
    let mut words = first.split_whitespace();
    let command = words.next().unwrap_or("").trim_start_matches("./");
    let looks_technical = |word: &str| {
        word.contains(['-', '/', '.', '\\', '@', '=', ':'])
            || ["install", "run", "add", "build", "init", "test", "status"].contains(&word)
            || ["push", "pull", "clone", "start", "update", "commit"].contains(&word)
    };
    if COMMANDS.contains(&command) && words.any(looks_technical) {
        return true;
    }
    let score: i32 = lines.iter().map(|line| code_score(line)).sum();
    score
        >= if lines.len() == 1 {
            4
        } else {
            lines.len() as i32
        }
}

fn code_score(line: &str) -> i32 {
    let first = line
        .split(|letter: char| !letter.is_alphanumeric() && letter != '_')
        .next()
        .unwrap_or("");
    let mut score = 0;
    if KEYWORDS.contains(&first) && line.contains(['(', '{', '=', ';', ':', '<', '"', '\'']) {
        score += 2;
    }
    if line.ends_with(['{', '}', ';']) || line.ends_with("):") || line.ends_with("=>") {
        score += 2;
    }
    if line.starts_with("//") || line.starts_with("#include") || line.starts_with("</") {
        score += 2;
    }
    if line.starts_with('<') && line.ends_with('>') {
        score += 2;
    }
    let operators = [
        "()", " = ", "->", "=>", "::", "==", "!=", "&&", "||", "\": ",
    ];
    if operators.iter().any(|operator| line.contains(operator)) {
        score += 1;
    }
    // Sentences do not end like this in code.
    if line.ends_with(['。', '，', '？', '！', '：', '.']) {
        score -= 2;
    }
    score
}

/// Finds the words of `code` that get a color: start and length in UTF-16 units.
pub fn highlight(code: &str) -> Vec<(usize, usize, Ink)> {
    let letters: Vec<char> = code.chars().collect();
    let mut result = Vec::new();
    let (mut at, mut unit) = (0, 0);
    let is_word = |letter: char| letter.is_alphanumeric() || letter == '_';
    while at < letters.len() {
        let letter = letters[at];
        let rest = &letters[at..];
        let until = |stop: &dyn Fn(char) -> bool| {
            rest.iter()
                .position(|other| stop(*other))
                .unwrap_or(rest.len())
        };
        let line_start = at == 0 || letters[at - 1] == '\n' || letters[at - 1] == ' ';
        let (length, ink) = match letter {
            '/' if rest.get(1) == Some(&'/')
                && at.checked_sub(1).map(|at| letters[at]) != Some(':') =>
            {
                (until(&|other| other == '\n'), Some(Ink::Comment))
            }
            '#' if line_start && rest.get(1) == Some(&' ') => {
                (until(&|other| other == '\n'), Some(Ink::Comment))
            }
            '"' | '\'' | '`' => {
                let mut end = 1;
                while end < rest.len() && rest[end] != letter && rest[end] != '\n' {
                    end += if rest[end] == '\\' { 2 } else { 1 };
                }
                // A quote without its partner is an apostrophe or a lifetime.
                if rest.get(end) == Some(&letter) {
                    (end + 1, Some(Ink::String))
                } else {
                    (1, None)
                }
            }
            '0'..='9' => (
                until(&|other| !is_word(other) && other != '.'),
                Some(Ink::Number),
            ),
            _ if is_word(letter) => {
                let length = until(&|other| !is_word(other));
                let word: String = rest[..length].iter().collect();
                let keyword = KEYWORDS.contains(&word.as_str());
                (length, keyword.then_some(Ink::Keyword))
            }
            _ => (1, None),
        };
        let length = length.min(rest.len());
        let units = rest[..length].iter().map(|letter| letter.len_utf16()).sum();
        if let Some(ink) = ink {
            result.push((unit, units, ink));
        }
        at += length;
        unit += units;
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn terms(words: &str) -> Vec<String> {
        words.split_whitespace().map(str::to_owned).collect()
    }

    #[test]
    fn only_a_short_first_line_above_more_text_is_a_heading() {
        let text = "发布前检查清单\n每次发布前逐项确认，不要跳过：更新版本号";
        assert_eq!(heading_length(text, 24.0), Some(7));
        assert_eq!(heading_length(text, 7.0), None);
        assert_eq!(
            heading_length("好的，明天见。\n记得把上次的原型带过来，再看看", 24.0),
            None
        );
        assert_eq!(heading_length("苹果\n香蕉\n橙子", 24.0), None);
        assert_eq!(heading_length("发布前检查清单", 24.0), None);
    }

    #[test]
    fn the_last_visible_line_goes_on_with_the_rest() {
        assert_eq!(fold("a\nb\nc", 2), "a\nb · c");
        assert_eq!(fold("a\nb：\nc\nd", 2), "a\nb：c · d");
        assert_eq!(fold("a\nb\nc", 3), "a\nb\nc");
        assert_eq!(fold("a", 2), "a");
    }

    #[test]
    fn long_links_keep_their_ends() {
        let short = |rest, most| shorten_link(rest, |text| text.chars().count() <= most);
        assert_eq!(short("/a/b", 4), "/a/b");
        assert_eq!(short("/apps/design/style/mica", 16), "/.../style/mica");
        assert_eq!(short("/apps/design/style/mica/", 11), "/.../mica/");
        // The end of what is still too long is cut off later.
        assert_eq!(
            short("/apps/a-very-long-title", 9),
            "/.../a-very-long-title"
        );
        assert_eq!(short("/a-very-long-title", 9), "/a-very-long-title");
        assert_eq!(short("?q=something-long", 9), "?q=something-long");
    }

    #[test]
    fn words_are_found_in_any_case() {
        assert_eq!(find_terms("Win+V 和 WIN", &terms("win")), [(0, 3), (8, 11)]);
        assert_eq!(find_terms("😀周四下午", &terms("周四 四下")), [(2, 5)]);
        assert_eq!(find_terms("İstanbul", &terms("stan")), [(1, 5)]);
        assert_eq!(find_terms("abc", &terms("abcd x")), []);
        assert_eq!(find_terms("abc", &[]), []);
    }

    #[test]
    fn texts_begin_near_a_word_that_would_not_be_seen() {
        let text = "第一行\n第二行\n第三行里有要找的词，还有别的";
        assert_eq!(excerpt(text, &terms("第二"), 20.0), None);
        let part = excerpt(text, &terms("要找"), 20.0);
        assert_eq!(part.as_deref(), Some("…第三行里有要找的词，还有别的"));
        let long = format!("{}词 end", "一二三四五六七八九十".repeat(6));
        assert_eq!(
            excerpt(&long, &terms("词"), 24.0).as_deref(),
            Some("…三四五六七八九十词 end")
        );
        assert_eq!(excerpt(&long, &terms("一"), 24.0), None);
        assert_eq!(excerpt(&long, &terms("nothing"), 24.0), None);
    }

    #[test]
    fn picture_files_look_like_pictures() {
        let look = |files: &str| {
            Look::of(&Entry {
                id: 1,
                kind: Kind::Files,
                time: 0,
                source: None,
                favorite: false,
                length: files.lines().count(),
                width: 0,
                height: 0,
                rich: false,
                preview: files.to_owned(),
                groups: Vec::new(),
            })
        };
        assert_eq!(look("C:\\a.png"), Look::Image);
        assert_eq!(look("C:\\a.png\nC:\\b.JPG"), Look::Images);
        assert_eq!(look("C:\\a.png\nC:\\b.txt"), Look::Files);
        assert_eq!(look("C:\\a.txt"), Look::File);
    }

    #[test]
    fn text_is_shown_without_gaps() {
        assert_eq!(
            tidy("  one\r\n\r\n\t\ttwo\tthree\r\n", 3),
            "one\ntwo  three"
        );
    }

    #[test]
    fn code_keeps_its_shape() {
        assert_eq!(
            tidy_code("fn a() {\r\n\r\n\t\tb;\r\n\t}", 4),
            "fn a() {\n    b;\n}"
        );
        assert_eq!(tidy_code("if a {\n    b\n}", 4), "if a {\n    b\n}");
    }

    #[test]
    fn code_is_told_from_prose() {
        for code in [
            "fn main() {\n    println!(\"a\");\n}",
            "const x = await fetch(url);",
            "def f(x):\n    return x * 2",
            "npm run build && npm run preview",
            "git commit -m \"完成\"",
            "<div class=\"a\">\n  <p>b</p>\n</div>",
            "SELECT id FROM entry;\nSELECT 1;",
        ] {
            assert!(is_code(code), "{code}");
        }
        for text in [
            "好的，那我们周四下午三点见。",
            "python is easy to learn",
            "发布前检查清单\n更新版本号\n跑完全部测试",
            "Let me know if this works for you.",
            "地址：上海市\n电话：021-5555 0188",
            "验证码 482913，5 分钟内有效",
            "",
        ] {
            assert!(!is_code(text), "{text}");
        }
    }

    #[test]
    fn colors_are_recognized() {
        assert_eq!(parse_color("#4F6BED"), Some(Color::hex(0x4f6bed)));
        assert_eq!(parse_color("#fa0"), Some(Color::hex(0xffaa00)));
        assert_eq!(parse_color("rgb(1, 2, 3)"), Some(Color::hex(0x010203)));
        assert_eq!(parse_color("rgba(1 2 3 / 50%)"), Some(Color::hex(0x010203)));
        for text in ["#12", "#标题", "rgb(1,2)", "rgb(300,0,0)", "red"] {
            assert_eq!(parse_color(text), None, "{text}");
        }
    }

    #[test]
    fn links_are_split_after_the_site() {
        assert_eq!(
            split_link("https://www.example.com/a?b=1"),
            ("example.com", "/a?b=1")
        );
        assert_eq!(split_link("example.com/"), ("example.com", ""));
    }

    #[test]
    fn words_of_code_get_colors() {
        let runs = highlight("let 名 = \"a\"; // b 2");
        assert_eq!(
            runs,
            [
                (0, 3, Ink::Keyword),
                (8, 3, Ink::String),
                (13, 6, Ink::Comment)
            ]
        );
        assert!(highlight("https://a.b").is_empty());
    }
}
