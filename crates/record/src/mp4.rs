//! The MP4 container for one H.264 video track.
//!
//! An MP4 normally has one index, written at the end, and can't be played without it. To survive a
//! crash, the recording starts out as a fragmented MP4 instead, where every picture has its own
//! small index in front of it:
//!
//! ```text
//! ftyp  free  moov (no pictures)  moof mdat  moof mdat  ...
//! ```
//!
//! Many editors can't open that, so finishing adds a normal index at the end and then turns the
//! `free` box into the header of one large `mdat` that hides everything up to that index:
//!
//! ```text
//! ftyp  mdat (                                         )  moov (all pictures)
//! ```
//!
//! That last step overwrites 16 bytes, so the file is always one or the other. OBS does the same
//! and calls it hybrid MP4.

use std::{
    fs::File,
    io::{self, ErrorKind, Seek, SeekFrom, Write},
    mem,
};

pub const TICKS_PER_SECOND: u64 = 90_000;

/// The types of H.264 unit that need handling. The number is the low 5 bits of the first byte.
const KEY_PICTURE: u8 = 5;
const SEQUENCE_PARAMETERS: u8 = 7;
const PICTURE_PARAMETERS: u8 = 8;

pub struct Mp4 {
    file: File,
    width: usize,
    height: usize,
    /// The length of the file up to the last complete box.
    len: u64,
    /// Where the `free` box is.
    free: u64,
    sequence_parameters: Vec<u8>,
    picture_parameters: Vec<u8>,
    /// The units of the picture being added.
    units: Vec<u8>,
    is_key: bool,
    /// The newest picture, which can't be written until the next one says how long it lasts.
    newest: Option<Encoded>,
    written: Vec<Sample>,
}

struct Encoded {
    time: u64,
    is_key: bool,
    units: Vec<u8>,
}

/// Where a picture is in the file.
struct Sample {
    offset: u64,
    size: u32,
    duration: u32,
    is_key: bool,
}

impl Mp4 {
    pub fn new(file: File, (width, height): (usize, usize)) -> Self {
        Self {
            file,
            width,
            height,
            len: 0,
            free: 0,
            sequence_parameters: Vec::new(),
            picture_parameters: Vec::new(),
            units: Vec::new(),
            is_key: false,
            newest: None,
            written: Vec::new(),
        }
    }

    /// Adds a unit from the encoder, which starts with zeros and a one, to the current picture.
    pub fn add_unit(&mut self, unit: &[u8]) {
        let zeros = unit.iter().take_while(|byte| **byte == 0).count();
        let unit = unit.get(zeros + 1..).unwrap_or_default();
        match unit.first().map(|byte| byte & 0x1f) {
            None => {}
            // MP4 keeps these in the index. They don't change, because the video's size doesn't.
            Some(SEQUENCE_PARAMETERS) => self.sequence_parameters = unit.to_vec(),
            Some(PICTURE_PARAMETERS) => self.picture_parameters = unit.to_vec(),
            Some(kind) => {
                self.is_key |= kind == KEY_PICTURE;
                self.units.extend((unit.len() as u32).to_be_bytes());
                self.units.extend(unit);
            }
        }
    }

    /// Completes the current picture, which is shown from `time` on, and writes the one before it.
    pub fn end_picture(&mut self, time: u64) -> io::Result<()> {
        let units = mem::take(&mut self.units);
        let is_key = mem::take(&mut self.is_key);
        if units.is_empty() {
            return Ok(());
        }
        self.write_newest(time)?;
        self.newest = Some(Encoded {
            time,
            is_key,
            units,
        });
        Ok(())
    }

    /// Ends the video at `end` and makes it a normal MP4.
    pub fn finish(mut self, end: u64) -> io::Result<()> {
        self.write_newest(end)?;
        let hidden = self.len - self.free;
        let mut index = Vec::new();
        self.put_index(&mut index, true);
        self.append(&index)?;
        // The index has to be on the disk before the header that makes players look for it, or a
        // power cut could leave a file with neither. Some network drives can't do this.
        match self.file.sync_data() {
            Err(e) if !matches!(e.kind(), ErrorKind::Unsupported | ErrorKind::InvalidInput) => {
                return Err(e);
            }
            _ => {}
        }

        let mut header = Vec::new();
        put(&mut header, &[1]);
        header.extend(b"mdat");
        header.extend(hidden.to_be_bytes());
        self.file.seek(SeekFrom::Start(self.free))?;
        self.file.write_all(&header)
    }

