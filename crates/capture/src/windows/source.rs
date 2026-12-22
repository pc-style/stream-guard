//! One desktop duplication of one display. After any error it must be opened again.

use std::{
    process, slice,
    time::{Duration, Instant},
};

use pii_guard_core::Frame;
use windows::{
    Win32::{
        Foundation::{E_INVALIDARG, HMODULE},
        Graphics::{
            Direct3D::D3D_DRIVER_TYPE_UNKNOWN,
            Direct3D11::{
                D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_CPU_ACCESS_READ,
                D3D11_CREATE_DEVICE_FLAG, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE,
                D3D11_RESOURCE_MISC_GENERATE_MIPS, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC,
                D3D11_USAGE_DEFAULT, D3D11_USAGE_STAGING, D3D11CreateDevice, ID3D11Device,
                ID3D11DeviceContext, ID3D11ShaderResourceView, ID3D11Texture2D,
            },
            Dxgi::{
                Common::{
                    DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020, DXGI_FORMAT,
                    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R16G16B16A16_FLOAT,
                    DXGI_MODE_ROTATION_ROTATE90, DXGI_MODE_ROTATION_ROTATE180,
                    DXGI_MODE_ROTATION_ROTATE270, DXGI_SAMPLE_DESC,
                },
                CreateDXGIFactory1, DXGI_ERROR_UNSUPPORTED, DXGI_ERROR_WAIT_TIMEOUT,
                DXGI_OUTDUPL_FRAME_INFO, DXGI_OUTDUPL_POINTER_SHAPE_INFO,
                DXGI_OUTDUPL_POINTER_SHAPE_TYPE, DXGI_OUTDUPL_POINTER_SHAPE_TYPE_COLOR,
                DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MASKED_COLOR,
                DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME, IDXGIAdapter1, IDXGIFactory1,
                IDXGIOutput6, IDXGIOutputDuplication,
            },
        },
        System::{
            Performance::{QueryPerformanceCounter, QueryPerformanceFrequency},
            RemoteDesktop::{ProcessIdToSessionId, WTSGetActiveConsoleSessionId},
        },
    },
    core::Interface,
};

use super::{
    Trouble,
    displays::{self, Monitor},
    picture::{self, Format, Pointer, PointerKind, Surface, Turn},
};
use crate::{CaptureError, Options};

/// How long the system may take to hand over a change after it was on screen. "Nothing changed"
/// is only trusted for moments at least this long ago.
const SETTLING: Duration = Duration::from_millis(100);

/// How long to wait for the first picture. Windows normally sends one right away, even while the
/// screen is still.
const FIRST_PICTURE: Duration = Duration::from_secs(1);

pub(crate) struct Source {
    monitor: Monitor,
    cursor: bool,
    /// Goes out of date when displays or their color modes change.
    factory: IDXGIFactory1,
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    duplication: IDXGIOutputDuplication,
    turn: Turn,
    /// Of the frames, not of the display.
    size: (u32, u32),
    opened: Instant,
    /// How bright plain white is in half float pictures.
    white: f32,
    srgb_table: Option<Vec<u8>>,
    readback: Option<Readback>,
    /// The latest picture, without the pointer.
    picture: Option<Vec<u8>>,
    pointer: Option<Pointer>,
    /// Where the pointer must be drawn, when Windows hasn't already done it.
    pointer_at: Option<(i32, i32)>,
}

/// Textures that bring pictures of one format to the CPU.
struct Readback {
    format: DXGI_FORMAT,
    halvings: u32,
    /// Halves the picture on the graphics card. Not needed when it is less than twice the size.
    halving: Option<(ID3D11Texture2D, ID3D11ShaderResourceView)>,
    staging: ID3D11Texture2D,
    size: (u32, u32),
}

