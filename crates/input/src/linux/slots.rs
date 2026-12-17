//! Spare keycodes lent to characters the keyboard layout cannot type. A slot is a number the
//! backend chooses: a keycode, or a keycode and a shift level.
//!
//! A client turns a key event into a character when it reads the event, with the keymap it
//! knows at that moment. A keycode that is given a new character while an earlier press of it
//! still waits in some client's queue would come out as the new character, so a keycode is only
//! given away again once it has rested for [`QUARANTINE`]. Characters keep their keycode while
//! it is in use, so repeated characters cost no keymap change at all.

use std::collections::HashMap;
use std::time::{Duration, Instant};

/// How long a keycode rests after its last press before it may carry another character.
pub(crate) const QUARANTINE: Duration = Duration::from_secs(2);
/// How long typing must pause before the borrowed keycodes are given back. Long, because a
/// client that reads its events late would read a given-back keycode as nothing.
pub(crate) const IDLE_RESTORE: Duration = Duration::from_secs(30);
/// How long after the last press the keycodes are given back when the injector closes.
pub(crate) const CLOSE_RESTORE: Duration = Duration::from_secs(5);

#[derive(Clone, Debug)]
struct Slot {
    keycode: u32,
    ch: Option<char>,
    last_used: Option<Instant>,
}

/// Outcome of asking for a keycode for a character.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Lend {
    /// The character already has this keycode; nothing to change.
    Held(u32),
    /// The keycode was just given the character; the keymap must change before it is pressed.
    Fresh(u32),
    /// Every keycode is busy; try again after this long.
    Wait(Duration),
    /// No keycode can be had: there are none, or every one is pinned.
    Never,
}

/// The table of spare keycodes and the characters they carry.
#[derive(Clone, Debug, Default)]
pub(crate) struct SlotTable {
    slots: Vec<Slot>,
    by_char: HashMap<char, usize>,
    quarantine: Duration,
}

impl SlotTable {
    /// A table over these keycodes, in order of preference.
    pub(crate) fn new(keycodes: impl IntoIterator<Item = u32>) -> Self {
        Self::with_quarantine(keycodes, QUARANTINE)
    }

    /// A table whose keycodes rest for `quarantine` instead of [`QUARANTINE`].
    pub(crate) fn with_quarantine(
        keycodes: impl IntoIterator<Item = u32>,
        quarantine: Duration,
    ) -> Self {
        Self {
            quarantine,
            slots: keycodes
                .into_iter()
                .map(|keycode| Slot {
                    keycode,
                    ch: None,
                    last_used: None,
                })
                .collect(),
            by_char: HashMap::new(),
        }
    }