    /// Writes the newest picture as a fragment that lasts until `end`.
    fn write_newest(&mut self, end: u64) -> io::Result<()> {
        let Some(picture) = self.newest.take() else {
            return Ok(());
        };
        let mut out = Vec::with_capacity(picture.units.len() + 1024);
        if self.len == 0 {
            put_box(&mut out, b"ftyp", |out| {
                out.extend(b"isom\0\0\x02\0isomiso6avc1mp41");
            });
            self.free = out.len() as u64;
            put_box(&mut out, b"free", |out| put(out, &[0, 0]));
            self.put_index(&mut out, false);
        }

        let size = picture.units.len() as u32;
        let duration = u32::try_from(end - picture.time).unwrap_or(u32::MAX);
        let start = out.len();
        put_box(&mut out, b"moof", |out| {
            put_box(out, b"mfhd", |out| {
                put(out, &[0, self.written.len() as u32 + 1])
            });
            put_box(out, b"traf", |out| {
                // Positions count from the start of this `moof`.
                put_box(out, b"tfhd", |out| put(out, &[0x0002_0000, 1]));
                put_box(out, b"tfdt", |out| {
                    put(out, &[0x0100_0000]);
                    out.extend(picture.time.to_be_bytes());
                });
                put_box(out, b"trun", |out| {
                    // One picture. It starts 8 bytes after the `moof`, which ends with the 24
                    // bytes written here.
                    let position = (out.len() + 24 - start + 8) as u32;
                    let flags = if picture.is_key {
                        0x0200_0000
                    } else {
                        0x0101_0000
                    };
                    put(out, &[0x0000_0701, 1, position, duration, size, flags]);
                });
            });
        });
        put(&mut out, &[size + 8]);
        out.extend(b"mdat");
        let offset = self.len + out.len() as u64;
        out.extend(&picture.units);
        self.append(&out)?;
        self.written.push(Sample {
            offset,
            size,
            duration,
            is_key: picture.is_key,
        });
        Ok(())
    }

    /// Adds complete boxes to the file. If that fails, takes a partly written one off again, which
    /// leaves a file that still plays.
    fn append(&mut self, boxes: &[u8]) -> io::Result<()> {
        if let Err(error) = self.file.write_all(boxes) {
            let _ = self.file.set_len(self.len);
            return Err(error);
        }
        self.len += boxes.len() as u64;
        Ok(())
    }

    /// The `moov` box. It lists all pictures, or says that they come in fragments.
    fn put_index(&self, out: &mut Vec<u8>, finished: bool) {
        let scale = TICKS_PER_SECOND as u32;
        let duration = self
            .written
            .iter()
            .map(|sample| u64::from(sample.duration))
            .sum::<u64>();
        // Upright and not scaled.
        let matrix = [0x0001_0000, 0, 0, 0, 0x0001_0000, 0, 0, 0, 0x4000_0000];
        put_box(out, b"moov", |out| {
            put_box(out, b"mvhd", |out| {
                put(out, &[0x0100_0000, 0, 0, 0, 0, scale]);
                out.extend(duration.to_be_bytes());
                put(out, &[0x0001_0000, 0x0100_0000, 0, 0]);
                put(out, &matrix);
                put(out, &[0, 0, 0, 0, 0, 0, 2]);
            });
            put_box(out, b"trak", |out| {
                put_box(out, b"tkhd", |out| {
                    put(out, &[0x0100_0003, 0, 0, 0, 0, 1, 0]);
                    out.extend(duration.to_be_bytes());
                    put(out, &[0, 0, 0, 0]);
                    put(out, &matrix);
                    put(
                        out,
                        &[(self.width as u32) << 16, (self.height as u32) << 16],
                    );
                });
                put_box(out, b"mdia", |out| {
                    put_box(out, b"mdhd", |out| {
                        put(out, &[0x0100_0000, 0, 0, 0, 0, scale]);
                        out.extend(duration.to_be_bytes());
                        // The language is "und", undetermined.
                        put(out, &[0x55c4_0000]);
                    });
                    put_box(out, b"hdlr", |out| {
                        put(out, &[0, 0]);
                        out.extend(b"vide\0\0\0\0\0\0\0\0\0\0\0\0Video\0");
                    });
                    put_box(out, b"minf", |out| {
                        put_box(out, b"vmhd", |out| put(out, &[1, 0, 0]));
                        put_box(out, b"dinf", |out| {
                            put_box(out, b"dref", |out| {
                                put(out, &[0, 1]);
                                // The pictures are in this file.
                                put_box(out, b"url ", |out| put(out, &[1]));
                            });
                        });
                        put_box(out, b"stbl", |out| self.put_samples(out));
                    });
                });
            });
            if !finished {
                put_box(out, b"mvex", |out| {
                    put_box(out, b"trex", |out| put(out, &[0, 1, 1, 0, 0, 0]));
                });
            }
        });
    }

