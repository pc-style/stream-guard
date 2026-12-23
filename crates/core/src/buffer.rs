use std::{
    ops::Range,
    sync::Arc,
    time::{Duration, Instant},
};

use lz4_flex::block::{compress_into, decompress_into, get_maximum_output_size};

use crate::{Frame, Rect};

/// Pictures are stored in pieces of this many bytes, about 17 rows at 1080p. Smaller pieces
/// compress slower, and larger ones store more again when little has changed.
const PIECE: usize = 128 * 1024;

/// How far ahead of `now` a capture time may be. A frame beyond this has a wrong time, and would
/// take up memory until that time comes.
const MAX_AHEAD: Duration = Duration::from_secs(1);

/// Holds frames until their delay is over, within a fixed amount of memory.
///
/// A frame is a list of compressed pieces. Pieces that didn't change since the frame before are
/// shared with it, so a still screen costs little time and memory. No frame needs another one to
/// be unpacked.
pub struct DelayBuffer {
    delay: Duration,
    max_bytes: usize,
    /// In the order they were pushed, which isn't always the order they were captured.
    held: Vec<HeldFrame>,
    /// The pixels of the last frame in `held`, to find out what changed. Empty when that frame
    /// has left or was too large to keep a second time.
    last_pixels: Vec<u8>,
    /// Bytes used by `held`. Together with `last_pixels` this stays within `max_bytes`.
    held_bytes: usize,
    /// How long until recent frames have paid for their memory. See [`Self::push`].
    owed: Duration,
    last_captured: Option<Instant>,
    scratch: Vec<u8>,
}

/// A frame in compressed pieces.
pub struct HeldFrame {
    captured: Instant,
    width: u32,
    height: u32,
    desktop: Rect,
    pixel_bytes: usize,
    pieces: Vec<Arc<[u8]>>,
}

impl DelayBuffer {
    pub fn new(delay: Duration, max_bytes: usize) -> Self {
        Self {
            delay,
            max_bytes,
            held: Vec::new(),
            last_pixels: Vec::new(),
            held_bytes: 0,
            owed: Duration::ZERO,
            last_captured: None,
            scratch: vec![0; get_maximum_output_size(PIECE)],
        }
    }

    /// Adds a frame. When memory is full the frame is dropped, so the video loses smoothness
    /// but never its delay.
    ///
    /// Returns the parts of the desktop where this frame looks different from the one before. What
    /// a dropped frame changed is found with the next one.
    ///
    /// Dropping frames only once memory is full would keep the start of every delay and lose the
    /// rest. So a stored frame costs time in proportion to what it changed, at the rate that
    /// fills the memory in one delay. Frames that come before that time has passed are dropped.
    pub fn push(&mut self, frame: Frame) -> Vec<Rect> {
        if let Some(last) = self.last_captured.replace(frame.captured) {
            let passed = frame.captured.saturating_duration_since(last);
            self.owed = self.owed.saturating_sub(passed);
        }
        if self.held.is_empty() {
            self.owed = Duration::ZERO;
        }
        // Lets short bursts through whole, such as a window animation.
        let burst = self.delay / 8;
        if self.owed > burst {
            return Vec::new();
        }

        let pixel_bytes = frame.pixels.len();
        // Otherwise a frame that doesn't compress might not fit next to its own pixels.
        let keep_pixels = pixel_bytes <= self.max_bytes / 3;
        let limit = self.max_bytes - if keep_pixels { pixel_bytes } else { 0 };

        let mut held = HeldFrame {
            captured: frame.captured,
            width: frame.width,
            height: frame.height,
            desktop: frame.desktop,
            pixel_bytes,
            pieces: Vec::with_capacity(pixel_bytes.div_ceil(PIECE)),
        };
        let mut added = held.list_bytes();
        let mut shared = 0;
        let mut changed = Vec::new();
        let last = self
            .held
            .last()
            .filter(|_| self.last_pixels.len() == pixel_bytes);
        for (i, pixels) in frame.pixels.chunks(PIECE).enumerate() {
            let start = i * PIECE;
            if let Some(last) = last
                && self.last_pixels[start..start + pixels.len()] == *pixels
            {
                shared += last.pieces[i].len();
                held.pieces.push(Arc::clone(&last.pieces[i]));
                continue;
            }
            changed.push(start..start + pixels.len());
            let Ok(len) = compress_into(pixels, &mut self.scratch) else {
                return Vec::new();
            };
            added += len;
            if self.held_bytes + added > limit {
                return Vec::new();
            }
            held.pieces.push(Arc::from(&self.scratch[..len]));
        }
        if self.held_bytes + added > limit {
            return Vec::new();
        }
        let changed = if last.is_some() {
            differences(&self.last_pixels, &frame, &changed)
        } else {
            vec![frame.desktop]
        };

        // Two pictures are always in memory: the newest, and the one about to leave. The rest is
        // for the pieces replaced in between, which stay until the frames before have left.
        let budget = limit.saturating_sub(2 * (shared + added)).max(1);
        let replaced = self.held.last().map_or(0, HeldFrame::piece_bytes) - shared;
        let share = (replaced as f64 / budget as f64).min(1.0);
        // The burst has to fit as well.
        self.owed += (self.delay + burst).mul_f64(share);

        self.held_bytes += added;
        self.held.push(held);
        self.last_pixels = if keep_pixels {
            frame.pixels
        } else {
            Vec::new()
        };
        changed
    }

