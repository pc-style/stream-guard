use std::{
    cell::RefCell,
    fmt, fs,
    future::Future,
    io::{Cursor, ErrorKind, Write},
    os::{
        fd::OwnedFd,
        unix::fs::{DirBuilderExt, OpenOptionsExt},
    },
    path::PathBuf,
    pin::Pin,
    rc::Rc,
    time::{Duration, Instant},
};

use ashpd::{
    desktop::{
        PersistMode, ResponseError, Session,
        screencast::{
            CursorMode, Screencast, SelectSourcesOptions, SourceType, Stream as Shared, Streams,
        },
    },
    zbus::{self, block_on},
};
use directories::ProjectDirs;
use futures_util::{FutureExt, StreamExt};
use pii_guard_core::{Frame, Rect};
use pipewire::{
    buffer::Buffer,
    context::ContextRc,
    keys,
    loop_::Timeout,
    main_loop::MainLoopRc,
    properties::properties,
    registry::{self, RegistryRc},
    spa::{
        self,
        buffer::{
            ChunkFlags, DataType,
            meta::{MetaHeader, MetaHeaderFlags, Metadata},
        },
        param::{
            ParamType,
            format::{FormatProperties, MediaSubtype, MediaType},
            video::{VideoFormat, VideoInfoRaw},
        },
        pod::{ChoiceValue, Object, Pod, Property, Value, serialize::PodSerializer},
        utils::{Choice, ChoiceEnum, ChoiceFlags, Direction, Fraction, Id, Rectangle, SpaTypes},
    },
    stream::{StreamFlags, StreamListener, StreamRc, StreamState},
};
use rustix::time::{ClockId, clock_gettime};
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle,
    backend::WaylandError,
    delegate_noop,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{
        wl_output::WlOutput,
        wl_registry::{self, WlRegistry},
    },
};
use wayland_protocols::xdg::xdg_output::zv1::client::{
    zxdg_output_manager_v1::ZxdgOutputManagerV1,
    zxdg_output_v1::{self, ZxdgOutputV1},
};

use super::scale::{Picture, Scaler};
use crate::{CaptureError, Display, Options};

/// How long the desktop may take to get its pictures ready once sharing has started, and how long
/// it may then go on sending pictures without a usable time.
const PATIENCE: Duration = Duration::from_secs(10);

/// PipeWire only says when a picture changed, never that it is still the same. So a repeated
/// frame keeps its capture time, and the covers from around that time still belong to it.
pub(super) struct Source {
    display: Display,
    outputs: Outputs,
    pictures: Rc<RefCell<Pictures>>,
    remote: Remote,
    /// Done once the desktop has closed the session, or can't be asked about it.
    closed: Pin<Box<dyn Future<Output = ()>>>,
    _sharing: Sharing,
}

/// Tells the desktop when sharing is over. Otherwise it goes on saying that the screen is shared.
struct Sharing(Rc<Session<Screencast>>);

impl Drop for Sharing {
    fn drop(&mut self) {
        let _ = block_on(self.0.close());
    }
}

impl super::Source for Source {
    fn display(&self) -> &Display {
        &self.display
    }

    fn wait(&mut self, time: Duration) {
        // The loop counts in milliseconds, and zero would make it spin.
        self.remote
            .main_loop
            .loop_()
            .iterate(Timeout::Finite(time.max(Duration::from_millis(1))));
    }

    fn frame(&mut self) -> Result<Option<Frame>, CaptureError> {
        self.check_shared()?;
        let pictures = self.pictures.borrow();
        if let Some(error) = &pictures.ended {
            return Err(error.clone());
        }
        if pictures.last.is_none() && pictures.undated.is_some_and(|at| at.elapsed() > PATIENCE) {
            let reason = "the desktop doesn't say when its pictures were taken";
            return Err(CaptureError::Failed(reason.into()));
        }
        Ok(pictures.last.clone())
    }
}

