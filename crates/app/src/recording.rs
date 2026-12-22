//! Writes the protected picture to a video while the user wants one.

use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::{
        Arc,
        mpsc::{self, Receiver, SyncSender},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use directories::UserDirs;
use pii_guard_core::Frame;
use pii_guard_record::Recorder;

/// How many frames may wait for the encoder. A video that can't be written fast enough loses
/// frames, because waiting for it would hold up the protection.
const QUEUE: usize = 4;

pub struct Recording {
    frames: SyncSender<Arc<Frame>>,
    writer: JoinHandle<()>,
    /// When the first frame went into the video.
    began: Option<Instant>,
}

/// The finished video, or why there is none.
pub type Outcome = Result<PathBuf, String>;

impl Recording {
    /// `done` is called on another thread once the video is complete, or can't go on.
    pub fn start(fps: u32, done: impl FnOnce(Outcome) + Send + 'static) -> Result<Self, String> {
        let (frames, waiting) = mpsc::sync_channel(QUEUE);
        let writer = thread::Builder::new()
            .name("recording".into())
            .spawn(move || done(write(fps, waiting).map_err(problem)))
            .map_err(problem)?;
        Ok(Self {
            frames,
            writer,
            began: None,
        })
    }

    /// Adds a frame, unless `is_filler` says that nothing was captured yet when it was made.
    pub fn add(&mut self, frame: &Arc<Frame>, is_filler: bool) {
        // Later on, filler keeps the picture covered while new settings take effect. Without it
        // the video would go on showing the last frame that was checked with the old ones.
        if is_filler && self.began.is_none() {
            return;
        }
        self.began.get_or_insert_with(Instant::now);
        // Also fails after an error, which the writer has reported.
        let _ = self.frames.try_send(frame.clone());
    }

    pub fn length(&self) -> Duration {
        self.began.map_or(Duration::ZERO, |began| began.elapsed())
    }

    /// Ends the video. It is complete when the returned thread is done.
    pub fn finish(self) -> JoinHandle<()> {
        self.writer
    }
}

fn write(fps: u32, frames: Receiver<Arc<Frame>>) -> io::Result<PathBuf> {
    let folder = folder()?;
    fs::create_dir_all(&folder)?;
    let (path, mut recorder) = create(&folder, fps)?;
    for frame in frames {
        recorder.push(&frame)?;
    }
    recorder.finish()?;
    Ok(path)
}

/// Where the user keeps videos.
pub fn folder() -> io::Result<PathBuf> {
    let dirs = UserDirs::new()
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "this user has no home folder"))?;
    // Some Linux desktops don't set one.
    let videos = dirs.video_dir().map(Path::to_owned);
    Ok(videos.unwrap_or_else(|| dirs.home_dir().join("Videos")))
}

/// Creates a file named after the current time.
fn create(folder: &Path, fps: u32) -> io::Result<(PathBuf, Recorder)> {
    // Windows doesn't allow colons in names.
    let name = chrono::Local::now().format("PII Guard %Y-%m-%d %H.%M.%S");
    let mut path = folder.join(format!("{name}.mp4"));
    for number in 2.. {
        match Recorder::start(&path, fps) {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists && number < 100 => {
                path = folder.join(format!("{name} {number}.mp4"));
            }
            result => return Ok((path, result?)),
        }
    }
    unreachable!("the last attempt returns")
}

fn problem(e: io::Error) -> String {
    format!("The video can’t be written: {e}")
}
