//! What was made for drawing and is used again as long as it is needed.

use std::collections::HashMap;
use std::hash::Hash;

pub struct Recent<K, V> {
    /// With the frame that each one was last used in.
    items: HashMap<K, (V, u64)>,
    frame: u64,
    /// So many are kept without being used.
    most: usize,
}

impl<K: Eq + Hash, V> Recent<K, V> {
    pub fn new(most: usize) -> Self {
        Self {
            items: HashMap::new(),
            frame: 0,
            most,
        }
    }

    pub fn get(&mut self, key: &K) -> Option<&V> {
        let (value, used) = self.items.get_mut(key)?;
        *used = self.frame;
        Some(value)
    }

    pub fn insert(&mut self, key: K, value: V) {
        self.items.insert(key, (value, self.frame));
    }

    pub fn remove(&mut self, key: &K) {
        self.items.remove(key);
    }

    pub fn clear(&mut self) {
        self.items.clear();
    }

    pub fn retain(&mut self, is_needed: impl Fn(&K) -> bool) {
        self.items.retain(|key, _| is_needed(key));
    }

    /// The key of the first one that is like this.
    pub fn find(&self, is_it: impl Fn(&V) -> bool) -> Option<&K> {
        let mut items = self.items.iter();
        items
            .find(|(_, (value, _))| is_it(value))
            .map(|(key, _)| key)
    }

    /// Drops what this frame did not use, if there is too much.
    pub fn end_frame(&mut self) {
        if self.items.len() > self.most {
            self.items.retain(|_, (_, used)| *used == self.frame);
        }
        self.frame += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_visible_stays_when_there_is_too_much() {
        let mut recent = Recent::new(3);
        for number in 0..3 {
            recent.insert(number, number);
        }
        recent.end_frame();
        recent.end_frame();
        assert_eq!(recent.get(&0), Some(&0));
        recent.insert(3, 3);
        recent.end_frame();
        assert_eq!(
            [0, 1, 2, 3].map(|number| recent.get(&number).is_some()),
            [true, false, false, true]
        );
    }
}