impl Source {
    /// The user has the last word in the desktop's dialog, so the display can be another one than
    /// `options` asks for.
    pub(super) fn open(options: &Options) -> Result<Self, CaptureError> {
        let mut outputs = Outputs::open()?;
        if let Some(id) = &options.display_id
            && outputs.find(id)?.is_none()
        {
            return Err(CaptureError::DisplayNotFound);
        }
        let (session, streams, remote) = block_on(ask(options)).map_err(|error| match error {
            ashpd::Error::Response(ResponseError::Cancelled)
            | ashpd::Error::Portal(ashpd::PortalError::NotAllowed(_)) => {
                CaptureError::PermissionNeeded
            }
            error => failed("the desktop's screen sharing doesn't work", error),
        })?;
        let sharing = Sharing(Rc::new(session));
        let closed = {
            let session = sharing.0.clone();
            async move {
                if let Ok(mut signal) = session.receive_closed().await {
                    signal.next().await;
                }
            }
        };
        let shared = streams
            .streams()
            .first()
            .ok_or_else(|| CaptureError::Failed("the desktop shared nothing".into()))?;
        let display = outputs.shown(shared)?;
        remember_choice(&display.id, streams.restore_token());

        let pictures = Rc::new(RefCell::new(Pictures {
            desktop: display.desktop,
            max_height: options.max_height,
            scaler: None,
            last: None,
            undated: None,
            ended: None,
        }));
        let remote = connect(remote, shared.pipe_wire_node_id(), options.fps, &pictures)
            .map_err(|error| failed("PipeWire can't be used", error))?;
        let mut source = Self {
            display,
            outputs,
            pictures,
            remote,
            closed: Box::pin(closed),
            _sharing: sharing,
        };

        // Not until the first picture: some desktops send none before something changes.
        let deadline = Instant::now() + PATIENCE;
        while source.pictures.borrow().scaler.is_none() {
            super::Source::wait(&mut source, Duration::from_millis(50));
            super::Source::frame(&mut source)?;
            if Instant::now() > deadline {
                return Err(CaptureError::Failed("the desktop sent no pictures".into()));
            }
        }
        Ok(source)
    }

    /// An error means the desktop stopped sharing, or that the screen isn't where it was.
    fn check_shared(&mut self) -> Result<(), CaptureError> {
        if block_on(async { self.closed.as_mut().now_or_never() }).is_some() {
            return Err(stopped());
        }
        match self.outputs.find(&self.display.id)? {
            None => Err(CaptureError::DisplayNotFound),
            Some(now) if now.desktop != self.display.desktop => Err(changed()),
            Some(_) => Ok(()),
        }
    }
}

/// The outputs the compositor has. The portal only offers its own dialog to choose from, so this
/// is a list of what can be chosen there.
pub(super) fn displays() -> Result<Vec<Display>, CaptureError> {
    Ok(Outputs::open()?
        .list
        .outputs
        .into_iter()
        .map(|output| output.display)
        .collect())
}

fn failed(what: &str, error: impl fmt::Display) -> CaptureError {
    CaptureError::Failed(format!("{what}: {error}"))
}

fn stopped() -> CaptureError {
    CaptureError::Failed("the desktop stopped sharing the screen".into())
}

fn changed() -> CaptureError {
    CaptureError::Failed("the display changed its size or position".into())
}

/// Has the portal share a screen. This shows its dialog unless an earlier choice can be reused.
async fn ask(options: &Options) -> ashpd::Result<(Session<Screencast>, Streams, OwnedFd)> {
    // ashpd's own connection lasts as long as the process. If the bus restarted, no later capture
    // could start.
    let connection = zbus::Connection::session().await?;
    let portal = Screencast::with_connection(connection).await?;
    let session = portal.create_session(Default::default()).await?;
    let token = remembered_choice(options.display_id.as_deref());
    let mut sources = SelectSourcesOptions::default()
        .set_sources(SourceType::MONITOR)
        .set_persist_mode(PersistMode::ExplicitlyRevoked)
        .set_restore_token(token.as_deref());
    let cursor = if options.cursor {
        CursorMode::EMBEDDED
    } else {
        CursorMode::HIDDEN
    };
    // Asking for a mode that the desktop doesn't have would end the session.
    if portal
        .available_cursor_modes()
        .await
        .is_ok_and(|modes| modes.contains(cursor))
    {
        sources = sources.set_cursor_mode(cursor);
    }
    portal.select_sources(&session, sources).await?.response()?;
    let streams = portal
        .start(&session, None, Default::default())
        .await?
        .response()?;
    let remote = portal
        .open_pipe_wire_remote(&session, Default::default())
        .await?;
    Ok((session, streams, remote))
}

/// Holds the id of the display chosen last and the token that allows sharing it again.
fn choice_file() -> Option<PathBuf> {
    let dirs = ProjectDirs::from("", "", "pii-guard")?;
    Some(dirs.state_dir()?.join("screen-share"))
}

