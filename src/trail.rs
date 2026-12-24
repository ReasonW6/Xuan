//! What was on the clipboard lately, to tell what a tool puts back from what the user copies.
//!
//! Many programs paste something by way of the clipboard: they put their own text there and then
//! restore what the user had copied. Windows announces both like any other copy.

use std::path::PathBuf;

use crate::crypt::Fingerprint;

/// For how long after its last step an app in the background may put back what it has replaced.
const PUTS_BACK: i64 = 5000;
/// The same if nobody knows who it was. It may be the user, who is slower than any tool.
const PUTS_BACK_UNKNOWN: i64 = 2000;
/// How many copies are remembered.
const LENGTH: usize = 32;

/// Where the program that has written to the clipboard was at that time.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Place {
    /// The user was in it.
    Front,
    /// The user was in another program.
    Behind,
    /// Windows does not tell which program it was. Some have no window for that, or it is gone.
    Unknown,
}

/// Enough of a fingerprint to recognize some content. It fits into a window message.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Mark(pub usize, pub isize);

impl From<Fingerprint> for Mark {
    fn from(fingerprint: Fingerprint) -> Self {
        let half = |start| fingerprint[start..start + 8].try_into().unwrap_or_default();
        Self(
            u64::from_le_bytes(half(0)) as usize,
            i64::from_le_bytes(half(8)) as isize,
        )
    }
}

/// Something that was on the clipboard.
#[derive(Clone, Debug)]
pub struct Seen {
    /// The app that has copied it. Only a guess if its place is unknown.
    pub app: Option<PathBuf>,
    pub place: Place,
    /// `None` if it was not read, or if there is nothing in it that Xuan can record.
    pub content: Option<Mark>,
    /// The paths of copied files, which may have other content by the time they are put back.
    pub files: Option<Mark>,
    pub entry: Option<i64>,
    /// It is not to be recorded, also not later.
    pub is_left_out: bool,
    /// It is not to be recorded, but nobody knows what it was.
    pub is_unread: bool,
    pub time: i64,
}

impl Seen {
    /// What Xuan has written itself.
    pub fn ours(content: Mark, time: i64) -> Self {
        Self {
            app: None,
            place: Place::Front,
            content: Some(content),
            files: None,
            entry: None,
            is_left_out: false,
            is_unread: false,
            time,
        }
    }

    fn is_known(&self) -> bool {
        self.content.is_some() || self.files.is_some()
    }

    fn is_same(&self, other: &Self) -> bool {
        // An app that uses one file again and again puts something new there each time.
        let is_unknown = self.place == Place::Unknown || other.place == Place::Unknown;
        let is_other_app = is_unknown || self.app != other.app;
        self.content.is_some() && self.content == other.content
            || self.files.is_some() && self.files == other.files && is_other_app
    }

    /// Whether both may come from the same tool.
    fn is_by_tool_of(&self, other: &Self) -> bool {
        match (self.place, other.place) {
            (Place::Unknown, _) => true,
            (place, Place::Unknown) => place != Place::Front,
            _ => self.app == other.app,
        }
    }

    /// Whether this only puts back what was `known` before all of `since`. It `may_be_left` if the
    /// program of the copy right before has ended: Windows then announces what it leaves behind.
    fn puts_back(&self, known: &Self, since: &[Self], may_be_left: bool) -> bool {
        if self.place == Place::Front {
            return false;
        }
        let is_same = known.is_same(self);
        if may_be_left && since.is_empty() {
            return is_same || known.is_left_out;
        }
        let is_by_tool = |it: &Self| it.is_by_tool_of(self) && !it.is_same(self);
        let was_replaced = since.first().is_some_and(is_by_tool);
        let is_at_once = |limit| {
            let mut steps = since.iter().filter(|it| is_by_tool(it));
            was_replaced && steps.any(|it| self.time - it.time <= limit)
        };
        let is_unread = known.is_unread && since.iter().all(|it| it.place != Place::Front);
        let may_be_it = is_same || known.is_unread;
        match self.place {
            Place::Front => false,
            Place::Behind => {
                is_unread
                    || is_same && known.is_left_out
                    || is_same && !since.iter().any(Self::is_known)
                    || may_be_it && is_at_once(PUTS_BACK)
            }
            // The user may copy again in such a program what was left out before.
            Place::Unknown => {
                was_replaced && (is_unread || is_same && known.is_left_out)
                    || may_be_it && is_at_once(PUTS_BACK_UNKNOWN)
            }
        }
    }
}

