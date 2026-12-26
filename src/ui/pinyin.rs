//! Finds Chinese text by how it is read, so that nobody has to switch the input method for a search.

// The tables SYLLABLES, SETS, LETTERS and CHARACTERS, made by `build.rs`.
include!(concat!(env!("OUT_DIR"), "/readings.rs"));

const FIRST: u32 = 0x4e00;
/// Shorter terms would be found nearly everywhere, and longer ones are not Pinyin.
const LENGTHS: std::ops::RangeInclusive<usize> = 2..=48;

fn set_of(character: char) -> Option<usize> {
    let place = (character as u32).wrapping_sub(FIRST) as usize;
    CHARACTERS.get(place).map(|set| usize::from(*set))
}

/// Whether the character or one of its readings begins with this letter.
fn begins_with(character: char, letter: u8) -> bool {
    if character.is_ascii() {
        return character.to_ascii_lowercase() as u8 == letter;
    }
    let bit = letter.wrapping_sub(b'a');
    bit < 26 && set_of(character).is_some_and(|set| LETTERS[set] & 1 << bit != 0)
}

fn readings(character: char) -> impl Iterator<Item = &'static str> {
    let set = set_of(character).map(|set| &SETS[set]);
    // The number behind the last syllable stands for none.
    let syllables = set.into_iter().flatten();
    syllables.filter_map(|syllable| SYLLABLES.get(usize::from(*syllable)).copied())
}

/// Whether a term can be Pinyin at all. It is given in lower case.
pub fn is_spelled(term: &str) -> bool {
    let letters = term.strip_prefix('#').unwrap_or(term);
    LENGTHS.contains(&letters.len())
        && letters.bytes().all(|letter| letter.is_ascii_alphanumeric())
        && letters.bytes().any(|letter| letter.is_ascii_lowercase())
}

/// The first part of `text` that is read like `term`, for which [`is_spelled`] holds. Of each
/// character there can be the whole syllable or how it begins, and the last syllable can end
/// anywhere: "gongzuo", "gzuo", "gz" and "gongz" all find "工作". Other characters stand for
/// themselves.
pub fn find<'a>(text: &'a str, term: &str) -> Option<&'a str> {
    // Most texts have few characters with a reading, and a search goes through all of them.
    if text.is_ascii() {
        return None;
    }
    let term = term.as_bytes();
    // The places in the term where the next character can go on, one bit for each, and where in the
    // text the first match begins that has come so far. Following all of them at once takes no
    // longer when there are many ways to read a text.
    let mut places = 0u64;
    let mut starts = [0; *LENGTHS.end() + 2];
    let mut last_read = None;
    for (index, character) in text.char_indices() {
        if places == 0 && !begins_with(character, term[0]) {
            continue;
        }
        let end = index + character.len_utf8();
        if !character.is_ascii() {
            last_read = Some(index);
        }
        places |= 1;
        starts[0] = index;
        let mut next = 0u64;
        // From the last one, because what goes on is noted at a later place.
        while places != 0 {
            let place = places.ilog2() as usize;
            places &= !(1 << place);
            let (rest, start) = (&term[place..], starts[place]);
            if !begins_with(character, rest[0]) {
                continue;
            }
            let mut go_on = |length: usize| {
                let place = place + length;
                let is_new = next & 1 << place == 0;
                starts[place] = if is_new {
                    start
                } else {
                    start.min(starts[place])
                };
                next |= 1 << place;
            };
            if character.is_ascii() {
                if rest.len() > 1 {
                    go_on(1);
                } else if last_read.is_some_and(|read| read >= start) {
                    return Some(&text[start..end]);
                }
                continue;
            }
            for reading in readings(character).map(str::as_bytes) {
                if reading[0] != rest[0] {
                    continue;
                }
                if reading.starts_with(rest) {
                    return Some(&text[start..end]);
                }
                go_on(1);
                if rest.starts_with(reading) {
                    go_on(reading.len());
                }
                if matches!(reading, [b'z' | b'c' | b's', b'h', ..]) && rest[1] == b'h' {
                    go_on(2);
                }
            }
        }
        places = next;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chinese_is_found_by_syllables_and_by_how_they_begin() {
        let text = "下周的工作计划.docx";
        for term in ["gongzuojihua", "gzjh", "gongzjh", "gzuoj", "gongz", "gz"] {
            let found = find(text, term).unwrap();
            assert!(
                found.starts_with("工作") && found.len() <= 12,
                "{term}: {found}"
            );
        }
        assert_eq!(find(text, "gzjh.docx"), Some("工作计划.docx"));
        assert_eq!(find(text, "zuojihua"), Some("作计划"));
        assert_eq!(find("中国", "zhg"), Some("中国"));
        assert_eq!(find("中国", "zg"), Some("中国"));
        assert_eq!(find("上班", "shb"), Some("上班"));
        for term in ["gongju", "docx", "gzx", "wx"] {
            assert_eq!(find(text, term), None, "{term}");
        }
    }

    #[test]
    fn characters_are_found_by_each_of_their_common_readings() {
        for (text, term) in [
            ("银行", "yinhang"),
            ("行走", "xingzou"),
            ("重复", "chongfu"),
            ("重要", "zhongyao"),
            ("音乐", "yinyue"),
            ("快乐", "kuaile"),
            ("旅行", "lvxing"),
            ("战略", "zhanlue"),
            ("战略", "zhanlve"),
            ("女生", "nvsheng"),
            ("西安", "xian"),
            ("嗯嗯", "enen"),
        ] {
            assert_eq!(find(text, term), Some(text), "{term}");
        }
    }

    #[test]
    fn letters_beside_the_characters_stand_for_themselves() {
        assert_eq!(find("去B站看看", "bzhan"), Some("B站"));
        assert_eq!(find("bB站", "bzhan"), Some("B站"));
        assert_eq!(find("站ab", "ab"), None);
        assert_eq!(find("#工作", "#gongzuo"), Some("#工作"));
        assert_eq!(find("Win11 设置", "11sz"), None);
        assert_eq!(find("plain text", "plain"), None);
        assert_eq!(find("", "ab"), None);
    }

    #[test]
    fn only_what_can_be_typed_as_pinyin_is_looked_for() {
        for term in ["gz", "gongzuo", "#gz", "win11"] {
            assert!(is_spelled(term), "{term}");
        }
        for term in ["g", "#g", "工作", "12", "a.b", "", &"a".repeat(60)] {
            assert!(!is_spelled(term), "{term}");
        }
    }

    #[test]
    fn a_term_that_repeats_itself_does_not_take_long() {
        let start = std::time::Instant::now();
        let text = "啊".repeat(2000);
        assert_eq!(find(&text, &format!("{}x", "a".repeat(40))), None);
        // This one is read "he", "ha" and "a", so there are many ways to go on.
        let text = "呵".repeat(2000);
        assert_eq!(find(&text, &format!("{}x", "ha".repeat(23))), None);
        assert!(start.elapsed().as_millis() < 500);
    }
}