/// The token from last time, if it is for the display wanted now.
fn remembered_choice(wanted: Option<&str>) -> Option<String> {
    let saved = fs::read_to_string(choice_file()?).ok()?;
    let (display, token) = saved.split_once('\n')?;
    wanted
        .is_none_or(|wanted| wanted == display)
        .then(|| token.to_owned())
}

/// Each token works once, so the old one is replaced or forgotten. When saving fails, the only
/// harm is that the desktop asks again.
fn remember_choice(display: &str, token: Option<&str>) {
    forget_choice();
    let (Some(file), Some(token)) = (choice_file(), token) else {
        return;
    };
    if let Some(folder) = file.parent() {
        let _ = fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(folder);
    }
    if let Ok(mut file) = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(file)
    {
        let _ = write!(file, "{display}\n{token}");
    }
}

pub(super) fn forget_choice() {
    if let Some(file) = choice_file() {
        let _ = fs::remove_file(file);
    }
}

/// The compositor's own account of where its outputs are.
///
/// Portals can't be relied on for this. Hyprland's says that every screen is at 0,0 and gives
/// its size in pixels rather than desktop units, which would put covers in the wrong place.
struct Outputs {
    queue: EventQueue<OutputList>,
    list: OutputList,
}

#[derive(Default)]
struct OutputList {
    outputs: Vec<Output>,
}

struct Output {
    global: u32,
    display: Display,
}

impl Outputs {
    fn open() -> Result<Self, CaptureError> {
        let failed =
            |error: &dyn fmt::Display| failed("the Wayland desktop can't be reached", error);
        let connection = Connection::connect_to_env().map_err(|error| failed(&error))?;
        let (globals, mut queue) =
            registry_queue_init::<OutputList>(&connection).map_err(|error| failed(&error))?;
        let handle = queue.handle();
        let manager: ZxdgOutputManagerV1 = globals
            .bind(&handle, 2..=3, ())
            .map_err(|error| failed(&error))?;
        let mut list = OutputList::default();
        for global in globals.contents().clone_list() {
            if global.interface == WlOutput::interface().name {
                let output: WlOutput = globals.registry().bind(global.name, 1, &handle, ());
                manager.get_xdg_output(&output, &handle, global.name);
                let display = Display {
                    id: String::new(),
                    name: String::new(),
                    desktop: Rect::default(),
                };
                list.outputs.push(Output {
                    global: global.name,
                    display,
                });
            }
        }
        queue.roundtrip(&mut list).map_err(|error| failed(&error))?;
        list.outputs
            .retain(|output| output.display.desktop.is_usable());
        Ok(Self { queue, list })
    }

    /// The output that the portal shares.
    fn shown(&self, shared: &Shared) -> Result<Display, CaptureError> {
        if shared
            .source_type()
            .is_some_and(|kind| kind != SourceType::MONITOR)
        {
            return Err(CaptureError::Failed(
                "only a whole screen can be protected".into(),
            ));
        }
        let displays = || self.list.outputs.iter().map(|output| &output.display);
        let named = shared
            .mapping_id()
            .and_then(|id| displays().find(|display| display.id == id));
        let claimed = shared
            .position()
            .zip(shared.size())
            .map(|((x, y), (w, h))| {
                Rect::new(f64::from(x), f64::from(y), f64::from(w), f64::from(h))
            });
        let display = named.or_else(|| match self.list.outputs.as_slice() {
            [only] => Some(&only.display),
            // Hyprland's claim could fit the wrong screen, see above.
            _ if std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_some() => None,
            _ => displays().find(|display| Some(display.desktop) == claimed),
        });
        display.cloned().ok_or_else(|| {
            let reason =
                "the desktop doesn't say which screen it shares, so covers can't be placed";
            CaptureError::Failed(reason.into())
        })
    }

    /// The output as it is now.
    fn find(&mut self, id: &str) -> Result<Option<&Display>, CaptureError> {
        let failed = |error: &dyn fmt::Display| failed("the Wayland desktop is gone", error);
        if let Some(guard) = self.queue.prepare_read() {
            match guard.read() {
                Err(WaylandError::Io(error)) if error.kind() == ErrorKind::WouldBlock => {}
                Err(error) => return Err(failed(&error)),
                Ok(_) => {}
            }
        }
        self.queue
            .dispatch_pending(&mut self.list)
            .map_err(|error| failed(&error))?;
        Ok(self
            .list
            .outputs
            .iter()
            .map(|output| &output.display)
            .find(|display| display.id == id))
    }
}