    fn put_samples(&self, out: &mut Vec<u8>) {
        put_box(out, b"stsd", |out| {
            put(out, &[0, 1]);
            put_box(out, b"avc1", |out| {
                let size = (self.width as u32) << 16 | self.height as u32;
                let dpi = 72 << 16;
                put(out, &[0, 1, 0, 0, 0, 0, size, dpi, dpi, 0]);
                out.extend([0, 1]);
                out.extend([0; 32]);
                out.extend([0, 24, 0xff, 0xff]);
                put_box(out, b"avcC", |out| {
                    // The profile and level, as the encoder wrote them.
                    out.push(1);
                    out.extend(self.sequence_parameters.iter().skip(1).take(3));
                    // Each unit's length takes 4 bytes. There is one of each kind of parameters.
                    out.extend([0xff, 0xe1]);
                    out.extend((self.sequence_parameters.len() as u16).to_be_bytes());
                    out.extend(&self.sequence_parameters);
                    out.push(1);
                    out.extend((self.picture_parameters.len() as u16).to_be_bytes());
                    out.extend(&self.picture_parameters);
                });
                put_box(out, b"colr", |out| {
                    // BT.709 primaries, the sRGB curve, the BT.709 matrix, limited range. The
                    // video itself says the same, but some players only read this.
                    out.extend(b"nclx\0\x01\0\x0d\0\x01\0");
                });
            });
        });

        let mut durations: Vec<[u32; 2]> = Vec::new();
        for sample in &self.written {
            match durations.last_mut() {
                Some([count, duration]) if *duration == sample.duration => *count += 1,
                _ => durations.push([1, sample.duration]),
            }
        }
        let count = self.written.len() as u32;
        put_box(out, b"stts", |out| {
            put(out, &[0, durations.len() as u32]);
            put(out, durations.as_flattened());
        });
        // Without this box every picture counts as a key frame, and an empty one means that none
        // is, so it is left out while the pictures are in fragments.
        if count > 0 {
            let keys = (1..).zip(&self.written).filter(|(_, sample)| sample.is_key);
            let keys: Vec<u32> = keys.map(|(number, _)| number).collect();
            put_box(out, b"stss", |out| {
                put(out, &[0, keys.len() as u32]);
                put(out, &keys);
            });
        }
        put_box(out, b"stsc", |out| {
            if count > 0 {
                // Every picture is on its own.
                put(out, &[0, 1, 1, 1, 1]);
            } else {
                put(out, &[0, 0]);
            }
        });
        put_box(out, b"stsz", |out| {
            put(out, &[0, 0, count]);
            out.extend(
                self.written
                    .iter()
                    .flat_map(|sample| sample.size.to_be_bytes()),
            );
        });
        put_box(out, b"co64", |out| {
            put(out, &[0, count]);
            out.extend(
                self.written
                    .iter()
                    .flat_map(|sample| sample.offset.to_be_bytes()),
            );
        });
    }
}

fn put(out: &mut Vec<u8>, numbers: &[u32]) {
    out.extend(numbers.iter().flat_map(|number| number.to_be_bytes()));
}

/// Writes a box: its length, its name, then whatever `content` adds.
fn put_box(out: &mut Vec<u8>, name: &[u8; 4], content: impl FnOnce(&mut Vec<u8>)) {
    let start = out.len();
    put(out, &[0]);
    out.extend(name);
    content(out);
    let len = (out.len() - start) as u32;
    out[start..start + 4].copy_from_slice(&len.to_be_bytes());
}
