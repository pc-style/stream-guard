//! Takes pictures of an X11 screen without using the product's own capture code.

use std::{
    fs::File,
    thread,
    time::{Duration, Instant},
};

use memmap2::MmapRaw;
use x11rb::{
    connection::Connection,
    protocol::{
        damage::{ConnectionExt as _, Damage, ReportLevel},
        shm::{ConnectionExt as _, Seg},
        xproto::{ImageFormat, Window},
    },
    rust_connection::RustConnection,
};

use crate::Failure;

pub struct Screen {
    connection: RustConnection,
    root: Window,
    pub width: u16,
    pub height: u16,
    /// Memory shared with the X server, which copies each picture into it. Sending pictures over
    /// the connection takes 13 ms, and the browser draws a new one every 17 ms.
    segment: Seg,
    memory: MmapRaw,
    /// Tells when something was drawn anywhere on the screen.
    damage: Damage,
}

impl Screen {
    pub fn open() -> Result<Self, Failure> {
        let (connection, number) = x11rb::connect(None)?;
        let screen = &connection.setup().roots[number];
        if screen.root_depth != 24 {
            return Err("the screen must have 24-bit colour".into());
        }
        let (root, width, height) = (screen.root, screen.width_in_pixels, screen.height_in_pixels);
        let bytes = usize::from(width) * usize::from(height) * 4;
        let segment = connection.generate_id()?;
        let shared = connection
            .shm_create_segment(segment, bytes as u32, false)?
            .reply()?;
        let memory = MmapRaw::map_raw(&File::from(shared.shm_fd))?;
        if memory.len() < bytes {
            return Err("the X server shared too little memory".into());
        }
        connection.damage_query_version(1, 1)?.reply()?;
        let damage = connection.generate_id()?;
        connection
            .damage_create(damage, root, ReportLevel::NON_EMPTY)?
            .check()?;
        Ok(Self {
            connection,
            root,
            width,
            height,
            segment,
            memory,
            damage,
        })
    }

    /// The whole screen as soon as something is drawn, with the time of the change, or `None` when nothing was within `limit`.
    /// The browser sometimes draws twice within a few milliseconds, which polling would miss.
    pub fn grab_change(&mut self, limit: Duration) -> Result<Option<(Instant, Vec<u8>)>, Failure> {
        let until = Instant::now() + limit;
        while self.connection.poll_for_event()?.is_none() {
            if Instant::now() >= until {
                return Ok(None);
            }
            thread::sleep(Duration::from_millis(1));
        }
        // Reset before looking, so whatever is drawn after this is reported again.
        self.connection
            .damage_subtract(self.damage, x11rb::NONE, x11rb::NONE)?;
        let changed = Instant::now();
        Ok(Some((changed, self.grab()?)))
    }

    /// The whole screen now, as BGRA with no padding.
    pub fn grab(&mut self) -> Result<Vec<u8>, Failure> {
        let format = u8::from(ImageFormat::Z_PIXMAP);
        self.connection
            .shm_get_image(
                self.root,
                0,
                0,
                self.width,
                self.height,
                u32::MAX,
                format,
                self.segment,
                0,
            )?
            .reply()?;
        let bytes = usize::from(self.width) * usize::from(self.height) * 4;
        // SAFETY: `open` checked that the mapping is at least this long. The X server only writes to
        // it while it answers the request above, and `&mut self` rules out a second request.
        let pixels = unsafe { std::slice::from_raw_parts(self.memory.as_ptr(), bytes) };
        Ok(pixels.to_vec())
    }
}