impl Dispatch<WlRegistry, GlobalListContents> for OutputList {
    fn event(
        list: &mut Self,
        _: &WlRegistry,
        event: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::GlobalRemove { name } = event {
            list.outputs.retain(|output| output.global != name);
        }
    }
}

impl Dispatch<ZxdgOutputV1, u32> for OutputList {
    fn event(
        list: &mut Self,
        _: &ZxdgOutputV1,
        event: zxdg_output_v1::Event,
        global: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(output) = list
            .outputs
            .iter_mut()
            .find(|output| output.global == *global)
        else {
            return;
        };
        let display = &mut output.display;
        match event {
            zxdg_output_v1::Event::LogicalPosition { x, y } => {
                (display.desktop.x, display.desktop.y) = (x.into(), y.into());
            }
            zxdg_output_v1::Event::LogicalSize { width, height } => {
                (display.desktop.w, display.desktop.h) = (width.into(), height.into());
            }
            // The connector, such as DP-1.
            zxdg_output_v1::Event::Name { name } => {
                if display.name.is_empty() {
                    display.name.clone_from(&name);
                }
                display.id = name;
            }
            zxdg_output_v1::Event::Description { description } => display.name = description,
            _ => {}
        }
    }
}

delegate_noop!(OutputList: ignore WlOutput);
delegate_noop!(OutputList: ignore ZxdgOutputManagerV1);

/// What has come in from PipeWire.
struct Pictures {
    desktop: Rect,
    max_height: u32,
    /// Set once the format is agreed.
    scaler: Option<(Scaler, VideoFormat)>,
    last: Option<Frame>,
    /// When a picture was first left out because its time is unknown.
    undated: Option<Instant>,
    ended: Option<CaptureError>,
}

/// How far a picture is turned. The binding to PipeWire's own type needs a newer PipeWire than
/// everything else here.
#[repr(C)]
struct Turn(u32);

impl Metadata for Turn {
    const META_TYPE: u32 = spa::sys::SPA_META_VideoTransform;
}

impl Pictures {
    fn agree(&mut self, format: &VideoInfoRaw) -> Result<(), CaptureError> {
        let Rectangle { width, height } = format.size();
        if width == 0 || height == 0 {
            return Err(CaptureError::Failed(
                "the desktop shares an empty picture".into(),
            ));
        }
        let (width, height) = (width as usize, height as usize);
        if self
            .scaler
            .as_ref()
            .is_some_and(|(scaler, _)| scaler.from != (width, height))
        {
            return Err(changed());
        }
        // A screen standing on its side can arrive lying down. Its covers would be misplaced.
        let across = width as f64 / self.desktop.w;
        let down = height as f64 / self.desktop.h;
        if (across / down - 1.0).abs() > 0.01 {
            let reason = "the picture doesn't have the shape of the screen";
            return Err(CaptureError::Failed(reason.into()));
        }
        self.scaler = Some((Scaler::new(width, height, self.max_height), format.format()));
        Ok(())
    }

    /// Makes this buffer's picture the last one. Nothing changes when it has none.
    fn read(&mut self, buffer: &mut Buffer) -> Result<(), CaptureError> {
        let Some((scaler, format)) = &mut self.scaler else {
            return Ok(());
        };
        let header = buffer.find_meta::<MetaHeader>().cloned();
        let turned = buffer.find_meta::<Turn>().is_some_and(|turn| turn.0 != 0);
        let Some(data) = buffer.datas_mut().first_mut() else {
            return Ok(());
        };
        let chunk = data.chunk();
        // "Corrupted" also marks buffers that only bring news about the pointer.
        if chunk.size() == 0
            || chunk.flags().contains(ChunkFlags::CORRUPTED)
            || header
                .as_ref()
                .is_some_and(|h| h.flags().contains(MetaHeaderFlags::CORRUPTED))
        {
            return Ok(());
        }
        if turned {
            return Err(CaptureError::Failed(
                "turned screens aren't supported yet".into(),
            ));
        }
        let Some(captured) = header.and_then(|header| taken_at(header.pts(), self.last.is_some()))
        else {
            self.undated.get_or_insert_with(Instant::now);
            return Ok(());
        };
        let (offset, stride) = (chunk.offset() as usize, usize::try_from(chunk.stride()));
        let pixels = data
            .data()
            .and_then(|bytes| {
                let picture = Picture {
                    bytes: bytes.get(offset..)?,
                    stride: stride.ok()?,
                    red_first: matches!(*format, VideoFormat::RGBx | VideoFormat::RGBA),
                };
                scaler.scale(&picture)
            })
            .ok_or_else(|| CaptureError::Failed("the desktop's pictures can't be read".into()))?;
        self.last = Some(Frame {
            captured,
            width: scaler.width as u32,
            height: scaler.height as u32,
            desktop: self.desktop,
            pixels,
        });
        Ok(())
    }
}

