//! Records made-up frames and reads the files back with another MP4 reader and an H.264 decoder.

use std::{
    env, fs, io,
    path::{Path, PathBuf},
    process, thread,
    time::{Duration, Instant},
};

use openh264::{decoder::Decoder, formats::YUVSource};
use pii_guard_core::{Frame, Rect};
use pii_guard_record::Recorder;
use re_mp4::{Mp4, StsdBoxContent};

const WHITE: [u8; 3] = [255, 255, 255];
const BLACK: [u8; 3] = [0, 0, 0];

/// A path for one test's recording, which is removed afterwards.
struct Output(PathBuf);

impl Output {
    fn new(name: &str) -> Self {
        let path = env::temp_dir().join(format!("pii-guard-record-{}-{name}.mp4", process::id()));
        let _ = fs::remove_file(&path);
        Self(path)
    }

    fn read(&self) -> Video {
        Video::read(&fs::read(&self.0).unwrap()).unwrap()
    }
}

impl Drop for Output {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// What a player sees.
struct Video {
    in_fragments: bool,
    size: (usize, usize),
    pictures: Vec<Picture>,
}

struct Picture {
    /// In milliseconds.
    start: i64,
    duration: u64,
    is_key: bool,
    width: usize,
    luma: Vec<u8>,
    blue: Vec<u8>,
    red: Vec<u8>,
}

impl Picture {
    /// Brightness, blue and red at a place in the picture.
    fn at(&self, x: usize, y: usize) -> [u8; 3] {
        let chroma = y / 2 * (self.width / 2) + x / 2;
        [
            self.luma[y * self.width + x],
            self.blue[chroma],
            self.red[chroma],
        ]
    }
}

impl Video {
    /// `None` if there is no index yet.
    fn read(bytes: &[u8]) -> Option<Self> {
        let mp4 = Mp4::read_bytes(bytes).ok()?;
        let track = mp4.tracks().values().next()?;
        let trak = track.trak(&mp4);
        let StsdBoxContent::Avc1(avc1) = &trak.mdia.minf.stbl.stsd.contents else {
            panic!("the video isn't H.264");
        };
        let parameters = avc1.avcc.sequence_parameter_sets.iter();
        let parameters = parameters.chain(&avc1.avcc.picture_parameter_sets);
        let mut stream = Vec::new();
        for unit in parameters {
            stream.extend([0, 0, 0, 1]);
            stream.extend(&unit.bytes);
        }

        let mut decoder = Decoder::new().unwrap();
        let mut pictures = Vec::new();
        for sample in &track.samples {
            let Some(mut units) = bytes.get(sample.byte_range()) else {
                // The end of the file is missing.
                break;
            };
            while let Some((length, rest)) = units.split_first_chunk() {
                let (unit, rest) = rest.split_at(u32::from_be_bytes(*length) as usize);
                stream.extend([0, 0, 0, 1]);
                stream.extend(unit);
                units = rest;
            }
            let decoded = decoder
                .decode(&stream)
                .unwrap()
                .expect("each sample is a picture");
            stream.clear();
            let (width, height) = decoded.dimensions();
            let strides = decoded.strides();
            let plane = |bytes: &[u8], stride: usize, width: usize, height: usize| {
                bytes
                    .chunks(stride)
                    .take(height)
                    .flat_map(|row| &row[..width])
                    .copied()
                    .collect()
            };
            pictures.push(Picture {
                start: sample.decode_timestamp * 1000 / track.timescale as i64,
                duration: sample.duration * 1000 / track.timescale,
                is_key: sample.is_sync,
                width,
                luma: plane(decoded.y(), strides.0, width, height),
                blue: plane(decoded.u(), strides.1, width / 2, height / 2),
                red: plane(decoded.v(), strides.2, width / 2, height / 2),
            });
        }
        Some(Self {
            in_fragments: !mp4.moofs.is_empty(),
            size: (track.width.into(), track.height.into()),
            pictures,
        })
    }
}

fn frame(captured: Instant, width: u32, height: u32, color: impl Fn(u32, u32) -> [u8; 3]) -> Frame {
    let places = (0..height).flat_map(|y| (0..width).map(move |x| (x, y)));
    let pixels = places.flat_map(|(x, y)| {
        let [r, g, b] = color(x, y);
        [b, g, r, 255]
    });
    let desktop = Rect::new(0.0, 0.0, width.into(), height.into());
    Frame {
        captured,
        width,
        height,
        desktop,
        pixels: pixels.collect(),
    }
}

#[track_caller]
fn assert_close(actual: [u8; 3], expected: [u8; 3]) {
    let close = actual.iter().zip(expected).all(|(a, b)| a.abs_diff(b) <= 2);
    assert!(close, "{actual:?} is not close to {expected:?}");
}

fn wait_for(path: &Path, pictures: usize) -> Vec<u8> {
    let start = Instant::now();
    loop {
        let bytes = fs::read(path).unwrap();
        if Video::read(&bytes).is_some_and(|video| video.pictures.len() >= pictures) {
            return bytes;
        }
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "the pictures were not written"
        );
        thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn frames_are_shown_when_they_were_captured() {
    let output = Output::new("times");
    let start = Instant::now();
    let mut recorder = Recorder::start(&output.0, 20).unwrap();
    for (i, millis) in [0, 40, 90, 300, 1000].into_iter().enumerate() {
        let captured = start + Duration::from_millis(millis);
        let grey = [i as u8 * 50; 3];
        recorder
            .push(&frame(captured, 320, 180, |_, _| grey))
            .unwrap();
    }
    recorder.finish().unwrap();

    let video = output.read();
    // An ordinary MP4, because many editors can't open one in fragments.
    assert!(!video.in_fragments);
    let starts: Vec<_> = video.pictures.iter().map(|picture| picture.start).collect();
    assert_eq!(starts, [0, 40, 90, 300, 1000]);
    let durations: Vec<_> = video
        .pictures
        .iter()
        .map(|picture| picture.duration)
        .collect();
    assert_eq!(durations[..4], [40, 50, 210, 700]);
    // At least one frame at 20 per second.
    assert!(durations[4] >= 50);
    let keys: Vec<_> = video
        .pictures
        .iter()
        .map(|picture| picture.is_key)
        .collect();
    assert_eq!(keys, [true, false, false, false, false]);
    // 16 + 219 * 50 / 255 and 16 + 219 * 200 / 255.
    assert_close(video.pictures[1].at(160, 90), [59, 128, 128]);
    assert_close(video.pictures[4].at(160, 90), [188, 128, 128]);
}

#[test]
fn a_long_recording_has_several_key_frames() {
    let output = Output::new("keys");
    let start = Instant::now();
    // At 1 frame per second, there is a key frame every 4 frames.
    let mut recorder = Recorder::start(&output.0, 1).unwrap();
    for i in 0..9 {
        let shade = [i as u8 * 25; 3];
        recorder
            .push(&frame(start + Duration::from_secs(i), 64, 64, |_, _| shade))
            .unwrap();
        // Slow enough that none is left out.
        thread::sleep(Duration::from_millis(50));
    }
    recorder.finish().unwrap();

    let video = output.read();
    assert_eq!(video.pictures.len(), 9);
    for key in [0, 4, 8] {
        assert!(video.pictures[key].is_key);
    }
    // 16 + 219 * 200 / 255.
    assert_close(video.pictures[8].at(32, 32), [188, 128, 128]);
}

#[test]
fn colors_use_the_matrix_the_file_names() {
    let output = Output::new("colors");
    let mut recorder = Recorder::start(&output.0, 30).unwrap();
    let colors = [[255, 0, 0], [0, 255, 0], [0, 0, 255], WHITE, BLACK];
    let picture = frame(Instant::now(), 320, 64, |x, _| colors[x as usize / 64]);
    recorder.push(&picture).unwrap();
    recorder.finish().unwrap();

    // BT.709, limited range. For red, brightness is 16 + 219 * 0.2126, the blue difference is
    // 128 - 224 * 0.2126 / 1.8556 and the red one is 128 + 224 / 2.
    let expected = [
        [63, 102, 240],
        [173, 42, 26],
        [32, 240, 118],
        [235, 128, 128],
        [16, 128, 128],
    ];
    let video = output.read();
    for (i, expected) in expected.into_iter().enumerate() {
        assert_close(video.pictures[0].at(i * 64 + 32, 32), expected);
    }
}

#[test]
fn a_frame_of_another_size_is_fitted_into_the_video() {
    let output = Output::new("sizes");
    let start = Instant::now();
    let mut recorder = Recorder::start(&output.0, 30).unwrap();
    // An odd size loses its last row and column.
    recorder
        .push(&frame(start, 321, 181, |_, _| WHITE))
        .unwrap();
    // Twice as high and half as wide: scaled to 40x180 in the middle, from x = 140 to 180.
    let halves = |_, y| if y < 180 { WHITE } else { BLACK };
    recorder
        .push(&frame(start + Duration::from_millis(100), 80, 360, halves))
        .unwrap();
    recorder.finish().unwrap();

    let video = output.read();
    assert_eq!(video.size, (320, 180));
    let [first, second] = &video.pictures[..] else {
        panic!("{} pictures", video.pictures.len());
    };
    assert_close(first.at(319, 179), [235, 128, 128]);
    assert_close(second.at(130, 45), [16, 128, 128]);
    assert_close(second.at(150, 45), [235, 128, 128]);
    assert_close(second.at(150, 135), [16, 128, 128]);
    assert_close(second.at(190, 45), [16, 128, 128]);
}

#[test]
fn an_unfinished_recording_plays() {
    let output = Output::new("unfinished");
    let start = Instant::now();
    let mut recorder = Recorder::start(&output.0, 30).unwrap();
    for i in 0..5 {
        let grey = [i as u8 * 50; 3];
        let captured = start + Duration::from_millis(i * 100);
        recorder
            .push(&frame(captured, 320, 180, |_, _| grey))
            .unwrap();
    }
    // The last frame has to wait until it is known how long it lasts.
    let crashed = wait_for(&output.0, 4);
    let cut = Video::read(&crashed[..crashed.len() - 1]).unwrap();
    assert_eq!(cut.pictures.len(), 3);
    assert_eq!(cut.pictures[2].start, 200);
    assert_close(cut.pictures[2].at(160, 90), [102, 128, 128]);

    drop(recorder);
    let video = Video::read(&wait_for(&output.0, 5)).unwrap();
    assert_eq!(video.pictures[4].start, 400);
}

#[test]
fn an_existing_file_is_kept() {
    let output = Output::new("existing");
    fs::write(&output.0, "keep me").unwrap();
    let error = Recorder::start(&output.0, 30).err().unwrap();
    assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
    assert_eq!(fs::read(&output.0).unwrap(), b"keep me");
}

#[test]
fn a_recording_without_frames_is_an_error_and_leaves_no_file() {
    let output = Output::new("empty");
    assert!(Recorder::start(&output.0, 30).unwrap().finish().is_err());
    assert!(!output.0.exists());
}

#[test]
fn a_frame_with_missing_pixels_is_refused() {
    let output = Output::new("missing");
    let mut recorder = Recorder::start(&output.0, 30).unwrap();
    let mut broken = frame(Instant::now(), 320, 180, |_, _| WHITE);
    broken.pixels.pop();
    assert_eq!(
        recorder.push(&broken).unwrap_err().kind(),
        io::ErrorKind::InvalidInput
    );
    // The recording goes on.
    recorder
        .push(&frame(Instant::now(), 320, 180, |_, _| WHITE))
        .unwrap();
    recorder.finish().unwrap();
    assert_eq!(output.read().pictures.len(), 1);
}
