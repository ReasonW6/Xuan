//! A text field with selection and input method support.

/// What a key did to the field.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Edit {
    /// The key means nothing to the field.
    Ignored,
    Moved,
    Changed,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Key {
    Left,
    Right,
    Home,
    End,
    Backspace,
    Delete,
    SelectAll,
}

#[derive(Clone, Debug, Default)]
pub struct Field {
    characters: Vec<char>,
    cursor: usize,
    anchor: usize,
    /// Text the input method is still working on.
    pub composition: String,
    /// First half of a character that arrives in two messages.
    surrogate: Option<u16>,
    /// Keeps line breaks and tabs.
    has_lines: bool,
}

impl Field {
    pub fn with_text(text: &str) -> Self {
        let characters: Vec<char> = text.chars().collect();
        let end = characters.len();
        Self {
            characters,
            cursor: end,
            anchor: end,
            ..Default::default()
        }
    }

    /// A field for text of several lines. All line breaks become single characters.
    pub fn with_lines(text: &str) -> Self {
        Self {
            has_lines: true,
            ..Self::with_text(&text.replace("\r\n", "\n").replace('\r', "\n"))
        }
    }

    /// Number of characters.
    pub fn length(&self) -> usize {
        self.characters.len()
    }

    /// Whether there is a space or a line break before the caret.
    pub fn follows_space(&self) -> bool {
        self.characters[..self.cursor]
            .last()
            .is_some_and(|character| character.is_whitespace())
    }

    pub fn text(&self) -> String {
        self.characters.iter().collect()
    }

    pub fn is_empty(&self) -> bool {
        self.characters.is_empty()
    }

    /// Text as displayed, including the composition.
    pub fn display(&self) -> String {
        let (before, after) = self.characters.split_at(self.cursor);
        before
            .iter()
            .copied()
            .chain(self.composition.chars())
            .chain(after.iter().copied())
            .collect()
    }

    /// Caret position in the displayed text, in UTF-16 units.
    pub fn caret_unit(&self) -> usize {
        self.units(self.cursor) + self.composition.encode_utf16().count()
    }

    /// Range of the composition in the displayed text, in UTF-16 units.
    pub fn composition_units(&self) -> (usize, usize) {
        (self.units(self.cursor), self.caret_unit())
    }

    /// Selected range in UTF-16 units.
    pub fn selection_units(&self) -> Option<(usize, usize)> {
        let (start, end) = self.selection();
        (start != end).then(|| (self.units(start), self.units(end)))
    }

    fn units(&self, characters: usize) -> usize {
        self.characters[..characters]
            .iter()
            .map(|character| character.len_utf16())
            .sum()
    }

    fn selection(&self) -> (usize, usize) {
        (self.cursor.min(self.anchor), self.cursor.max(self.anchor))
    }

    pub fn selected_text(&self) -> String {
        let (start, end) = self.selection();
        self.characters[start..end].iter().collect()
    }

    /// Whether Delete would remove something here.
    pub fn can_delete_forward(&self) -> bool {
        self.cursor < self.characters.len() || self.cursor != self.anchor
    }

    fn move_to(&mut self, cursor: usize, select: bool) -> Edit {
        let changed = self.cursor != cursor || (!select && self.anchor != cursor);
        self.cursor = cursor;
        if !select {
            self.anchor = cursor;
        }
        if changed { Edit::Moved } else { Edit::Ignored }
    }

    /// Puts the caret at a position given in UTF-16 units.
    pub fn click(&mut self, unit: usize, select: bool) {
        let mut remaining = unit;
        let cursor = self
            .characters
            .iter()
            .take_while(|character| {
                let fits = remaining >= character.len_utf16();
                remaining = remaining.saturating_sub(character.len_utf16());
                fits
            })
            .count();
        self.move_to(cursor, select);
    }

    pub fn key(&mut self, key: Key, shift: bool, control: bool) -> Edit {
        let (start, end) = self.selection();
        match key {
            Key::Left if start != end && !shift => self.move_to(start, false),
            Key::Right if start != end && !shift => self.move_to(end, false),
            Key::Left if control => self.move_to(self.word_start(), shift),
            Key::Right if control => self.move_to(self.word_end(), shift),
            Key::Left => self.move_to(self.cursor.saturating_sub(1), shift),
            Key::Right => self.move_to((self.cursor + 1).min(self.characters.len()), shift),
            Key::Home => self.move_to(0, shift),
            Key::End => self.move_to(self.characters.len(), shift),
            Key::SelectAll => {
                self.anchor = 0;
                self.cursor = self.characters.len();
                Edit::Moved
            }
            Key::Backspace | Key::Delete => {
                if start == end {
                    self.anchor = match (key, control) {
                        (Key::Backspace, true) => self.word_start(),
                        (Key::Backspace, false) => self.cursor.saturating_sub(1),
                        (_, true) => self.word_end(),
                        (_, false) => (self.cursor + 1).min(self.characters.len()),
                    };
                }
                self.delete_selection()
            }
        }
    }

