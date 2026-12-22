//! Whose turn it is to be checked again.

use std::{
    collections::HashMap,
    hash::Hash,
    time::{Duration, Instant},
};

/// How many to check again in each reading. One takes about 6 ms.
const AT_ONCE: usize = 4;

/// How long to remember one that no reading comes across anymore.
const FORGET: Duration = Duration::from_secs(5);

/// Texts that are too many to check in each reading. Those that were confirmed get their turn, the
/// one that waited longest first. All others have to be checked each time.
pub(super) struct Turns<T> {
    known: HashMap<T, Known>,
    /// The start of the latest reading.
    began: Option<Instant>,
}

struct Known {
    is_confirmed: bool,
    is_due: bool,
    checked: Instant,
    /// When a reading last came across it.
    seen: Instant,
}

impl<T> Default for Turns<T> {
    fn default() -> Self {
        Self {
            known: HashMap::new(),
            began: None,
        }
    }
}

impl<T: Eq + Hash> Turns<T> {
    /// Picks whose turn it is in the reading that begins now.
    pub(super) fn start_reading(&mut self, now: Instant) {
        let last = self.began.replace(now);
        self.known
            .retain(|_, known| now.saturating_duration_since(known.seen) < FORGET);
        let known = self.known.values_mut();
        let mut waiting: Vec<_> = known
            .filter(|known| known.is_confirmed && last.is_some_and(|last| known.seen >= last))
            .collect();
        waiting.sort_unstable_by_key(|known| known.checked);
        for known in waiting.into_iter().take(AT_ONCE) {
            known.is_due = true;
        }
    }

    /// Whether this one was confirmed and it isn't its turn.
    pub(super) fn can_wait(&mut self, text: &T, now: Instant) -> bool {
        self.known.get_mut(text).is_some_and(|known| {
            known.seen = now;
            known.is_confirmed && !known.is_due
        })
    }

    /// Takes note of a check.
    pub(super) fn note(&mut self, text: T, is_confirmed: bool, now: Instant) {
        let known = Known {
            is_confirmed,
            is_due: false,
            checked: now,
            seen: now,
        };
        self.known.insert(text, known);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The texts that are checked in one reading of `texts`. `FAILS` is never confirmed.
    fn checked(turns: &mut Turns<usize>, texts: &[usize], now: Instant) -> Vec<usize> {
        turns.start_reading(now);
        let mut checked = texts.to_vec();
        checked.retain(|text| !turns.can_wait(text, now));
        for &text in &checked {
            turns.note(text, text != FAILS, now);
        }
        checked
    }

    const FAILS: usize = 99;

    #[test]
    fn one_that_fails_each_time_leaves_the_others_their_turns() {
        let zero = Instant::now();
        let at = |reading: u32| zero + reading * Duration::from_millis(200);
        let mut turns = Turns::default();
        let texts: Vec<usize> = [FAILS].into_iter().chain(0..3 * AT_ONCE).collect();
        // Nothing is known about any of them.
        assert_eq!(checked(&mut turns, &texts, at(0)), texts);
        for round in 0..3 {
            let mut all = Vec::new();
            for reading in 1..=3 {
                let mut now = checked(&mut turns, &texts, at(3 * round + reading));
                assert_eq!(now.remove(0), FAILS);
                assert_eq!(now.len(), AT_ONCE);
                all.extend(now);
            }
            all.sort_unstable();
            assert_eq!(all, texts[1..]);
        }
    }

    #[test]
    fn one_that_is_gone_takes_no_turns_and_is_forgotten() {
        let zero = Instant::now();
        let mut turns = Turns::default();
        let gone: Vec<usize> = (0..AT_ONCE).collect();
        checked(&mut turns, &gone, zero);
        let later = zero + Duration::from_millis(200);
        assert_eq!(checked(&mut turns, &[50], later), [50]);
        assert_eq!(checked(&mut turns, &[50], later + FORGET / 2), [50]);
        checked(&mut turns, &[50], zero + FORGET);
        assert_eq!(turns.known.len(), 1);
        // It counts as new when it comes back.
        assert_eq!(checked(&mut turns, &[0], zero + FORGET), [0]);
    }
}