/// Converts the time a compositor put on a picture. `None` when it can't be right.
///
/// Compositors use the clock behind `Instant`, but nothing makes them. A fresh picture proves
/// that this one does, and from then on (`proven`) an old time only means a slow delivery.
fn taken_at(pts: i64, proven: bool) -> Option<Instant> {
    // In this order, a pause in between makes the result too early instead of too late.
    let now = Instant::now();
    let clock = clock_gettime(ClockId::Monotonic);
    let clock = i128::from(clock.tv_sec) * 1_000_000_000 + i128::from(clock.tv_nsec);
    let age = clock - i128::from(pts);
    // Some give the time at which the picture will reach the screen, a refresh or two ahead.
    if pts <= 0 || age < -100_000_000 || (age > 1_000_000_000 && !proven) {
        return None;
    }
    now.checked_sub(Duration::from_nanos(u64::try_from(age.max(0)).ok()?))
}

/// The connection that pictures come through. Listeners go before what they listen to.
struct Remote {
    _stream_listener: StreamListener<Rc<RefCell<Pictures>>>,
    _registry_listener: registry::Listener,
    _registry: RegistryRc,
    _stream: StreamRc,
    main_loop: MainLoopRc,
}

fn connect(
    remote: OwnedFd,
    node: u32,
    fps: u32,
    pictures: &Rc<RefCell<Pictures>>,
) -> Result<Remote, pipewire::Error> {
    let main_loop = MainLoopRc::new(None)?;
    let core = ContextRc::new(&main_loop, None)?.connect_fd_rc(remote, None)?;
    // When the sharing program crashes, the stream only pauses and the portal says nothing.
    let registry = core.get_registry_rc()?;
    let registry_listener = registry
        .add_listener_local()
        .global_remove({
            let pictures = pictures.clone();
            move |id| {
                if id == node {
                    pictures.borrow_mut().ended.get_or_insert_with(stopped);
                }
            }
        })
        .register();
    let stream = StreamRc::new(
        core,
        "pii-guard",
        properties! {
            *keys::MEDIA_TYPE => "Video",
            *keys::MEDIA_CATEGORY => "Capture",
            *keys::MEDIA_ROLE => "Screen",
        },
    )?;
    let stream_listener = stream
        .add_local_listener_with_user_data(pictures.clone())
        .state_changed(|_, pictures, _, state| {
            let error = match state {
                StreamState::Error(error) => failed("PipeWire reported a problem", error),
                StreamState::Unconnected => stopped(),
                _ => return,
            };
            pictures.borrow_mut().ended.get_or_insert(error);
        })
        .param_changed(|stream, pictures, id, param| {
            let mut format = VideoInfoRaw::new();
            let Some(param) = param.filter(|_| id == ParamType::Format.as_raw()) else {
                return;
            };
            if format.parse(param).is_err() {
                return;
            }
            // On its own line, so that the borrow is over if PipeWire answers with an event.
            let agreed = pictures.borrow_mut().agree(&format);
            let agreed = agreed.and_then(|()| {
                with_pods(buffer_wishes(), |pods| stream.update_params(pods))
                    .map_err(|error| failed("PipeWire can't be used", error))
            });
            if let Err(error) = agreed {
                pictures.borrow_mut().ended.get_or_insert(error);
            }
        })
        .process(|stream, pictures| {
            let mut pictures = pictures.borrow_mut();
            // Oldest first. Dropping a buffer hands it back to the compositor.
            while let Some(mut buffer) = stream.dequeue_buffer() {
                if let Err(error) = pictures.read(&mut buffer) {
                    pictures.ended.get_or_insert(error);
                }
            }
        })
        .register()?;
    with_pods(vec![format_wishes(fps)], |pods| {
        stream.connect(
            Direction::Input,
            Some(node),
            // Without DONT_RECONNECT, PipeWire could pick something else to show once the screen
            // is gone.
            StreamFlags::AUTOCONNECT | StreamFlags::MAP_BUFFERS | StreamFlags::DONT_RECONNECT,
            pods,
        )
    })?;
    Ok(Remote {
        _stream_listener: stream_listener,
        _registry_listener: registry_listener,
        _registry: registry,
        _stream: stream,
        main_loop,
    })
}

