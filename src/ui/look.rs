//! Recognizes what an entry is, so that each sort of content can look like itself.

use std::path::Path;

use super::canvas::{Color, Ink};
use crate::image;
use crate::store::{Entry, Kind};

/// Lines of code that an entry shows in the list.
pub const CODE_LINES: usize = 4;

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
                    Self::Code(tidy_code(&entry.preview, CODE_LINES))
                } else {
                    Self::Text(tidy(text))
                }
            }
        }
    }
}

/// Text as shown in the list: without empty lines and indentation.
fn tidy(text: &str) -> String {
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .take(3)
        .collect();
    lines.join("\n").replace('\t', "  ")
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
fn split_link(link: &str) -> (&str, &str) {
    let link = link.trim();
    let address = link.split_once("://").map_or(link, |(_, address)| address);
    let address = address.strip_prefix("www.").unwrap_or(address);
    let end = address.find(['/', '?', '#']).unwrap_or(address.len());
    let (site, rest) = address.split_at(end);
    (site, if rest == "/" { "" } else { rest })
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
        assert_eq!(tidy("  one\r\n\r\n\t\ttwo\tthree\r\n"), "one\ntwo  three");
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