    /// The newest frame whose delay is over at `now`. Older ones are dropped.
    ///
    /// Frames captured more than a second after `now` are dropped too, because their time can't
    /// be right.
    pub fn pop_ready(&mut self, now: Instant) -> Option<Frame> {
        let delay = self.delay;
        let ready = |held: &HeldFrame| {
            now.checked_duration_since(held.captured)
                .is_some_and(|age| age >= delay)
        };
        let leaves = |held: &HeldFrame| {
            ready(held) || held.captured.saturating_duration_since(now) > MAX_AHEAD
        };

        if self.held.last().is_some_and(leaves) {
            self.last_pixels = Vec::new();
        }
        let leaving: Vec<HeldFrame> = self.held.extract_if(.., |held| leaves(held)).collect();
        let frame = leaving
            .iter()
            .filter(|held| ready(held))
            .max_by_key(|held| held.captured)
            .and_then(HeldFrame::unpack);
        for held in leaving {
            self.held_bytes -= held.list_bytes();
            for piece in held.pieces {
                if Arc::strong_count(&piece) == 1 {
                    self.held_bytes -= piece.len();
                }
            }
        }
        frame
    }

    /// When each of the frames still held was captured.
    pub fn times(&self) -> impl DoubleEndedIterator<Item = Instant> {
        self.held.iter().map(|held| held.captured)
    }

    /// A copy of the frame captured at `captured`, if it is still held.
    pub fn peek(&self, captured: Instant) -> Option<HeldFrame> {
        let held = self.held.iter().find(|held| held.captured == captured)?;
        Some(HeldFrame {
            // Shared pieces would count as memory that is still in use here.
            pieces: held
                .pieces
                .iter()
                .map(|piece| Arc::from(&piece[..]))
                .collect(),
            ..*held
        })
    }

    /// When the oldest frame still held was captured.
    pub fn oldest(&self) -> Option<Instant> {
        self.held.iter().map(|held| held.captured).min()
    }

    pub fn clear(&mut self) {
        self.held.clear();
        self.last_pixels = Vec::new();
        self.held_bytes = 0;
        self.owed = Duration::ZERO;
        self.last_captured = None;
    }
}

impl HeldFrame {
    /// Memory used besides the pieces. Counted so that frames without changes can't pile up for
    /// free when nobody takes them out.
    fn list_bytes(&self) -> usize {
        size_of::<Self>() + self.pixel_bytes.div_ceil(PIECE) * size_of::<Arc<[u8]>>()
    }

    fn piece_bytes(&self) -> usize {
        self.pieces.iter().map(|piece| piece.len()).sum()
    }

    pub fn captured(&self) -> Instant {
        self.captured
    }

    /// `None` when a piece is damaged, because a picture with a hole in it must not be shown.
    pub fn unpack(&self) -> Option<Frame> {
        let mut pixels = vec![0; self.pixel_bytes];
        for (piece, out) in self.pieces.iter().zip(pixels.chunks_mut(PIECE)) {
            if decompress_into(piece, out).ok()? != out.len() {
                return None;
            }
        }
        Some(Frame {
            captured: self.captured,
            width: self.width,
            height: self.height,
            desktop: self.desktop,
            pixels,
        })
    }
}