    fn word_start(&self) -> usize {
        let before = &self.characters[..self.cursor];
        let end = before
            .iter()
            .rposition(|character| !character.is_whitespace())
            .map_or(0, |at| at + 1);
        before[..end]
            .iter()
            .rposition(|character| character.is_whitespace())
            .map_or(0, |at| at + 1)
    }

    fn word_end(&self) -> usize {
        let after = &self.characters[self.cursor..];
        let word = after
            .iter()
            .position(|character| character.is_whitespace())
            .unwrap_or(after.len());
        let gap = after[word..]
            .iter()
            .take_while(|character| character.is_whitespace())
            .count();
        self.cursor + word + gap
    }

    fn delete_selection(&mut self) -> Edit {
        let (start, end) = self.selection();
        self.characters.drain(start..end);
        self.move_to(start, false);
        if start == end {
            Edit::Ignored
        } else {
            Edit::Changed
        }
    }

    pub fn insert(&mut self, text: &str) -> Edit {
        let has_lines = self.has_lines;
        let text = text.replace("\r\n", "\n");
        let clean: Vec<char> = text
            .chars()
            .map(|character| match character {
                '\r' if has_lines => '\n',
                // In a single line, line breaks and tabs become spaces.
                _ if !has_lines && character.is_whitespace() => ' ',
                _ => character,
            })
            .filter(|character| {
                !character.is_control() || (has_lines && "\n\t".contains(*character))
            })
            .collect();
        if clean.is_empty() {
            return Edit::Ignored;
        }
        self.delete_selection();
        let end = self.cursor + clean.len();
        self.characters.splice(self.cursor..self.cursor, clean);
        self.move_to(end, false);
        Edit::Changed
    }

    /// Handles one `WM_CHAR` unit.
    pub fn unit(&mut self, unit: u16) -> Edit {
        let units = match (self.surrogate.take(), unit) {
            (_, 0xd800..=0xdbff) => {
                self.surrogate = Some(unit);
                return Edit::Ignored;
            }
            (Some(first), 0xdc00..=0xdfff) => vec![first, unit],
            (_, 0..=31 | 127) => return Edit::Ignored,
            _ => vec![unit],
        };
        self.insert(&String::from_utf16_lossy(&units))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typing_replaces_the_selection() {
        let mut field = Field::with_text("hello world");
        field.key(Key::Left, true, true);
        assert_eq!(field.selected_text(), "world");
        field.insert("世界\n");
        assert_eq!(field.text(), "hello 世界 ");
        field.key(Key::SelectAll, false, false);
        assert_eq!(field.key(Key::Backspace, false, false), Edit::Changed);
        assert!(field.is_empty());
        assert_eq!(field.key(Key::Backspace, false, false), Edit::Ignored);
        assert_eq!(field.key(Key::Left, false, false), Edit::Ignored);
    }

    #[test]
    fn emoji_count_as_one_character_but_two_units() {
        let mut field = Field::default();
        assert_eq!(field.unit(0xd83c), Edit::Ignored);
        assert_eq!(field.unit(0xdf89), Edit::Changed);
        field.insert("a");
        assert_eq!((field.text().as_str(), field.caret_unit()), ("🎉a", 3));
        field.click(2, false);
        field.key(Key::Backspace, false, false);
        assert_eq!(field.text(), "a");
    }

    #[test]
    fn long_texts_keep_their_lines() {
        let mut field = Field::with_lines("a\r\nb\rc");
        assert_eq!(field.text(), "a\nb\nc");
        assert!(!field.follows_space());
        field.insert("\r\n\t\u{7}d");
        assert_eq!((field.text().as_str(), field.length()), ("a\nb\nc\n\td", 8));
        let mut line = Field::default();
        line.insert("a\r\nb\tc");
        assert_eq!(line.text(), "a b c");
    }

    #[test]
    fn composition_is_shown_at_the_caret() {
        let mut field = Field::with_text("ab");
        field.key(Key::Left, false, false);
        field.composition = "ni".into();
        assert_eq!(field.display(), "anib");
        assert_eq!(field.composition_units(), (1, 3));
        assert_eq!(field.text(), "ab");
    }

    #[test]
    fn control_deletes_words() {
        let mut field = Field::with_text("one two  ");
        field.key(Key::Backspace, false, true);
        assert_eq!(field.text(), "one ");
        field.key(Key::Home, false, false);
        field.key(Key::Delete, false, true);
        assert!(field.is_empty());
    }
}