impl Source {
    pub fn open(display_id: &str, options: &Options) -> Result<Self, Trouble> {
        let monitor = displays::monitors()
            .into_iter()
            .find(|monitor| monitor.display.id == display_id)
            .ok_or(Trouble::Broken(CaptureError::DisplayNotFound))?;
        // SAFETY: plain calls into DXGI and Direct3D with valid arguments. All of these objects
        // stay on this thread.
        unsafe {
            let factory: IDXGIFactory1 = CreateDXGIFactory1()?;
            let (adapter, output) = find_output(&factory, &monitor)
                .ok_or_else(|| Trouble::failed("no graphics card shows this display"))?;
            let (mut device, mut context) = (None, None);
            D3D11CreateDevice(
                &adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_FLAG(0),
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )?;
            let device: ID3D11Device = device.ok_or_else(no_object)?;
            // Without half floats in this list, HDR displays would lose everything brighter than
            // 80 nits, which includes the difference between white and light gray.
            let formats = [DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_FORMAT_B8G8R8A8_UNORM];
            let duplication = output
                .DuplicateOutput1(&device, 0, &formats)
                .map_err(|error| match error.code() {
                    DXGI_ERROR_UNSUPPORTED => Trouble::failed(
                        "Windows can't capture this display from this app. If the computer has two \
                         graphics cards, set this app to \"Power saving\" in Settings > System > \
                         Display > Graphics, then restart it",
                    ),
                    E_INVALIDARG => Trouble::failed(
                        "this app may already be capturing this display. Windows allows that only \
                         once per app",
                    ),
                    _ => error.into(),
                })?;
            let turn = match duplication.GetDesc().Rotation {
                DXGI_MODE_ROTATION_ROTATE90 => Turn::Quarter,
                DXGI_MODE_ROTATION_ROTATE180 => Turn::Half,
                DXGI_MODE_ROTATION_ROTATE270 => Turn::ThreeQuarters,
                _ => Turn::None,
            };
            // On other displays, 1 is already plain white.
            let hdr = output.GetDesc1()?.ColorSpace == DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020;
            let white = hdr.then(|| displays::plain_white(display_id)).flatten();
            Ok(Self {
                cursor: options.cursor,
                context: context.ok_or_else(no_object)?,
                size: picture::frame_size(desktop_size(&monitor), options.max_height),
                opened: Instant::now(),
                white: white.unwrap_or(1.0),
                srgb_table: None,
                readback: None,
                picture: None,
                pointer: None,
                pointer_at: None,
                monitor,
                factory,
                device,
                duplication,
                turn,
            })
        }
    }

    /// The picture on screen now, if there is something to say about a moment after `sent`.
    pub fn next_frame(&mut self, sent: Option<Instant>) -> Result<Option<Frame>, Trouble> {
        let asked = Instant::now();
        let presented = self.update()?;

        // Covers are placed with this rectangle, so it must be the one the picture was taken with.
        if displays::desktop(&self.monitor.device) != Some(self.monitor.display.desktop) {
            return Err(Trouble::failed("the display moved"));
        }
        // SAFETY: a plain call on an object that is alive.
        if !unsafe { self.factory.IsCurrent() }.as_bool() {
            return Err(Trouble::failed("the displays changed"));
        }
        let Some(picture) = &self.picture else {
            if self.opened.elapsed() > FIRST_PICTURE {
                return Err(Trouble::failed("the display sends no picture"));
            }
            return Ok(None);
        };

        let captured = match presented {
            Some(presented) => presented,
            // Other sessions, such as remote ones, can stop sending changes without an error, so
            // there silence proves nothing.
            None if !session_is_on_console() => return Ok(None),
            // Nothing had changed when this was asked, so the picture was still on screen then.
            None => match asked.checked_sub(SETTLING) {
                Some(confirmed) => confirmed,
                None => return Ok(None),
            },
        };
        if sent.is_some_and(|sent| captured <= sent) {
            return Ok(None);
        }

        let mut pixels = picture.clone();
        if let (true, Some(pointer), Some(at)) = (self.cursor, &self.pointer, self.pointer_at) {
            pointer.draw(&mut pixels, self.size, desktop_size(&self.monitor), at);
        }
        Ok(Some(Frame {
            captured,
            width: self.size.0,
            height: self.size.1,
            desktop: self.monitor.display.desktop,
            pixels,
        }))
    }

    /// Takes in what changed since the last call. Returns when the new picture was put on screen,
    /// or `None` when Windows says that the picture hasn't changed.
    fn update(&mut self) -> Result<Option<Instant>, Trouble> {
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut resource = None;
        // SAFETY: both pointers are valid for writing, and the previous frame was released.
        match unsafe {
            self.duplication
                .AcquireNextFrame(0, &mut info, &mut resource)
        } {
            Err(error) if error.code() == DXGI_ERROR_WAIT_TIMEOUT => return Ok(None),
            result => result?,
        }
        if info.LastMouseUpdateTime != 0 {
            let pointer = info.PointerPosition;
            self.pointer_at =
                (pointer.Visible.as_bool()).then_some((pointer.Position.x, pointer.Position.y));
        }
        if self.cursor && info.PointerShapeBufferSize != 0 {
            self.pointer = self.pointer_shape(info.PointerShapeBufferSize)?;
        }
        // Zero means that only the pointer changed. The image can then be black if it is the
        // first one, so it must not be used.
        let presented = if info.LastPresentTime == 0 {
            None
        } else {
            let texture = resource.ok_or_else(no_object)?.cast()?;
            self.picture = Some(self.read(&texture)?);
            let presented = instant_at(info.LastPresentTime);
            Some(presented.ok_or_else(|| Trouble::failed("the picture has no usable time"))?)
        };
        // Released right away, because Windows only keeps the image up to date while nobody
        // holds it. Holding it could make the next call miss a change.
        // SAFETY: the frame was acquired above, and its texture isn't used after this.
        unsafe { self.duplication.ReleaseFrame()? };
        Ok(presented)
    }