/// Where a picture differs from the one before, in tiles. `changed` holds the bytes to compare.
fn differences(before: &[u8], frame: &Frame, changed: &[Range<usize>]) -> Vec<Rect> {
    /// In pixels.
    const TILE: (usize, usize) = (32, 16);
    let row = frame.width as usize * 4;
    if row == 0 {
        return Vec::new();
    }
    let scale = (
        frame.desktop.w / f64::from(frame.width),
        frame.desktop.h / f64::from(frame.height),
    );
    let mut bands: Vec<usize> = changed
        .iter()
        .flat_map(|bytes| bytes.start / row / TILE.1..=(bytes.end - 1) / row / TILE.1)
        .collect();
    bands.dedup();

    let mut found: Vec<Rect> = Vec::new();
    for band in bands {
        let mut differs = vec![false; (frame.width as usize).div_ceil(TILE.0)];
        let rows = band * TILE.1..((band + 1) * TILE.1).min(frame.height as usize);
        for y in rows.clone() {
            let bytes = y * row..(y + 1) * row;
            let (old, new) = (&before[bytes.clone()], &frame.pixels[bytes]);
            if old == new {
                continue;
            }
            let tiles = old.chunks(4 * TILE.0).zip(new.chunks(4 * TILE.0));
            for (differs, (old, new)) in differs.iter_mut().zip(tiles) {
                *differs |= old != new;
            }
        }
        let mut tile = 0;
        for run in differs.chunk_by(|a, b| a == b) {
            let columns = tile * TILE.0..((tile + run.len()) * TILE.0).min(frame.width as usize);
            tile += run.len();
            if !run[0] {
                continue;
            }
            let part = Rect::new(
                frame.desktop.x + columns.start as f64 * scale.0,
                frame.desktop.y + rows.start as f64 * scale.1,
                columns.len() as f64 * scale.0,
                rows.len() as f64 * scale.1,
            );
            let above = found
                .iter_mut()
                .find(|above| above.x == part.x && above.w == part.w && above.bottom() == part.y);
            match above {
                Some(above) => above.h += part.h,
                None => found.push(part),
            }
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    const DELAY: Duration = Duration::from_secs(2);

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    /// Leaves room to go back in time.
    fn start() -> Instant {
        Instant::now() + Duration::from_secs(24 * 3600)
    }

    /// Pixels that can't be compressed, different for each seed.
    fn noise(seed: u64, bytes: usize) -> Vec<u8> {
        let mut x = (seed + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        let mut pixels = Vec::with_capacity(bytes + 8);
        while pixels.len() < bytes {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            pixels.extend_from_slice(&x.to_le_bytes());
        }
        pixels.truncate(bytes);
        pixels
    }

    fn frame(captured: Instant, pixels: Vec<u8>) -> Frame {
        Frame {
            captured,
            width: (pixels.len() / 4) as u32,
            height: 1,
            desktop: Rect::new(-10.0, 0.0, 640.0, 1.0),
            pixels,
        }
    }

    #[test]
    fn a_frame_waits_for_its_whole_delay() {
        let t = start();
        let mut buffer = DelayBuffer::new(DELAY, 1_000_000);
        buffer.push(frame(t, noise(1, 4_000)));

        assert!(
            buffer
                .pop_ready(t + DELAY - Duration::from_nanos(1))
                .is_none()
        );
        let shown = buffer.pop_ready(t + DELAY).unwrap();
        assert_eq!(shown.captured, t);
        assert_eq!((shown.width, shown.height), (1_000, 1));
        assert_eq!(shown.desktop, Rect::new(-10.0, 0.0, 640.0, 1.0));
        assert!(shown.pixels == noise(1, 4_000));
    }

    #[test]
    fn a_frame_tells_what_it_changed() {
        let t = start();
        let picture = |changed: &[(usize, usize)]| {
            let mut pixels = vec![9; 100 * 80 * 4];
            for (x, y) in changed {
                pixels[4 * (y * 100 + x)] = 0;
            }
            Frame {
                captured: t,
                width: 100,
                height: 80,
                // Half as many pixels as on the desktop.
                desktop: Rect::new(-200.0, 50.0, 200.0, 160.0),
                pixels,
            }
        };
        let mut buffer = DelayBuffer::new(DELAY, 1_000_000);
        let everything = Rect::new(-200.0, 50.0, 200.0, 160.0);
        assert_eq!(buffer.push(picture(&[])), [everything]);
        assert_eq!(buffer.push(picture(&[])), []);
        // Two rows of tiles below each other, and the narrow tile at the right edge.
        let changed = [(33, 20), (40, 47), (99, 0)];
        assert_eq!(
            buffer.push(picture(&changed)),
            [
                Rect::new(-8.0, 50.0, 8.0, 32.0),
                Rect::new(-136.0, 82.0, 64.0, 64.0),
            ]
        );
    }

    #[test]
    fn the_newest_ready_frame_replaces_older_ones() {
        let t = start();
        let mut buffer = DelayBuffer::new(DELAY, 1_000_000);
        for at in [0, 10, 20] {
            buffer.push(frame(t + ms(at), noise(at, 4_000)));
        }
        assert_eq!(buffer.oldest(), Some(t));

        let shown = buffer.pop_ready(t + DELAY + ms(10)).unwrap();
        assert_eq!(shown.captured, t + ms(10));
        assert_eq!(buffer.oldest(), Some(t + ms(20)));
        assert!(buffer.pop_ready(t + DELAY + ms(19)).is_none());
        assert!(buffer.pop_ready(t + DELAY + ms(20)).is_some());
        assert_eq!(buffer.oldest(), None);
    }

    #[test]
    fn frames_with_parts_in_common_come_back_exactly() {
        let t = start();
        let first = noise(1, 400_000);
        let mut middle = first.clone();
        middle[200_000] ^= 1;
        let mut end = first.clone();
        end[399_999] ^= 1;
        let pictures = [
            first.clone(),
            middle,
            end,
            first,
            noise(2, 300_000),
            noise(2, 400_000),
        ];

        // Taking out every frame, and only every third, so frames lose the ones they build on.
        for step in [1, 3] {
            let mut buffer = DelayBuffer::new(DELAY, 100_000_000);
            for (i, pixels) in pictures.iter().enumerate() {
                buffer.push(frame(t + ms(33 * i as u64), pixels.clone()));
            }
            for i in (step - 1..pictures.len()).step_by(step) {
                let shown = buffer.pop_ready(t + DELAY + ms(33 * i as u64)).unwrap();
                assert!(shown.pixels == pictures[i], "frame {i}, step {step}");
            }
        }
    }

    #[test]
    fn a_still_screen_needs_no_more_memory_over_time() {
        let t = start();
        let picture = noise(1, 300_000);
        // Room for four copies, and two seconds have sixty frames.
        let mut buffer = DelayBuffer::new(DELAY, 1_200_000);
        for i in 0..60 {
            buffer.push(frame(t + ms(33 * i), picture.clone()));
        }
        for i in 0..60 {
            let shown = buffer.pop_ready(t + DELAY + ms(33 * i)).unwrap();
            assert_eq!(shown.captured, t + ms(33 * i));
            assert!(shown.pixels == picture);
        }
    }

    #[test]
    fn frames_are_dropped_evenly_when_memory_is_short() {
        let t = start();
        // Room for 32 frames, and two seconds have sixty.
        let mut buffer = DelayBuffer::new(DELAY, 3_200_000);
        let mut shown = Vec::new();
        for i in 0..300 {
            let now = t + ms(33 * i);
            if i < 240 {
                buffer.push(frame(now, noise(i, 100_000)));
            }
            shown.extend(buffer.pop_ready(now).map(|frame| frame.captured));
        }

        // At least ten a second, and never a pause of more than four frames.
        assert!(shown.len() >= 80, "{} frames", shown.len());
        assert!(shown[0] == t && shown[shown.len() - 1] >= t + ms(33 * 235));
        for pair in shown.windows(2) {
            assert!(pair[1] - pair[0] <= ms(33 * 4), "{:?}", pair[1] - pair[0]);
        }
    }

    #[test]
    fn memory_stays_within_the_limit_when_no_frame_is_taken_out() {
        let t = start();
        let mut buffer = DelayBuffer::new(DELAY, 3_200_000);
        for i in 0..100 {
            buffer.push(frame(t + ms(100 * i), noise(i, 100_000)));
        }
        // At most 32 frames fit, so the last one held is number 31 or earlier.
        let last = buffer.pop_ready(t + DELAY + ms(9_900)).unwrap();
        assert!(last.captured <= t + ms(3_100));

        buffer.push(frame(t + ms(10_000), noise(100, 100_000)));
        assert_eq!(buffer.oldest(), Some(t + ms(10_000)));
    }

    #[test]
    fn a_frame_larger_than_the_limit_does_not_stop_the_next_ones() {
        let t = start();
        let mut buffer = DelayBuffer::new(DELAY, 1_000_000);
        buffer.push(frame(t, noise(1, 1_100_000)));
        assert_eq!(buffer.oldest(), None);

        // Fits only when nothing else is held, and then only without a second copy.
        buffer.push(frame(t + ms(33), noise(2, 900_000)));
        assert!(buffer.pop_ready(t + ms(33) + DELAY).is_some());

        // Larger than the limit, but not once it is compressed.
        buffer.push(frame(t + ms(4_000), vec![7; 2_000_000]));
        let shown = buffer.pop_ready(t + ms(4_000) + DELAY).unwrap();
        assert!(shown.pixels == vec![7; 2_000_000]);
    }

    #[test]
    fn frames_out_of_order_keep_their_own_delay_and_picture() {
        let t = start();
        let mut buffer = DelayBuffer::new(DELAY, 1_000_000);
        buffer.push(frame(t + ms(33), noise(1, 4_000)));
        buffer.push(frame(t, noise(0, 4_000)));
        assert_eq!(buffer.oldest(), Some(t));

        let shown = buffer.pop_ready(t + DELAY).unwrap();
        assert_eq!(shown.captured, t);
        assert!(shown.pixels == noise(0, 4_000));

        // The same picture as the frame that just left, while a different one is still held.
        buffer.push(frame(t + ms(66), noise(0, 4_000)));
        for (at, seed) in [(33, 1), (66, 0)] {
            let shown = buffer.pop_ready(t + DELAY + ms(at)).unwrap();
            assert_eq!(shown.captured, t + ms(at));
            assert!(shown.pixels == noise(seed, 4_000));
        }
    }

    #[test]
    fn a_jump_of_the_capture_clock_does_not_block_later_frames() {
        let hour = Duration::from_secs(3600);
        let t = start();
        // Room for four frames next to the last one's pixels.
        let mut buffer = DelayBuffer::new(DELAY, 550_000);
        for i in 0..8 {
            buffer.push(frame(t + hour + ms(500 * i), noise(i, 100_000)));
        }
        assert!(buffer.pop_ready(t).is_none());
        assert_eq!(buffer.oldest(), None);

        // Back from the future, then an hour into the past.
        for from in [t, t - hour] {
            buffer.push(frame(from, noise(10, 100_000)));
            buffer.push(frame(from + ms(1_000), noise(11, 100_000)));
            assert!(buffer.pop_ready(from + DELAY - ms(1)).is_none());
            for at in [0, 1_000] {
                let shown = buffer.pop_ready(from + DELAY + ms(at)).unwrap();
                assert_eq!(shown.captured, from + ms(at));
            }
        }
    }

    #[test]
    fn a_frame_from_slightly_ahead_waits_even_without_a_delay() {
        let t = start();
        let mut buffer = DelayBuffer::new(Duration::ZERO, 1_000_000);
        buffer.push(frame(t + ms(5), noise(1, 4_000)));
        assert!(buffer.pop_ready(t).is_none());
        assert!(buffer.pop_ready(t + ms(5)).is_some());
    }

    #[test]
    fn clear_makes_room_for_new_frames() {
        let t = start();
        let mut buffer = DelayBuffer::new(DELAY, 1_000_000);
        buffer.push(frame(t, noise(1, 900_000)));
        buffer.clear();
        assert_eq!(buffer.oldest(), None);
        assert!(buffer.pop_ready(t + DELAY).is_none());

        // Two of these don't fit.
        buffer.push(frame(t + ms(33), noise(2, 900_000)));
        let shown = buffer.pop_ready(t + ms(33) + DELAY).unwrap();
        assert!(shown.pixels == noise(2, 900_000));
    }
}