/// The last ones, oldest first.
#[derive(Default)]
pub struct Trail(Vec<Seen>);

impl Trail {
    pub fn add(&mut self, seen: Seen) {
        if !seen.is_left_out {
            // Now the user wants to have it.
            let same = self.0.iter_mut().filter(|it| it.content == seen.content);
            same.filter(|it| it.content.is_some())
                .for_each(|it| it.is_left_out = false);
        }
        if self.0.len() == LENGTH {
            self.0.remove(0);
        }
        self.0.push(seen);
    }

    pub fn last(&self) -> Option<&Seen> {
        self.0.last()
    }

    /// The last one is in the history now.
    pub fn set_entry(&mut self, entry: Option<i64>) {
        if let Some(last) = self.0.last_mut() {
            last.entry = entry;
        }
    }

    /// What was there before, if `seen` is no copy but puts that back. Then it is noted as well.
    pub fn put_back(&mut self, seen: &Seen, may_be_left: bool) -> Option<Seen> {
        let index = (0..self.0.len()).rev().find(|index| {
            let (before, since) = self.0.split_at(index + 1);
            seen.puts_back(&before[*index], since, may_be_left)
        })?;
        let known = &self.0[index];
        if !known.is_same(seen) {
            // It may be what nobody has read, or something else.
            let back = Seen {
                is_left_out: true,
                ..seen.clone()
            };
            self.add(back.clone());
            return Some(back);
        }
        let back = known.clone();
        let is_done = |it: &Seen| it.place != Place::Front && !it.is_left_out;
        if self.0[index + 1..].iter().all(is_done) {
            self.0.truncate(index + 1);
        } else {
            self.add(back.clone());
        }
        Some(back)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Place::*;

    /// Something with this name that an app copies at this time, in seconds.
    fn seen(name: u8, app: &str, place: Place, time: f64) -> Seen {
        Seen {
            app: Some(app.into()),
            place,
            time: (time * 1000.0) as i64,
            ..Seen::ours(Mark(name.into(), 0), 0)
        }
    }

    fn left_out(seen: Seen) -> Seen {
        Seen {
            is_left_out: true,
            ..seen
        }
    }

    fn unread(seen: Seen) -> Seen {
        Seen {
            content: None,
            is_unread: true,
            ..left_out(seen)
        }
    }

    /// Whether the last one of these only puts something back.
    fn puts_back(all: &[Seen]) -> bool {
        let mut trail = Trail::default();
        let (last, before) = all.split_last().unwrap();
        for it in before {
            if trail.put_back(it, false).is_none() {
                trail.add(it.clone());
            }
        }
        trail.put_back(last, false).is_some()
    }

    #[test]
    fn a_tool_puts_back_what_it_has_replaced() {
        let user = seen(1, "editor", Front, 0.0);
        for (place, limit) in [(Behind, 5.0), (Unknown, 2.0)] {
            let tool = |name, time| seen(name, "tool", place, time);
            for (steps, expected) in [
                (vec![tool(2, 60.0), tool(1, 60.3)], true),
                (vec![tool(2, 60.0), tool(3, 61.9), tool(1, 63.8)], true),
                (vec![tool(2, 60.0), tool(1, 60.1 + limit)], false),
                // The user has copied something else since.
                (vec![seen(3, "editor", Front, 50.0), tool(1, 60.0)], false),
                // Meanwhile, too, but the tool does not care.
                (
                    vec![tool(2, 60.0), seen(3, "editor", Front, 60.1), tool(1, 60.3)],
                    true,
                ),
                // The user copies it again.
                (vec![tool(2, 60.0), seen(1, "editor", Front, 60.3)], false),
            ] {
                let all = [std::slice::from_ref(&user), &steps[..]].concat();
                assert_eq!(puts_back(&all), expected, "{all:?}");
            }
        }
        // Nothing in between was seen, or it could not be read.
        let tool = |name, place, time| seen(name, "tool", place, time);
        assert!(puts_back(&[user.clone(), tool(1, Behind, 60.0)]));
        assert!(!puts_back(&[user.clone(), tool(1, Unknown, 60.0)]));
        for place in [Behind, Unknown] {
            let nothing = Seen {
                content: None,
                ..tool(2, place, 60.0)
            };
            assert!(puts_back(&[user.clone(), nothing, tool(1, place, 60.3)]));
        }
        // Another tool may do something else.
        let other = seen(1, "other", Behind, 60.3);
        assert!(!puts_back(&[user, tool(2, Behind, 60.0), other]));
    }

    #[test]
    fn a_tool_can_do_so_again_and_again() {
        let mut trail = Trail::default();
        trail.add(seen(1, "editor", Front, 0.0));
        for time in (10..1000).step_by(10) {
            let typed = seen(time as u8 | 2, "tool", Behind, f64::from(time));
            assert!(trail.put_back(&typed, false).is_none());
            trail.add(typed);
            let back = seen(1, "tool", Behind, f64::from(time) + 0.3);
            let known = trail.put_back(&back, false).unwrap();
            assert_eq!(known.app, Some("editor".into()));
            assert_eq!(trail.0.len(), 1);
        }
    }

    #[test]
    fn what_was_left_out_stays_so_however_late_a_tool_puts_it_back() {
        let secret = left_out(seen(1, "secret", Front, 0.0));
        let user = seen(3, "editor", Front, 60.1);
        for place in [Behind, Unknown] {
            let tool = |name, time| seen(name, "tool", place, time);
            let (typed, back) = (tool(2, 60.0), tool(1, 90.0));
            assert!(puts_back(&[secret.clone(), typed.clone(), back.clone()]));
            assert!(puts_back(&[secret.clone(), typed, user.clone(), back]));
        }
        let again = |place| seen(1, "editor", place, 90.0);
        assert!(!puts_back(&[secret.clone(), again(Front)]));
        // This may be the user as well.
        assert!(!puts_back(&[secret.clone(), again(Unknown)]));
        // After that, it is like any other copy.
        let tool = seen(1, "tool", Behind, 200.0);
        let all = [secret, again(Front), seen(4, "editor", Front, 100.0), tool];
        assert!(!puts_back(&all));
    }

    #[test]
    fn what_could_not_be_read_may_be_anything_until_the_user_copies_again() {
        let secret = unread(seen(1, "secret", Front, 0.0));
        let user = |time| seen(3, "editor", Front, time);
        let tool = |name, time| seen(name, "tool", Behind, time);
        assert!(puts_back(&[secret.clone(), tool(2, 60.0)]));
        assert!(puts_back(&[secret.clone(), tool(2, 60.0), tool(1, 90.0)]));
        assert!(puts_back(&[
            secret.clone(),
            tool(2, 60.0),
            user(60.1),
            tool(1, 60.3)
        ]));
        assert!(!puts_back(&[secret.clone(), user(10.0), tool(2, 60.0)]));
        assert!(!puts_back(&[secret, seen(2, "editor", Unknown, 60.0)]));
    }

    #[test]
    fn what_a_program_leaves_behind_is_no_copy() {
        let someone = |name| seen(name, "reader", Unknown, 60.0);
        for (before, name, expected) in [
            (seen(1, "editor", Front, 0.0), 1, true),
            (seen(1, "editor", Front, 0.0), 2, false),
            (left_out(seen(1, "secret", Front, 0.0)), 1, true),
            // It may provide something else than before.
            (left_out(seen(1, "secret", Front, 0.0)), 2, true),
            (unread(seen(1, "secret", Front, 0.0)), 1, true),
        ] {
            let mut trail = Trail::default();
            trail.add(before);
            let is_left = trail.put_back(&someone(name), true).is_some();
            assert_eq!(is_left, expected);
        }
    }

    #[test]
    fn files_are_known_by_their_paths_when_another_app_puts_them_back() {
        let files = |name, seen| Seen {
            files: Some(Mark(9, 9)),
            content: Some(Mark(name, 0)),
            ..seen
        };
        let user = files(1, seen(0, "explorer", Front, 0.0));
        let changed = |app| files(2, seen(0, app, Behind, 60.0));
        assert!(puts_back(&[user, changed("tool")]));
        // A screenshot app that always uses the same file.
        let first = files(1, seen(0, "shot", Behind, 0.0));
        assert!(!puts_back(&[first, changed("shot")]));
    }
}