    fn read(&mut self, texture: &ID3D11Texture2D) -> Result<Vec<u8>, Trouble> {
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: the pointer is valid for writing.
        unsafe { texture.GetDesc(&mut desc) };
        if self.turn.size((desc.Width, desc.Height)) != desktop_size(&self.monitor) {
            return Err(Trouble::failed("the display's size is changing"));
        }
        // An app in full screen can change the format from one picture to the next.
        let readback = match self.readback.take() {
            Some(readback) if readback.format == desc.Format => readback,
            _ => Readback::new(&self.device, &desc, self.turn.size(self.size))?,
        };
        let format = match desc.Format {
            DXGI_FORMAT_B8G8R8A8_UNORM => Format::Bgra8,
            DXGI_FORMAT_R16G16B16A16_FLOAT => Format::HalfFloat(
                self.srgb_table
                    .get_or_insert_with(|| picture::srgb_table(self.white)),
            ),
            _ => return Err(Trouble::failed("the display uses an unknown pixel format")),
        };

        readback.copy(&self.context, texture);
        let (width, height) = (readback.size.0 as usize, readback.size.1 as usize);
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        // SAFETY: the staging texture can be read by the CPU. Mapping waits until the graphics
        // card has finished the copy.
        unsafe {
            self.context
                .Map(&readback.staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
        }
        let pitch = mapped.RowPitch as usize;
        // SAFETY: until it is unmapped, the memory holds `height` rows that are `pitch` bytes
        // apart, and nothing writes to it. The last row may end before its padding.
        let bytes = unsafe {
            slice::from_raw_parts(
                mapped.pData.cast::<u8>(),
                pitch * (height - 1) + width * format.pixel_bytes(),
            )
        };
        let surface = Surface {
            bytes,
            pitch,
            width,
            height,
            format,
        };
        let pixels = picture::frame_pixels(&surface, self.turn, self.size);
        // SAFETY: it was mapped above, and `bytes` isn't used after this.
        unsafe { self.context.Unmap(&readback.staging, 0) };
        self.readback = Some(readback);
        Ok(pixels)
    }

    /// The new look of the pointer, or `None` when it is of an unknown kind.
    fn pointer_shape(&self, size: u32) -> Result<Option<Pointer>, Trouble> {
        let mut bytes = vec![0u8; size as usize];
        let mut info = DXGI_OUTDUPL_POINTER_SHAPE_INFO::default();
        // SAFETY: Windows writes at most `size` bytes to the buffer, and the other pointers are
        // valid for writing.
        unsafe {
            self.duplication.GetFramePointerShape(
                size,
                bytes.as_mut_ptr().cast(),
                &mut 0,
                &mut info,
            )?;
        }
        let kind = match DXGI_OUTDUPL_POINTER_SHAPE_TYPE(info.Type as i32) {
            DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME => PointerKind::Monochrome,
            DXGI_OUTDUPL_POINTER_SHAPE_TYPE_COLOR => PointerKind::Color,
            DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MASKED_COLOR => PointerKind::MaskedColor,
            _ => return Ok(None),
        };
        let size = (info.Width as usize, info.Height as usize);
        Ok(Pointer::new(kind, size, info.Pitch as usize, &bytes))
    }
}

impl Readback {
    fn new(
        device: &ID3D11Device,
        source: &D3D11_TEXTURE2D_DESC,
        needed: (u32, u32),
    ) -> Result<Self, Trouble> {
        let halvings = picture::halvings((source.Width, source.Height), needed);
        let size = (source.Width >> halvings, source.Height >> halvings);
        let desc = D3D11_TEXTURE2D_DESC {
            Width: size.0,
            Height: size.1,
            MipLevels: 1,
            ArraySize: 1,
            Format: source.Format,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_STAGING,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            ..Default::default()
        };
        let mut staging = None;
        // SAFETY: the description is complete, and the pointer is valid for writing.
        unsafe { device.CreateTexture2D(&desc, None, Some(&mut staging))? };

        let halving = if halvings == 0 {
            None
        } else {
            let desc = D3D11_TEXTURE2D_DESC {
                Width: source.Width,
                Height: source.Height,
                MipLevels: halvings + 1,
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
                CPUAccessFlags: 0,
                MiscFlags: D3D11_RESOURCE_MISC_GENERATE_MIPS.0 as u32,
                ..desc
            };
            let (mut texture, mut view) = (None, None);
            // SAFETY: as above.
            unsafe { device.CreateTexture2D(&desc, None, Some(&mut texture))? };
            let texture = texture.ok_or_else(no_object)?;
            // SAFETY: as above. Without a description, the view covers the whole texture.
            unsafe { device.CreateShaderResourceView(&texture, None, Some(&mut view))? };
            Some((texture, view.ok_or_else(no_object)?))
        };
        Ok(Self {
            format: source.Format,
            halvings,
            halving,
            staging: staging.ok_or_else(no_object)?,
            size,
        })
    }

