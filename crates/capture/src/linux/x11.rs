use std::{
    fmt,
    os::fd::OwnedFd,
    ptr::NonNull,
    slice, thread,
    time::{Duration, Instant},
};

use pii_guard_core::{Frame, Rect};
use rustix::{
    fs::{MemfdFlags, ftruncate, memfd_create},
    mm::{MapFlags, ProtFlags, mmap, munmap},
};
use x11rb::{
    connection::Connection,
    errors::ReplyOrIdError,
    protocol::{
        Event,
        damage::{self, ConnectionExt as _},
        randr::{self, ConnectionExt as _},
        shm::{self, ConnectionExt as _},
        xfixes::ConnectionExt as _,
        xproto::{ConnectionExt as _, ImageFormat, ImageOrder, Screen},
    },
    rust_connection::RustConnection,
    wrapper::ConnectionExt as _,
};

use super::scale::{Picture, Scaler};
use crate::{CaptureError, Display, Options};

pub(super) struct Source {
    connection: RustConnection,
    root: u32,
    monitor: Monitor,
    damage: damage::Damage,
    segment: shm::Seg,
    memory: Memory,
    scaler: Scaler,
    draws_pointer: bool,
    /// Something was drawn since the last grab began.
    damaged: bool,
    /// The last grab, and the pointer drawn into it.
    last: Option<(Frame, Option<Pointer>)>,
}

impl super::Source for Source {
    fn display(&self) -> &Display {
        &self.monitor.display
    }

    fn wait(&mut self, time: Duration) {
        thread::sleep(time);
    }

    fn frame(&mut self) -> Result<Option<Frame>, CaptureError> {
        // X answers in order, so once the pointer's reply is here, so is the news of everything
        // drawn before `asked`. No news means the last picture was still on screen then.
        let asked = Instant::now();
        let pointer = self.pointer().map_err(failed)?;
        self.read_events()?;
        if let Some((frame, drawn)) = &self.last
            && !self.damaged
            && *drawn == pointer
        {
            return Ok(Some(Frame {
                captured: asked,
                ..frame.clone()
            }));
        }

        self.damaged = false;
        let captured = Instant::now();
        let grabbed = self.grab();
        // When the display changed, that explains a failed grab, and a successful one may show
        // the wrong area.
        self.read_events()?;
        grabbed.map_err(failed)?;

        let width = usize::from(self.monitor.width);
        let bytes = self.memory.bytes();
        if let Some(pointer) = &pointer {
            pointer.draw(bytes, width);
        }
        let picture = Picture {
            bytes,
            stride: width * 4,
            red_first: false,
        };
        let frame = Frame {
            captured,
            width: self.scaler.width as u32,
            height: self.scaler.height as u32,
            desktop: self.monitor.display.desktop,
            pixels: self
                .scaler
                .scale(&picture)
                .ok_or_else(|| failed("a picture was too small"))?,
        };
        self.last = Some((frame.clone(), pointer));
        Ok(Some(frame))
    }
}

impl Source {
    pub(super) fn open(options: &Options) -> Result<Self, CaptureError> {
        let (connection, screen) = connect()?;
        // Before looking, so that a change after the look can't be missed.
        let changes = randr::NotifyMask::SCREEN_CHANGE
            | randr::NotifyMask::CRTC_CHANGE
            | randr::NotifyMask::OUTPUT_CHANGE;
        connection
            .randr_select_input(screen.root, changes)
            .map_err(|error| failed(ReplyOrIdError::from(error)))?;
        let mut monitors = monitors(&connection, screen.root).map_err(failed)?;
        let index = match &options.display_id {
            Some(id) => monitors
                .iter()
                .position(|monitor| monitor.display.id == *id),
            // Without a main display, the first one stands in for it.
            None => Some(
                monitors
                    .iter()
                    .position(|monitor| monitor.primary)
                    .unwrap_or(0),
            ),
        };
        let monitor = index
            .filter(|&index| index < monitors.len())
            .map(|index| monitors.swap_remove(index))
            .ok_or(CaptureError::DisplayNotFound)?;
        if !has_plain_pixels(&connection, &screen) {
            return Err(failed("it doesn't use 8 bits per colour"));
        }

        let size = usize::from(monitor.width) * usize::from(monitor.height) * 4;
        let (memory, file) = Memory::new(size)
            .map_err(|error| CaptureError::Failed(format!("no memory to share: {error}")))?;
        let (segment, damage) = prepare(&connection, screen.root, file).map_err(failed)?;
        Ok(Self {
            scaler: Scaler::new(
                monitor.width.into(),
                monitor.height.into(),
                options.max_height,
            ),
            root: screen.root,
            draws_pointer: options.cursor,
            damaged: true,
            last: None,
            connection,
            monitor,
            damage,
            segment,
            memory,
        })
    }

