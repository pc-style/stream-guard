//! Writes protected frames to an MP4 file.

mod encoder;
mod mp4;
mod picture;

use std::{
    fs::{self, File},
    io, iter,
    path::Path,
    sync::mpsc::{self, Receiver, SyncSender, TrySendError},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use pii_guard_core::Frame;

use crate::{
    encoder::Encoder,
    mp4::{Mp4, TICKS_PER_SECOND},
    picture::Picture,
};

/// How many pictures may wait for the encoder, which rides out a few slow ones. Each takes 3 MB
/// at 1080p and 12 MB at 4K.
const QUEUE: usize = 4;

/// Records frames to an MP4 file with H.264 video.
///
/// The video has the size of the first frame. A frame larger than H.264 allows, which is about
/// 4096x2304, is scaled down, and later frames of another size are scaled to fit.
pub struct Recorder {
    queue: SyncSender<Message>,
    /// `None` once its result has been reported.
    writer: Option<JoinHandle<io::Result<()>>>,
    /// The newest picture, when the queue had no room for it.
    waiting: Option<Message>,
    /// When the first frame was captured.
    start: Option<Instant>,
    /// The newest frame's place in the video, and when it was pushed.
    newest: Option<(u64, Instant)>,
}

enum Message {
    Show(u64, Picture),
    /// The recording ends at this time.
    End(u64),
}

impl Recorder {
    /// Creates the file at `path`. `fps` is the highest frame rate to expect.
    ///
    /// Fails with [`io::ErrorKind::AlreadyExists`] rather than replace a file. To replace one,
    /// remove it first.
    pub fn start(path: &Path, fps: u32) -> io::Result<Self> {
        let file = File::create_new(path)?;
        let path = path.to_owned();
        let (queue, messages) = mpsc::sync_channel(QUEUE);
        let writer = thread::Builder::new()
            .name("recorder".into())
            .spawn(move || {
                let result = write(file, fps.max(1), messages);
                if fs::metadata(&path).is_ok_and(|file| file.len() == 0) {
                    // Nothing was recorded, and an empty file doesn't open in any player.
                    let _ = fs::remove_file(&path);
                }
                result
            })?;
        Ok(Self {
            queue,
            writer: Some(writer),
            waiting: None,
            start: None,
            newest: None,
        })
    }

    /// Adds a frame, timed by when it was captured.
    ///
    /// This converts the frame's colours and returns; another thread encodes and writes it. When
    /// that thread falls behind, frames in between are left out and the ones before them stay on
    /// screen longer, so the video keeps real time.
    ///
    /// An error about writing, such as a full disk, is reported by a later call. What was written
    /// before it still plays.
    pub fn push(&mut self, frame: &Frame) -> io::Result<()> {
        let picture = Picture::new(frame)?;
        let start = *self.start.get_or_insert(frame.captured);
        let mut time = ticks(frame.captured.saturating_duration_since(start));
        if let Some((newest, _)) = self.newest {
            // Two pictures can't share a time, and the later one is the one to keep showing.
            time = time.max(newest + 1);
        }
        self.newest = Some((time, Instant::now()));

        for message in self
            .waiting
            .take()
            .into_iter()
            .chain([Message::Show(time, picture)])
        {
            // If the older one still doesn't fit, the newer one replaces it.
            self.waiting = None;
            match self.queue.try_send(message) {
                Ok(()) => {}
                Err(TrySendError::Full(message)) => self.waiting = Some(message),
                Err(TrySendError::Disconnected(_)) => return self.result(),
            }
        }
        Ok(())
    }

    /// Finishes the file and waits until it is on the disk.
    ///
    /// The last frame lasts until now, because it was on screen until now. Fails if no frame was
    /// added, and leaves no file in that case.
    ///
    /// A recording that ends without this, for example in a crash, still plays in browsers and
    /// most players up to about its last frame, but some video editors can't open it.
    pub fn finish(mut self) -> io::Result<()> {
        let end = self
            .newest
            .map_or(0, |(time, pushed)| time + ticks(pushed.elapsed()));
        for message in self.waiting.take().into_iter().chain([Message::End(end)]) {
            // This only fails when the writer has stopped, and then its result says why.
            let _ = self.queue.send(message);
        }
        self.result()
    }

    /// Waits for the writer and returns how it went.
    fn result(&mut self) -> io::Result<()> {
        let Some(writer) = self.writer.take() else {
            return Err(io::Error::other("the recording has already failed"));
        };
        writer
            .join()
            .unwrap_or_else(|_| Err(io::Error::other("the recorder stopped working")))
    }
}

fn ticks(time: Duration) -> u64 {
    (time.as_secs_f64() * TICKS_PER_SECOND as f64).round() as u64
}

/// Encodes and writes pictures until the recording ends.
fn write(file: File, fps: u32, messages: Receiver<Message>) -> io::Result<()> {
    let Ok(Message::Show(start, first)) = messages.recv() else {
        return Err(io::Error::other("there were no frames to record"));
    };
    let size = first.video_size();
    let mut encoder = Encoder::new(size, fps)?;
    let mut mp4 = Mp4::new(file, size);
    let mut newest = start;
    let mut end = 0;

    for message in iter::once(Message::Show(start, first)).chain(messages) {
        let (time, picture) = match message {
            Message::Show(time, picture) => (time, picture.fit(size)?),
            Message::End(time) => {
                end = time;
                break;
            }
        };
        newest = time;
        encoder.encode(&picture, time * 1000 / TICKS_PER_SECOND, |unit| {
            mp4.add_unit(unit)
        })?;
        mp4.end_picture(time)?;
    }
    let one_frame = TICKS_PER_SECOND / u64::from(fps);
    mp4.finish(end.max(newest + one_frame))
}