    /// Copies the picture to the staging texture, halved as often as needed.
    fn copy(&self, context: &ID3D11DeviceContext, from: &ID3D11Texture2D) {
        // SAFETY: the textures belong to the context's device, and the copied parts have the
        // same size and format.
        unsafe {
            let Some((texture, view)) = &self.halving else {
                context.CopySubresourceRegion(&self.staging, 0, 0, 0, 0, from, 0, None);
                return;
            };
            context.CopySubresourceRegion(texture, 0, 0, 0, 0, from, 0, None);
            context.GenerateMips(view);
            context.CopySubresourceRegion(&self.staging, 0, 0, 0, 0, texture, self.halvings, None);
        }
    }
}

/// The display as DXGI knows it, with the graphics card it belongs to.
fn find_output(
    factory: &IDXGIFactory1,
    monitor: &Monitor,
) -> Option<(IDXGIAdapter1, IDXGIOutput6)> {
    let name = displays::text(&monitor.device);
    // SAFETY: plain calls on objects that are alive. An index past the end is an error, which
    // ends the search.
    unsafe {
        (0..)
            .map_while(|index| factory.EnumAdapters1(index).ok())
            .find_map(|adapter| {
                let output = (0..)
                    .map_while(|index| adapter.EnumOutputs(index).ok())
                    .find(|output| {
                        (output.GetDesc())
                            .is_ok_and(|desc| displays::text(&desc.DeviceName) == name)
                    })?;
                Some((adapter, output.cast().ok()?))
            })
    }
}

fn desktop_size(monitor: &Monitor) -> (u32, u32) {
    let desktop = monitor.display.desktop;
    (desktop.w as u32, desktop.h as u32)
}

/// Whether this process runs in the session that the computer's own screens show.
fn session_is_on_console() -> bool {
    let mut session = 0;
    // SAFETY: the pointer is valid for writing.
    unsafe {
        ProcessIdToSessionId(process::id(), &mut session).is_ok()
            && session == WTSGetActiveConsoleSessionId()
    }
}

/// For calls that report success but return nothing.
fn no_object() -> Trouble {
    Trouble::failed("the graphics driver returned nothing")
}

/// When the performance counter showed `counter`. Any error makes the result earlier, never
/// later, and a counter from the future gives the present.
fn instant_at(counter: i64) -> Option<Instant> {
    let mut frequency = 0;
    // SAFETY: the pointer is valid for writing.
    unsafe { QueryPerformanceFrequency(&mut frequency).ok()? };
    // Reading the clock before the counter is what makes the error point to earlier. The thread
    // can be interrupted in between, so the quickest of a few tries counts.
    let (_, now, now_counter) = (0..3)
        .filter_map(|_| {
            let now = Instant::now();
            let mut counter = 0;
            // SAFETY: the pointer is valid for writing.
            unsafe { QueryPerformanceCounter(&mut counter).ok()? };
            Some((now.elapsed(), now, counter))
        })
        .min_by_key(|(took, ..)| *took)?;
    let age = u128::try_from(now_counter.saturating_sub(counter)).unwrap_or(0);
    let nanos = (age * 1_000_000_000).div_ceil(u128::try_from(frequency).ok()?.max(1));
    now.checked_sub(Duration::from_nanos(nanos.try_into().ok()?))
}