    /// The pointer if it should be drawn. Always waits for the server's answer.
    fn pointer(&self) -> Result<Option<Pointer>, ReplyOrIdError> {
        if !self.draws_pointer {
            self.connection.sync()?;
            return Ok(None);
        }
        let image = self.connection.xfixes_get_cursor_image()?.reply()?;
        let from = |at: i16, hotspot: u16, origin: i16| {
            i32::from(at) - i32::from(hotspot) - i32::from(origin)
        };
        let pointer = Pointer {
            x: from(image.x, image.xhot, self.monitor.x),
            y: from(image.y, image.yhot, self.monitor.y),
            width: image.width,
            pixels: image.cursor_image,
        };
        // Moving around on another display changes nothing here.
        let touches =
            |at: i32, size: u16, limit: u16| at + i32::from(size) > 0 && at < limit.into();
        let visible = touches(pointer.x, image.width, self.monitor.width)
            && touches(pointer.y, image.height, self.monitor.height);
        Ok(visible.then_some(pointer))
    }

    /// Has the server copy the display into the shared memory.
    fn grab(&self) -> Result<(), ReplyOrIdError> {
        // Asks for news of the next change first, so that nothing drawn after the copy is missed.
        self.connection
            .damage_subtract(self.damage, x11rb::NONE, x11rb::NONE)?;
        let Monitor {
            x,
            y,
            width,
            height,
            ..
        } = self.monitor;
        self.connection
            .shm_get_image(
                self.root,
                x,
                y,
                width,
                height,
                !0,
                ImageFormat::Z_PIXMAP.into(),
                self.segment,
                0,
            )?
            .reply()?;
        Ok(())
    }

    /// Handles the news that has arrived. An error means the display isn't what it was.
    fn read_events(&mut self) -> Result<(), CaptureError> {
        let mut rearranged = false;
        while let Some(event) = self.connection.poll_for_event().map_err(failed)? {
            match event {
                Event::DamageNotify(_) => self.damaged = true,
                Event::RandrNotify(_) | Event::RandrScreenChangeNotify(_) => rearranged = true,
                Event::Error(error) => return Err(failed(ReplyOrIdError::X11Error(error))),
                _ => {}
            }
        }
        if !rearranged {
            return Ok(());
        }
        let monitors = monitors(&self.connection, self.root).map_err(failed)?;
        let now = monitors
            .iter()
            .find(|now| now.display.id == self.monitor.display.id);
        match now {
            None => Err(CaptureError::DisplayNotFound),
            Some(now) if now.display.desktop != self.monitor.display.desktop => Err(
                CaptureError::Failed("the display changed its size or position".into()),
            ),
            Some(_) => Ok(()),
        }
    }
}

pub(super) fn displays() -> Result<Vec<Display>, CaptureError> {
    let (connection, screen) = connect()?;
    let monitors = monitors(&connection, screen.root).map_err(failed)?;
    Ok(monitors
        .into_iter()
        .map(|monitor| monitor.display)
        .collect())
}

struct Monitor {
    display: Display,
    primary: bool,
    x: i16,
    y: i16,
    width: u16,
    height: u16,
}

fn monitors(connection: &RustConnection, root: u32) -> Result<Vec<Monitor>, ReplyOrIdError> {
    let found = connection.randr_get_monitors(root, true)?.reply()?.monitors;
    let mut monitors = Vec::new();
    for monitor in found {
        if monitor.width == 0 || monitor.height == 0 {
            continue;
        }
        // The connector, such as DP-1. It stays the same while the cable does.
        let name = connection.get_atom_name(monitor.name)?.reply()?.name;
        let name = String::from_utf8_lossy(&name).into_owned();
        monitors.push(Monitor {
            display: Display {
                id: name.clone(),
                name,
                desktop: Rect::new(
                    monitor.x.into(),
                    monitor.y.into(),
                    monitor.width.into(),
                    monitor.height.into(),
                ),
            },
            primary: monitor.primary,
            x: monitor.x,
            y: monitor.y,
            width: monitor.width,
            height: monitor.height,
        });
    }
    Ok(monitors)
}

fn connect() -> Result<(RustConnection, Screen), CaptureError> {
    let (connection, screen) = RustConnection::connect(None).map_err(failed)?;
    let screen = connection
        .setup()
        .roots
        .get(screen)
        .cloned()
        .ok_or_else(|| failed("it has no screen"))?;
    // Monitors are new in 1.5. The server also wants to know what this client understands.
    connection
        .randr_query_version(1, 5)
        .map_err(ReplyOrIdError::from)
        .and_then(|cookie| Ok(cookie.reply()?))
        .map_err(failed)?;
    Ok((connection, screen))
}

