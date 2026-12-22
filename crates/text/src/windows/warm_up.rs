//! Tells when a browser has finished building the text of its pages.

use std::time::{Duration, Instant};

use pii_guard_core::Unreadable;

/// The text has settled once it stopped growing for this long. Chrome holds back changes for up
/// to 350 ms while a page loads.
const SETTLE: Duration = Duration::from_millis(400);
/// After this long, an empty page has no text to give, and text that still grows is a page that
/// keeps changing.
const LIMIT: Duration = Duration::from_secs(5);

/// How far along one window is.
#[derive(Default)]
pub(super) enum WarmUp {
    #[default]
    New,
    Empty {
        since: Instant,
    },
    Growing {
        since: Instant,
        grew: Instant,
        most: usize,
    },
    Settled,
}

impl WarmUp {
    /// Takes the amount of text in the window's pages at `now`. Returns why it can't be relied on
    /// yet, or `None` when it can.
    pub(super) fn judge(&mut self, now: Instant, text: usize) -> Option<Unreadable> {
        if text == 0 {
            // This also happens after switching to a tab that nobody has read before, so its text
            // has to settle as well.
            let since = match *self {
                Self::Empty { since } => since,
                _ => now,
            };
            *self = Self::Empty { since };
            return Some(if now - since < LIMIT {
                Unreadable::WarmingUp
            } else {
                Unreadable::NoText
            });
        }
        let (since, grew, most) = match *self {
            Self::Settled => return None,
            Self::Growing { since, grew, most } if text <= most => (since, grew, most),
            Self::Growing { since, .. } => (since, now, text),
            Self::New | Self::Empty { .. } => (now, now, text),
        };
        if now - grew >= SETTLE || now - since >= LIMIT {
            *self = Self::Settled;
            return None;
        }
        *self = Self::Growing { since, grew, most };
        Some(Unreadable::WarmingUp)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Feeds readings of (milliseconds, amount of text) and returns the last answer.
    fn last(readings: &[(u64, usize)]) -> Option<Unreadable> {
        let start = Instant::now();
        let mut warm_up = WarmUp::default();
        let judge = |&(ms, text)| warm_up.judge(start + Duration::from_millis(ms), text);
        readings.iter().map(judge).last().flatten()
    }

    #[test]
    fn text_is_reliable_once_it_stops_growing() {
        assert_eq!(last(&[(0, 1)]), Some(Unreadable::WarmingUp));
        assert_eq!(
            last(&[(0, 1), (300, 22), (699, 22)]),
            Some(Unreadable::WarmingUp)
        );
        assert_eq!(last(&[(0, 1), (300, 22), (700, 22)]), None);
        // Later changes are the page's own.
        assert_eq!(last(&[(0, 1), (300, 22), (700, 22), (710, 90)]), None);
    }

    #[test]
    fn a_page_that_never_stops_growing_is_accepted_in_the_end() {
        let growing = |until: u64| {
            (0..=until / 100)
                .map(|i| (i * 100, 1 + i as usize))
                .collect()
        };
        let (before, after): (Vec<_>, Vec<_>) = (growing(4900), growing(5000));
        assert_eq!(last(&before), Some(Unreadable::WarmingUp));
        assert_eq!(last(&after), None);
    }

    #[test]
    fn an_empty_page_has_no_text_after_a_while() {
        assert_eq!(last(&[(0, 0), (4999, 0)]), Some(Unreadable::WarmingUp));
        assert_eq!(last(&[(0, 0), (5000, 0)]), Some(Unreadable::NoText));
    }

    #[test]
    fn text_after_an_empty_page_has_to_settle_again() {
        let settled_then_empty = [(0, 9), (400, 9), (500, 0), (600, 9)];
        assert_eq!(last(&settled_then_empty), Some(Unreadable::WarmingUp));
    }
}