    /// Number of keycodes in the table.
    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.slots.len()
    }

    /// Lends a keycode to `ch`. Keycodes in `pinned` (lent for text not yet typed) are kept.
    pub(crate) fn lend(&mut self, ch: char, now: Instant, pinned: &[u32]) -> Lend {
        if let Some(&index) = self.by_char.get(&ch) {
            return Lend::Held(self.slots[index].keycode);
        }
        if self.slots.is_empty() {
            return Lend::Never;
        }
        let quarantine = self.quarantine;
        let rested = |slot: &Slot| {
            slot.last_used
                .is_none_or(|at| now.saturating_duration_since(at) >= quarantine)
        };
        // Free keycodes first, then the one unused for longest.
        let pick = self
            .slots
            .iter()
            .enumerate()
            .filter(|(_, s)| !pinned.contains(&s.keycode) && rested(s))
            .min_by_key(|(_, s)| (s.ch.is_some(), s.last_used));
        let Some((index, _)) = pick else {
            let wait = self
                .slots
                .iter()
                .filter(|s| !pinned.contains(&s.keycode))
                .filter_map(|s| s.last_used)
                .map(|at| quarantine.saturating_sub(now.saturating_duration_since(at)))
                .min();
            return match wait {
                Some(wait) => Lend::Wait(wait.max(Duration::from_millis(1))),
                None => Lend::Never,
            };
        };
        if let Some(old) = self.slots[index].ch.take() {
            self.by_char.remove(&old);
        }
        self.slots[index].ch = Some(ch);
        self.by_char.insert(ch, index);
        Lend::Fresh(self.slots[index].keycode)
    }

    /// Marks a keycode pressed now.
    pub(crate) fn touch(&mut self, keycode: u32, now: Instant) {
        if let Some(slot) = self.slots.iter_mut().find(|s| s.keycode == keycode) {
            slot.last_used = Some(now);
        }
    }

    /// The character a keycode carries.
    pub(crate) fn char_of(&self, keycode: u32) -> Option<char> {
        self.slots
            .iter()
            .find(|s| s.keycode == keycode)
            .and_then(|s| s.ch)
    }

    /// Keycodes that carry a character, with it.
    pub(crate) fn lent(&self) -> Vec<(u32, char)> {
        self.slots
            .iter()
            .filter_map(|s| s.ch.map(|c| (s.keycode, c)))
            .collect()
    }

    /// Forgets every character; the keycodes keep their rest times.
    pub(crate) fn clear(&mut self) {
        for slot in &mut self.slots {
            slot.ch = None;
        }
        self.by_char.clear();
    }

    /// Forgets the character of one keycode (someone else remapped it).
    pub(crate) fn forget(&mut self, keycode: u32) {
        if let Some(slot) = self.slots.iter_mut().find(|s| s.keycode == keycode) {
            if let Some(old) = slot.ch.take() {
                self.by_char.remove(&old);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeated_characters_keep_their_keycode() {
        let now = Instant::now();
        let mut table = SlotTable::new([200, 201]);
        assert_eq!(table.lend('ữ', now, &[]), Lend::Fresh(200));
        table.touch(200, now);
        assert_eq!(table.lend('ữ', now, &[]), Lend::Held(200));
        assert_eq!(table.lend('ợ', now, &[]), Lend::Fresh(201));
        assert_eq!(table.char_of(201), Some('ợ'));
        assert_eq!(table.lent().len(), 2);
    }

    #[test]
    fn busy_keycodes_are_not_reused_before_quarantine() {
        let start = Instant::now();
        let mut table = SlotTable::new([200]);
        assert_eq!(table.lend('a', start, &[]), Lend::Fresh(200));
        table.touch(200, start);
        match table.lend('b', start + Duration::from_millis(500), &[]) {
            Lend::Wait(wait) => assert!(wait <= QUARANTINE && wait >= Duration::from_millis(1400)),
            other => panic!("expected a wait, got {other:?}"),
        }
        assert_eq!(table.char_of(200), Some('a'));
        assert_eq!(table.lend('b', start + QUARANTINE, &[]), Lend::Fresh(200));
        assert_eq!(table.lend('a', start + QUARANTINE, &[200]), Lend::Never);
    }

    #[test]
    fn pinned_keycodes_and_least_recent_choice() {
        let start = Instant::now();
        let later = start + QUARANTINE * 3;
        let mut table = SlotTable::new([200, 201, 202]);
        for (k, c) in [(200, 'x'), (201, 'y'), (202, 'z')] {
            assert_eq!(table.lend(c, start, &[]), Lend::Fresh(k));
        }
        table.touch(200, start + Duration::from_millis(30));
        table.touch(201, start + Duration::from_millis(10));
        table.touch(202, start + Duration::from_millis(20));
        assert_eq!(table.lend('w', later, &[201]), Lend::Fresh(202));
        assert_eq!(table.char_of(202), Some('w'));
        assert_eq!(table.lend('z', later, &[]), Lend::Fresh(201));
        assert_eq!(table.lend('q', later, &[200, 201, 202]), Lend::Never);
        assert_eq!(SlotTable::new([]).lend('q', later, &[]), Lend::Never);
        table.forget(200);
        assert_eq!(table.char_of(200), None);
        table.clear();
        assert!(table.lent().is_empty());
        assert_eq!(table.len(), 3);
    }
}