/// Plain 8-bit pictures of any size, at most `fps` times a second. Leaving out modifiers tells
/// the compositor that buffers on the graphics card can't be used.
fn format_wishes(fps: u32) -> Object {
    let id = |id| Value::Id(Id(id));
    let formats = [
        VideoFormat::BGRx,
        VideoFormat::BGRA,
        VideoFormat::RGBx,
        VideoFormat::RGBA,
    ]
    .map(|format| Id(format.as_raw()));
    let rate = |num| Fraction { num, denom: 1 };
    let size = |side| Rectangle {
        width: side,
        height: side,
    };
    Object {
        type_: SpaTypes::ObjectParamFormat.as_raw(),
        id: ParamType::EnumFormat.as_raw(),
        properties: [
            (FormatProperties::MediaType, id(MediaType::Video.as_raw())),
            (
                FormatProperties::MediaSubtype,
                id(MediaSubtype::Raw.as_raw()),
            ),
            (
                FormatProperties::VideoFormat,
                Value::Choice(ChoiceValue::Id(Choice(
                    ChoiceFlags::empty(),
                    ChoiceEnum::Enum {
                        default: formats[0],
                        alternatives: formats.to_vec(),
                    },
                ))),
            ),
            (
                FormatProperties::VideoSize,
                Value::Choice(ChoiceValue::Rectangle(Choice(
                    ChoiceFlags::empty(),
                    ChoiceEnum::Range {
                        default: size(1024),
                        min: size(1),
                        max: size(1 << 15),
                    },
                ))),
            ),
            // Zero stands for "whenever something changes".
            (
                FormatProperties::VideoFramerate,
                Value::Choice(ChoiceValue::Fraction(Choice(
                    ChoiceFlags::empty(),
                    ChoiceEnum::Range {
                        default: rate(0),
                        min: rate(0),
                        max: rate(1000),
                    },
                ))),
            ),
            (
                FormatProperties::VideoMaxFramerate,
                Value::Choice(ChoiceValue::Fraction(Choice(
                    ChoiceFlags::empty(),
                    ChoiceEnum::Range {
                        default: rate(fps.max(1)),
                        min: rate(1),
                        max: rate(fps.max(1)),
                    },
                ))),
            ),
        ]
        .map(|(key, value)| Property::new(key.as_raw(), value))
        .into(),
    }
}

/// Buffers in ordinary memory, with the time and the turn of each picture.
fn buffer_wishes() -> Vec<Object> {
    let kinds = 1 << DataType::MemPtr.as_raw() | 1 << DataType::MemFd.as_raw();
    let extra = |kind: u32, size: usize| Object {
        type_: SpaTypes::ObjectParamMeta.as_raw(),
        id: ParamType::Meta.as_raw(),
        properties: vec![
            Property::new(spa::sys::SPA_PARAM_META_type, Value::Id(Id(kind))),
            Property::new(spa::sys::SPA_PARAM_META_size, Value::Int(size as i32)),
        ],
    };
    vec![
        Object {
            type_: SpaTypes::ObjectParamBuffers.as_raw(),
            id: ParamType::Buffers.as_raw(),
            properties: vec![Property::new(
                spa::sys::SPA_PARAM_BUFFERS_dataType,
                Value::Choice(ChoiceValue::Int(Choice(
                    ChoiceFlags::empty(),
                    ChoiceEnum::Flags {
                        default: kinds,
                        flags: vec![],
                    },
                ))),
            )],
        },
        extra(MetaHeader::META_TYPE, size_of::<MetaHeader>()),
        extra(Turn::META_TYPE, size_of::<Turn>()),
    ]
}

/// Calls `use_pods` with the objects in the form that PipeWire takes.
fn with_pods(
    objects: Vec<Object>,
    use_pods: impl FnOnce(&mut [&Pod]) -> Result<(), pipewire::Error>,
) -> Result<(), pipewire::Error> {
    let bytes: Vec<Vec<u8>> = objects
        .into_iter()
        .filter_map(|object| {
            let written =
                PodSerializer::serialize(Cursor::new(Vec::new()), &Value::Object(object)).ok()?;
            Some(written.0.into_inner())
        })
        .collect();
    let mut pods: Vec<&Pod> = bytes
        .iter()
        .filter_map(|bytes| Pod::from_bytes(bytes))
        .collect();
    use_pods(&mut pods)
}
