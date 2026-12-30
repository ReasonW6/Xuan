//! Sequential paste: which copies belong to the current round and what comes next.

const MAX_GAP: i64 = 5 * 60 * 1000;
const EXPIRY: i64 = 60 * 60 * 1000;
/// Some programs announce one copy several times in a row.
const REPEAT: i64 = 400;

#[derive(Clone, Default)]
pub struct Round {
    entries: Vec<i64>,
    next: usize,
    pasted: bool,
    last_copy: i64,
    last_activity: i64,
}

#[derive(Debug, PartialEq)]
pub struct Step {
    pub entry: i64,
    /// 1-based position within the round.
    pub position: usize,
    pub length: usize,
}

impl Round {
    /// Times are milliseconds and only compared with each other.
    pub fn copied(&mut self, entry: i64, now: i64) {
        let gap = now - self.last_copy;
        if self.entries.last() == Some(&entry) && gap < REPEAT {
            return;
        }
        if self.pasted || gap > MAX_GAP {
            self.entries.clear();
            self.next = 0;
            self.pasted = false;
        }
        self.entries.push(entry);
        self.last_copy = now;
        self.last_activity = now;
    }

    /// The entry to paste now, or `None` if there is no round or it has expired.
    pub fn advance(&mut self, now: i64) -> Option<Step> {
        if now - self.last_activity > EXPIRY {
            self.entries.clear();
        }
        if self.entries.is_empty() {
            return None;
        }
        self.next %= self.entries.len();
        let step = Step {
            entry: self.entries[self.next],
            position: self.next + 1,
            length: self.entries.len(),
        };
        self.next += 1;
        self.pasted = true;
        self.last_activity = now;
        Some(step)
    }

    /// Drops an entry that no longer exists; the following one takes its turn.
    pub fn forget(&mut self, entry: i64) {
        let before = self.entries[..self.next.min(self.entries.len())]
            .iter()
            .filter(|other| **other == entry)
            .count();
        self.entries.retain(|other| *other != entry);
        self.next -= before;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MINUTE: i64 = 60 * 1000;

    fn paste(round: &mut Round, now: i64) -> Option<i64> {
        round.advance(now).map(|step| step.entry)
    }

    #[test]
    fn pastes_in_copy_order_and_repeats() {
        let mut round = Round::default();
        for (index, entry) in [1, 2, 1].into_iter().enumerate() {
            round.copied(entry, index as i64 * MINUTE);
        }
        let order: Vec<_> = (0..4)
            .map(|_| paste(&mut round, 3 * MINUTE).unwrap())
            .collect();
        assert_eq!(order, [1, 2, 1, 1]);
    }

    #[test]
    fn copying_after_pasting_starts_a_new_round() {
        let mut round = Round::default();
        round.copied(1, 0);
        round.copied(2, MINUTE);
        round.copied(3, 2 * MINUTE);
        paste(&mut round, 3 * MINUTE);
        paste(&mut round, 3 * MINUTE);
        round.copied(4, 4 * MINUTE);
        assert_eq!(
            round.advance(4 * MINUTE),
            Some(Step {
                entry: 4,
                position: 1,
                length: 1
            })
        );
    }

    #[test]
    fn a_gap_over_five_minutes_starts_a_new_round() {
        let mut round = Round::default();
        round.copied(1, 0);
        round.copied(2, 5 * MINUTE);
        round.copied(3, 10 * MINUTE + 1);
        assert_eq!(round.advance(11 * MINUTE).unwrap().length, 1);
    }

    #[test]
    fn expires_one_hour_after_the_last_activity() {
        let mut round = Round::default();
        round.copied(1, 0);
        round.copied(2, 1000);
        assert_eq!(paste(&mut round, 50 * MINUTE), Some(1));
        assert_eq!(paste(&mut round, 105 * MINUTE), Some(2));
        assert_eq!(paste(&mut round, 166 * MINUTE), None);
        assert_eq!(paste(&mut round, 166 * MINUTE), None);
    }

    #[test]
    fn one_copy_announced_twice_counts_once() {
        let mut round = Round::default();
        round.copied(1, 1000);
        round.copied(1, 1100);
        assert_eq!(round.advance(2000).unwrap().length, 1);
    }

    #[test]
    fn missing_entries_are_skipped() {
        let mut round = Round::default();
        round.copied(1, 0);
        round.copied(2, 1000);
        round.copied(3, 2000);
        paste(&mut round, 3000);
        assert_eq!(paste(&mut round, 3000), Some(2));
        round.forget(2);
        assert_eq!(paste(&mut round, 3000), Some(3));
        round.forget(1);
        round.forget(3);
        assert_eq!(paste(&mut round, 3000), None);
    }
}