/// Whether pixels are four bytes: blue, green, red and one unused.
fn has_plain_pixels(connection: &RustConnection, screen: &Screen) -> bool {
    let setup = connection.setup();
    let four_bytes = setup
        .pixmap_formats
        .iter()
        .any(|format| format.depth == screen.root_depth && format.bits_per_pixel == 32);
    let visual = screen
        .allowed_depths
        .iter()
        .flat_map(|depth| &depth.visuals)
        .find(|visual| visual.visual_id == screen.root_visual);
    setup.image_byte_order == ImageOrder::LSB_FIRST
        && four_bytes
        && visual.is_some_and(|visual| {
            (visual.red_mask, visual.green_mask, visual.blue_mask) == (0xFF0000, 0xFF00, 0xFF)
        })
}

/// Shares `file` with the server and asks for news of what is drawn.
fn prepare(
    connection: &RustConnection,
    root: u32,
    file: OwnedFd,
) -> Result<(shm::Seg, damage::Damage), ReplyOrIdError> {
    // The server refuses other requests of these extensions until it is told a version.
    connection.shm_query_version()?.reply()?;
    connection.damage_query_version(1, 1)?.reply()?;
    connection.xfixes_query_version(5, 0)?.reply()?;

    let segment = connection.generate_id()?;
    connection.shm_attach_fd(segment, file, false)?.check()?;
    let damage = connection.generate_id()?;
    connection
        .damage_create(damage, root, damage::ReportLevel::NON_EMPTY)?
        .check()?;
    Ok((segment, damage))
}

fn failed(error: impl fmt::Display) -> CaptureError {
    CaptureError::Failed(format!("the X server can't be used: {error}"))
}

/// The pointer's picture and where it goes on the captured display.
#[derive(PartialEq)]
struct Pointer {
    x: i32,
    y: i32,
    width: u16,
    /// Alpha, red, green, blue from the highest byte down. Colours are already multiplied by
    /// alpha.
    pixels: Vec<u32>,
}

impl Pointer {
    fn draw(&self, picture: &mut [u8], picture_width: usize) {
        let rows = self.pixels.chunks_exact(self.width.max(1).into());
        for (y, row) in (self.y..).zip(rows) {
            for (x, colour) in (self.x..).zip(row) {
                let (Ok(x), Ok(y)) = (usize::try_from(x), usize::try_from(y)) else {
                    continue;
                };
                if x >= picture_width {
                    break;
                }
                let start = (y * picture_width + x) * 4;
                let Some(under) = picture.get_mut(start..start + 3) else {
                    return;
                };
                let [blue, green, red, alpha] = colour.to_le_bytes();
                for (under, over) in under.iter_mut().zip([blue, green, red]) {
                    let through = u16::from(*under) * u16::from(255 - alpha) / 255;
                    *under = over.saturating_add(through as u8);
                }
            }
        }
    }
}

/// Memory that the X server writes pictures into.
struct Memory {
    start: NonNull<u8>,
    size: usize,
}

impl Memory {
    /// Also returns the file behind it, for the server to map.
    fn new(size: usize) -> rustix::io::Result<(Self, OwnedFd)> {
        let file = memfd_create("pii-guard-capture", MemfdFlags::CLOEXEC)?;
        ftruncate(&file, size as u64)?;
        // SAFETY: a new mapping at an address the kernel picks replaces no existing memory.
        let start = unsafe {
            mmap(
                std::ptr::null_mut(),
                size,
                ProtFlags::READ | ProtFlags::WRITE,
                MapFlags::SHARED,
                &file,
                0,
            )?
        };
        let start = NonNull::new(start.cast()).ok_or(rustix::io::Errno::NOMEM)?;
        Ok((Self { start, size }, file))
    }

    /// Only call this when no grab is under way.
    fn bytes(&mut self) -> &mut [u8] {
        // SAFETY: the mapping is `size` bytes long and lives as long as `self`. The file has the
        // same length, and only this process and the X server have it. The server writes to it
        // only while it answers a grab, and `Source::grab` waits for that answer.
        unsafe { slice::from_raw_parts_mut(self.start.as_ptr(), self.size) }
    }
}

impl Drop for Memory {
    fn drop(&mut self) {
        // SAFETY: this is exactly the mapping made in `new`, and no slice of it outlives `self`.
        let _ = unsafe { munmap(self.start.as_ptr().cast(), self.size) };
    }
}
