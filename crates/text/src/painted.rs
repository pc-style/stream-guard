//! Where something was painted a moment ago.

use std::time::{Duration, Instant};

use pii_guard_core::Rect;

/// How long to go on asking a page what is where something was painted. Each reading only asks at
/// some points, and all of them can miss a line of text that has just come into view.
const ASK_FOR: Duration = Duration::from_secs(1);

/// More parts than this count as one large one.
const MOST: usize = 200;

/// The parts that were painted in the last [`ASK_FOR`]. They don't overlap.
#[derive(Default)]
pub(crate) struct Painted(Vec<(Instant, Rect)>);

impl Painted {
    pub(crate) fn add(&mut self, parts: &[Rect], now: Instant) {
        let all = parts.iter().copied().reduce(|a, b| a.hull(&b));
        let parts = if parts.len() > MOST {
            all.as_slice()
        } else {
            parts
        };
        for part in parts {
            let before = std::mem::take(&mut self.0).into_iter();
            let rest = |(at, area): (Instant, Rect)| {
                let left = area.minus(part).into_iter();
                left.map(move |area| (at, area))
            };
            self.0 = before.flat_map(rest).collect();
            self.0.push((now, *part));
        }
        if self.0.len() > MOST {
            let areas = self.0.drain(..).map(|(_, area)| area);
            let all = areas.reduce(|a, b| a.hull(&b));
            self.0.extend(all.map(|all| (now, all)));
        }
    }

    pub(crate) fn recent(&mut self, now: Instant) -> Vec<Rect> {
        self.0
            .retain(|(at, _)| now.saturating_duration_since(*at) < ASK_FOR);
        self.0.iter().map(|(_, area)| *area).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_was_painted_twice_counts_once_and_from_the_last_time() {
        let zero = Instant::now();
        let mut painted = Painted::default();
        painted.add(&[Rect::new(0.0, 0.0, 100.0, 30.0)], zero);
        let later = zero + ASK_FOR / 2;
        painted.add(&[Rect::new(0.0, 0.0, 100.0, 10.0)], later);
        let area = |parts: Vec<Rect>| parts.iter().map(|r| r.w * r.h).sum::<f64>();
        assert_eq!(area(painted.recent(later)), 3000.0);
        assert_eq!(area(painted.recent(zero + ASK_FOR)), 1000.0);
        assert_eq!(painted.recent(later + ASK_FOR), []);
    }
}
