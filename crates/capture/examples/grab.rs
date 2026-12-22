//! Captures a display for a few seconds, prints how it went and saves the last frame.
//!
//! `cargo run -p pii-guard-capture --example grab -- out.png [max height] [display id]`

use std::{
    error::Error,
    fs::File,
    io::BufWriter,
    sync::mpsc::{self, RecvTimeoutError},
    time::{Duration, Instant},
};

use pii_guard_capture::{Capture, Options, displays, has_permission, request_permission};
use pii_guard_core::Frame;

const LENGTH: Duration = Duration::from_secs(5);

fn main() -> Result<(), Box<dyn Error>> {
    let mut args = std::env::args().skip(1);
    let path = args
        .next()
        .ok_or("usage: grab <out.png> [max height] [display id]")?;
    let max_height = args.next().map_or(Ok(1080), |arg| arg.parse())?;
    let display_id = args.next();

    if !has_permission() {
        request_permission();
        return Err("allow screen recording in the system's dialog, then run this again".into());
    }
    for display in displays()? {
        println!(
            "display {:?} {:?} {:?}",
            display.id, display.name, display.desktop
        );
    }

    let options = Options {
        display_id,
        fps: 30,
        max_height,
        cursor: true,
    };
    let (sender, frames) = mpsc::channel();
    let starting = Instant::now();
    let capture = Capture::start(
        &options,
        Box::new(move |frame| {
            // The receiver is gone once the time is up.
            let _ = sender.send((Instant::now(), frame));
        }),
    )?;
    println!(
        "capturing {:?}, own windows left out: {}",
        capture.display().id,
        capture.leaves_out_own_windows()
    );

    // Starting can include the time a person takes to answer a dialog, so the clock starts here.
    let until = Instant::now() + LENGTH;
    let mut arrivals = Vec::new();
    let mut ages = Vec::new();
    let mut captured = Vec::new();
    let mut sizes = Vec::new();
    let mut last: Option<Frame> = None;
    loop {
        match frames.recv_timeout(until.saturating_duration_since(Instant::now())) {
            Ok((arrived, frame)) => {
                let frame = frame?;
                arrivals.push(arrived);
                ages.push(arrived.saturating_duration_since(frame.captured));
                captured.push(frame.captured);
                let size = (frame.width, frame.height, frame.desktop);
                if sizes.last() != Some(&size) {
                    sizes.push(size);
                }
                last = Some(frame);
            }
            Err(RecvTimeoutError::Timeout) => break,
            Err(RecvTimeoutError::Disconnected) => {
                return Err("capture ended without a reason".into());
            }
        }
    }
    drop(capture);

    let (Some(frame), [first, .., end]) = (last, arrivals.as_slice()) else {
        return Err("fewer than two frames arrived".into());
    };
    let intervals = (arrivals.len() - 1) as f64;
    println!("first frame after {:.0?}", *first - starting);
    println!(
        "{} frames, {:.1} per second",
        arrivals.len(),
        intervals / (*end - *first).as_secs_f64()
    );
    let gap = arrivals
        .windows(2)
        .map(|pair| pair[1] - pair[0])
        .max()
        .unwrap_or_default();
    println!("longest gap {gap:.1?}");
    for (width, height, desktop) in sizes {
        println!("{width}x{height} showing {desktop:?}");
    }
    ages.sort();
    println!(
        "age on arrival: {:.1?} at best, {:.1?} typical, {:.1?} at worst",
        ages[0],
        ages[ages.len() / 2],
        ages[ages.len() - 1]
    );
    println!("capture times never go back: {}", captured.is_sorted());

    save(&path, &frame)?;
    println!("saved {path}");
    Ok(())
}

fn save(path: &str, frame: &Frame) -> Result<(), Box<dyn Error>> {
    let mut encoder = png::Encoder::new(
        BufWriter::new(File::create(path)?),
        frame.width,
        frame.height,
    );
    encoder.set_color(png::ColorType::Rgb);
    let rgb: Vec<u8> = frame
        .pixels
        .as_chunks()
        .0
        .iter()
        .flat_map(|&[b, g, r, _]| [r, g, b])
        .collect();
    let mut writer = encoder.write_header()?;
    writer.write_image_data(&rgb)?;
    writer.finish()?;
    Ok(())
}
