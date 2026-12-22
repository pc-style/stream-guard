use std::{
    process::{self, Command, Stdio},
    ptr::NonNull,
    slice,
    sync::{
        Arc, Condvar, Mutex, MutexGuard, PoisonError,
        mpsc::{self, Sender},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use block2::{DynBlock, RcBlock};
use dispatch2::{DispatchQoS, DispatchQueue, DispatchRetained, GlobalQueueIdentifier};
use objc2::{
    AllocAnyThread, DefinedClass, Message, define_class, msg_send,
    rc::{Retained, autoreleasepool},
    runtime::ProtocolObject,
};
use objc2_color_sync::{
    ColorSyncDeviceCopyDeviceInfo, kColorSyncDeviceDescription, kColorSyncDisplayDeviceClass,
};
use objc2_core_foundation::{CFDictionary, CFNumber, CFRetained, CFString, CFType, CFUUID, CGRect};
use objc2_core_graphics::{
    CGDirectDisplayID, CGDisplayBounds, CGDisplayCopyDisplayMode, CGDisplayIsAsleep,
    CGDisplayIsBuiltin, CGDisplayMode, CGError, CGGetActiveDisplayList, CGMainDisplayID,
    CGPreflightScreenCaptureAccess, CGRectMakeWithDictionaryRepresentation,
    CGRequestScreenCaptureAccess, CGWindowListCopyWindowInfo, CGWindowListOption,
    kCGColorSpaceSRGB, kCGNullWindowID, kCGWindowOwnerPID,
};
use objc2_core_media::{CMClock, CMSampleBuffer, CMTime, CMTimeFlags};
use objc2_core_video::{
    CVGetCurrentHostTime, CVGetHostClockFrequency, CVPixelBuffer, CVPixelBufferGetBaseAddress,
    CVPixelBufferGetBytesPerRow, CVPixelBufferGetHeight, CVPixelBufferGetPixelFormatType,
    CVPixelBufferGetWidth, CVPixelBufferLockBaseAddress, CVPixelBufferLockFlags,
    CVPixelBufferUnlockBaseAddress, kCVPixelFormatType_32BGRA, kCVReturnSuccess,
};
use objc2_foundation::{NSArray, NSError, NSObject, NSObjectProtocol, NSString};
use objc2_screen_capture_kit::{
    SCContentFilter, SCDisplay, SCFrameStatus, SCShareableContent, SCStream, SCStreamConfiguration,
    SCStreamDelegate, SCStreamErrorCode, SCStreamErrorDomain, SCStreamFrameInfoContentRect,
    SCStreamFrameInfoContentScale, SCStreamFrameInfoDisplayTime, SCStreamFrameInfoScaleFactor,
    SCStreamFrameInfoStatus, SCStreamOutput, SCStreamOutputType,
};
use pii_guard_core::{Frame, Rect};

use crate::{CaptureError, Display, FrameSink, Options};

/// How long the system may take to answer a request or to send a stream's first picture.
const ANSWER_LIMIT: Duration = Duration::from_secs(5);

/// How often to ask the system whether the display and the permission are still there.
const CHECK_EVERY: Duration = Duration::from_secs(1);

/// How long after its capture time a picture may have been copied. The engine allows for as much.
const EXPOSURE: Duration = Duration::from_millis(50);

/// How long a stream may be silent, on top of the time between two samples, before it is woken.
const SILENCE: Duration = Duration::from_millis(120);

pub(crate) struct Capture {
    display: Display,
    leaves_out_own_windows: bool,
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl Capture {
    pub(crate) fn start(options: &Options, sink: FrameSink) -> Result<Self, CaptureError> {
        let shared = Arc::new(Shared::new());
        let (opened, result) = mpsc::channel();
        let thread = thread::Builder::new()
            .name("capture".into())
            .spawn({
                let shared = shared.clone();
                let options = options.clone();
                move || run(options, shared, &opened, sink)
            })
            .map_err(|error| CaptureError::Failed(format!("no thread to run on: {error}")))?;
        let (display, leaves_out_own_windows) = result
            .recv()
            .unwrap_or_else(|_| Err(CaptureError::Failed("it ended while starting".into())))?;
        Ok(Self {
            display,
            leaves_out_own_windows,
            shared,
            thread: Some(thread),
        })
    }

    pub(crate) fn display(&self) -> &Display {
        &self.display
    }

    pub(crate) fn leaves_out_own_windows(&self) -> bool {
        self.leaves_out_own_windows
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        self.shared.lock().stopped = true;
        self.shared.changed.notify_all();
        // The sink may drop the capture. It runs on the capture thread, which can't wait for
        // itself, and checks for the stop before it calls the sink again.
        if let Some(thread) = self.thread.take()
            && thread.thread().id() != thread::current().id()
        {
            let _ = thread.join();
        }
    }
}

pub(crate) fn displays() -> Result<Vec<Display>, CaptureError> {
    let mut ids = [0; 32];
    let mut count = 0;
    // SAFETY: there is room for as many displays as the call may write, and for their number.
    let result = unsafe { CGGetActiveDisplayList(ids.len() as u32, ids.as_mut_ptr(), &mut count) };
    if result != CGError::Success {
        return Err(CaptureError::Failed(format!(
            "displays can't be listed ({})",
            result.0
        )));
    }
    Ok(ids
        .into_iter()
        .take(count as usize)
        .filter_map(describe)
        .collect())
}

pub(crate) fn has_permission() -> bool {
    CGPreflightScreenCaptureAccess()
}

pub(crate) fn request_permission() {
    // The system shows its dialog only the first time an app asks.
    if !CGRequestScreenCaptureAccess() {
        let _ = Command::new("/usr/bin/open")
            .arg("x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

/// The capture thread. It alone calls the sink, so once it is done no call can follow.
fn run(
    options: Options,
    shared: Arc<Shared>,
    opened: &Sender<Result<(Display, bool), CaptureError>>,
    mut sink: FrameSink,
) {
    let mut session = match autoreleasepool(|_| Session::open(options, shared)) {
        Ok(session) => session,
        Err(error) => {
            let _ = opened.send(Err(error));
            return;
        }
    };
    let _ = opened.send(Ok((
        session.stream.display.clone(),
        session.leaves_out_own_windows,
    )));
    loop {
        match autoreleasepool(|_| session.next_frame()) {
            Ok(Some(frame)) => sink(Ok(frame)),
            Ok(None) => return,
            Err(error) => {
                // Before the stream is stopped, which can take a while.
                sink(Err(error));
                return;
            }
        }
    }
}

struct Session {
    options: Options,
    shared: Arc<Shared>,
    stream: Stream,
    leaves_out_own_windows: bool,
    /// The capture time of the newest frame.
    sent: Option<Instant>,
}

impl Session {
    fn open(mut options: Options, shared: Arc<Shared>) -> Result<Self, CaptureError> {
        let mut stream = Stream::open(&options, &shared)?;
        options.display_id = Some(stream.display.id.clone());
        if !stream.leaves_out_this_app && own_windows_on_screen() {
            // The app's first window may have opened after the system listed the apps.
            stream = Stream::open(&options, &shared)?;
        }
        let leaves_out_own_windows = stream.leaves_out_this_app || !own_windows_on_screen();
        Ok(Self {
            options,
            shared,
            stream,
            leaves_out_own_windows,
            sent: None,
        })
    }

    /// Waits for the next frame. `None` when the capture was dropped.
    fn next_frame(&mut self) -> Result<Option<Frame>, CaptureError> {
        let interval = Duration::from_secs(1) / self.options.fps.max(1);
        let waiting_since = Instant::now();
        loop {
            let limit = if self.stream.has_begun {
                // Longer than the time between two samples, however low the rate is.
                Duration::from_secs(1) + interval
            } else {
                ANSWER_LIMIT
            };
            let desktop = self.stream.display.desktop;
            self.shared.watch_display(self.stream.display_id, desktop);
            let picture = match self.shared.next(self.sent, SILENCE + interval)? {
                Next::Stopped => return Ok(None),
                Next::Picture(picture) => Some(picture),
                Next::Quiet if waiting_since.elapsed() < limit => {
                    self.stream.wake(&self.options);
                    continue;
                }
                Next::Quiet if self.stream.has_begun => None,
                Next::Quiet => {
                    return Err(CaptureError::Failed("the system sends no picture".into()));
                }
            };

            // The system can't leave out an app that has no windows yet. Its first window may be
            // in this picture, so the picture is dropped.
            let own_window = self.leaves_out_own_windows
                && !self.stream.leaves_out_this_app
                && own_windows_on_screen();
            let Some(picture) = picture.filter(|_| !own_window) else {
                // A new stream always begins with a picture of the screen as it is now.
                let stream = Stream::open(&self.options, &self.shared)?;
                if stream.display.desktop != desktop {
                    return Err(display_changed());
                }
                if own_window && !stream.leaves_out_this_app {
                    return Err(CaptureError::Failed(
                        "its own windows can't be left out".into(),
                    ));
                }
                self.stream = stream;
                continue;
            };

            if CGDisplayIsAsleep(self.stream.display_id) {
                return Err(display_asleep());
            }
            if rect(CGDisplayBounds(self.stream.display_id)) != desktop {
                return Err(display_changed());
            }
            let frame = picture
                .frame(desktop)
                .ok_or_else(|| CaptureError::Failed("a picture can't be read".into()))?;
            self.sent = Some(frame.captured);
            self.stream.has_begun = true;
            return Ok(Some(frame));
        }
    }
}

/// What the system's threads and the capture thread tell each other.
struct Shared {
    clock: HostClock,
    state: Mutex<State>,
    changed: Condvar,
}

struct State {
    /// The capture was dropped.
    stopped: bool,
    ended: Option<CaptureError>,
    /// Counts the streams. Only the newest one may change what follows.
    stream: u32,
    /// What the display shows, as far as is known.
    picture: Option<Picture>,
    layout: Option<Layout>,
    /// When the display was last checked.
    checked: Instant,
    /// When a check began that the system hasn't answered yet.
    checking: Option<Instant>,
}

enum Next {
    Stopped,
    Picture(Picture),
    /// Nothing new has come for too long.
    Quiet,
}

impl Shared {
    fn new() -> Self {
        Self {
            clock: HostClock::new(),
            state: Mutex::new(State {
                stopped: false,
                ended: None,
                stream: 0,
                picture: None,
                layout: None,
                checked: Instant::now(),
                checking: None,
            }),
            changed: Condvar::new(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        // Every change to the state is complete in itself, so a panic can't leave it half done.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Makes room for a new stream, and ignores the ones before it from now on.
    fn begin_stream(&self) -> u32 {
        let mut state = self.lock();
        state.stream += 1;
        state.picture = None;
        state.layout = None;
        state.stream
    }

    /// Takes in what the system sent for a stream.
    fn receive(&self, stream: u32, sample: &CMSampleBuffer) {
        let info = Info::of(sample);
        let mut state = self.lock();
        if state.stream != stream {
            return;
        }
        let now = Instant::now();
        let time = info
            .ticks
            .and_then(|ticks| self.clock.instant(ticks))
            .map(|time| time.min(now));
        match (info.status, time) {
            (Some(SCFrameStatus::Complete | SCFrameStatus::Started), Some(captured)) => {
                if *state.layout.get_or_insert(info.layout) != info.layout {
                    state.ended.get_or_insert_with(display_changed);
                }
                // SAFETY: the sample is valid during this call, and the image is retained.
                let pixels = unsafe { sample.image_buffer() };
                // macOS 27 can hold back a change on a still screen. The next change then comes
                // under the time of the one held back, so the pixels may be newer than their
                // time, but not newer than now.
                let in_time = now.saturating_duration_since(captured) <= EXPOSURE;
                state.picture = pixels.map(|pixels| Picture {
                    pixels,
                    captured: if in_time { captured } else { now },
                    is_certain: in_time,
                });
            }
            // Nothing has changed up to this time, which can be long ago. Without a time it
            // confirms nothing.
            (Some(SCFrameStatus::Idle), time) => {
                if let (Some(picture), Some(time)) = (&mut state.picture, time)
                    && time >= picture.captured
                {
                    picture.captured = time;
                    picture.is_certain = true;
                }
            }
            // The display went blank, or updates are suspended. A later "nothing changed" must
            // not bring the old picture back.
            _ => state.picture = None,
        }
        drop(state);
        self.changed.notify_all();
    }

    fn end(&self, stream: u32, error: CaptureError) {
        let mut state = self.lock();
        if state.stream == stream {
            state.ended.get_or_insert(error);
            drop(state);
            self.changed.notify_all();
        }
    }

    /// Waits up to `limit` for a picture newer than `sent`.
    fn next(&self, sent: Option<Instant>, limit: Duration) -> Result<Next, CaptureError> {
        let began = Instant::now();
        let mut state = self.lock();
        loop {
            if state.stopped {
                return Ok(Next::Stopped);
            }
            if let Some(error) = &state.ended {
                return Err(error.clone());
            }
            if state
                .checking
                .is_some_and(|began| began.elapsed() > ANSWER_LIMIT)
            {
                return Err(no_answer());
            }
            if let Some(picture) = &state.picture
                && picture.is_certain
                && Some(picture.captured) > sent
            {
                return Ok(Next::Picture(picture.clone()));
            }
            let left = limit.saturating_sub(began.elapsed());
            if left.is_zero() {
                return Ok(Next::Quiet);
            }
            state = self
                .changed
                .wait_timeout(state, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }

    /// Checks every second that the display is still there, in the same place, and that this
    /// app may still record it.
    ///
    /// A stream can go on after any of these changed. The display functions of Core Graphics may
    /// not help, because in a process without a run loop they can keep giving old answers.
    fn watch_display(self: &Arc<Self>, id: CGDirectDisplayID, desktop: Rect) {
        let mut state = self.lock();
        if state.checking.is_some() || state.checked.elapsed() < CHECK_EVERY {
            return;
        }
        state.checking = Some(Instant::now());
        drop(state);
        let shared = self.clone();
        ask_for_content(move |content| {
            let display = content.and_then(|content| find_display(content, |other| other == id));
            let error = match display {
                // SAFETY: a plain getter.
                Ok(display) if rect(unsafe { display.frame() }) == desktop => None,
                Ok(_) => Some(display_changed()),
                Err(error) => Some(error),
            };
            let mut state = shared.lock();
            state.checked = Instant::now();
            state.checking = None;
            if let Some(error) = error {
                state.ended.get_or_insert(error);
                drop(state);
                shared.changed.notify_all();
            }
        });
    }
}

/// Turns the system's clock ticks into `Instant`s, which count the same clock.
struct HostClock {
    instant: Instant,
    ticks: u64,
    ticks_per_second: u64,
}

impl HostClock {
    fn new() -> Self {
        // The two are read one after the other. As `Instant` comes first, a pause in between
        // makes every time earlier and never later. The best of a few tries keeps it tiny.
        let read = |_| {
            let instant = Instant::now();
            let ticks = CVGetCurrentHostTime();
            (instant.elapsed(), instant, ticks)
        };
        let (_, instant, ticks) =
            (1..10).map(read).fold(
                read(0),
                |best, other| {
                    if other.0 < best.0 { other } else { best }
                },
            );
        Self {
            instant,
            ticks,
            ticks_per_second: (CVGetHostClockFrequency() as u64).max(1),
        }
    }

    /// Rounds to earlier.
    fn instant(&self, ticks: u64) -> Option<Instant> {
        let nanos = u128::from(ticks.abs_diff(self.ticks)) * 1_000_000_000;
        let per_second = u128::from(self.ticks_per_second);
        let duration = |nanos| u64::try_from(nanos).ok().map(Duration::from_nanos);
        if ticks >= self.ticks {
            self.instant.checked_add(duration(nanos / per_second)?)
        } else {
            self.instant
                .checked_sub(duration(nanos.div_ceil(per_second))?)
        }
    }
}

/// What a sample says about itself.
struct Info {
    status: Option<SCFrameStatus>,
    /// When it was on screen, on the system's clock.
    ticks: Option<u64>,
    layout: Layout,
}

/// How the display is fitted into the picture. When it changes, the picture no longer shows the
/// area that capture began with.
#[derive(Clone, Copy, PartialEq)]
struct Layout {
    content: Option<CGRect>,
    content_scale: Option<f64>,
    scale_factor: Option<f64>,
}

impl Info {
    fn of(sample: &CMSampleBuffer) -> Self {
        // SAFETY: the system documents these as an array with one dictionary per sample, whose
        // keys are the strings used below.
        let info = unsafe {
            sample
                .sample_attachments_array(false)
                .and_then(|attachments| {
                    attachments
                        .cast_unchecked::<CFDictionary<CFString, CFType>>()
                        .get(0)
                })
        };
        let value = |key: &NSString| info.as_ref()?.get(key.as_ref());
        let number = |key| value(key)?.downcast::<CFNumber>().ok();
        // SAFETY: the keys are constants that the system defines since macOS 12.3.
        unsafe {
            Self {
                status: number(SCStreamFrameInfoStatus)
                    .and_then(|status| status.as_i64())
                    .map(|status| SCFrameStatus(status as isize)),
                ticks: number(SCStreamFrameInfoDisplayTime)
                    .and_then(|time| time.as_i64())
                    .and_then(|time| u64::try_from(time).ok())
                    .or_else(|| ticks(sample.presentation_time_stamp())),
                layout: Layout {
                    content: value(SCStreamFrameInfoContentRect).and_then(|rect| rect_from(&rect)),
                    content_scale: number(SCStreamFrameInfoContentScale)
                        .and_then(|scale| scale.as_f64()),
                    scale_factor: number(SCStreamFrameInfoScaleFactor)
                        .and_then(|scale| scale.as_f64()),
                },
            }
        }
    }
}

fn ticks(time: CMTime) -> Option<u64> {
    // Copied out because the struct is packed.
    let flags = time.flags;
    let usable =
        flags.contains(CMTimeFlags::Valid) && !flags.intersects(CMTimeFlags::ImpliedValueFlagsMask);
    // SAFETY: only converts a number, which was just checked to be one.
    usable.then(|| unsafe { CMClock::convert_host_time_to_system_units(time) })
}

fn rect_from(value: &CFType) -> Option<CGRect> {
    let mut rect = CGRect::default();
    // SAFETY: the call checks what the dictionary contains, and `rect` can be written to.
    let found = unsafe {
        CGRectMakeWithDictionaryRepresentation(value.downcast_ref::<CFDictionary>(), &mut rect)
    };
    found.then_some(rect)
}

#[derive(Clone)]
struct Picture {
    pixels: CFRetained<CVPixelBuffer>,
    captured: Instant,
    /// Whether it was on screen then. If not, that is only the latest time it can be from.
    is_certain: bool,
}

// SAFETY: Core Foundation counts references atomically, and nothing writes to a pixel buffer
// that the system has handed out for as long as it is retained.
unsafe impl Send for Picture {}

impl Picture {
    fn frame(&self, desktop: Rect) -> Option<Frame> {
        let read_only = CVPixelBufferLockFlags::ReadOnly;
        // SAFETY: the buffer is valid, and unlocked below with the same flags.
        if unsafe { CVPixelBufferLockBaseAddress(&self.pixels, read_only) } != kCVReturnSuccess {
            return None;
        }
        // SAFETY: locked just above.
        let frame = unsafe { self.copy(desktop) };
        // SAFETY: as above, and the copy keeps no pointer into the buffer.
        unsafe { CVPixelBufferUnlockBaseAddress(&self.pixels, read_only) };
        frame
    }

    /// # Safety
    ///
    /// The buffer must be locked.
    unsafe fn copy(&self, desktop: Rect) -> Option<Frame> {
        let width = CVPixelBufferGetWidth(&self.pixels);
        let height = CVPixelBufferGetHeight(&self.pixels);
        let stride = CVPixelBufferGetBytesPerRow(&self.pixels);
        let start = CVPixelBufferGetBaseAddress(&self.pixels)
            .cast::<u8>()
            .cast_const();
        let row_bytes = width * 4;
        if CVPixelBufferGetPixelFormatType(&self.pixels) != kCVPixelFormatType_32BGRA
            || start.is_null()
            || stride < row_bytes
        {
            return None;
        }
        let mut pixels = Vec::with_capacity(row_bytes * height);
        for y in 0..height {
            // SAFETY: a locked BGRA buffer has `height` rows that are `stride` bytes apart, and
            // each holds at least `row_bytes` bytes.
            pixels.extend_from_slice(unsafe {
                slice::from_raw_parts(start.add(y * stride), row_bytes)
            });
        }
        Some(Frame {
            captured: self.captured,
            width: width as u32,
            height: height as u32,
            desktop,
            pixels,
        })
    }
}

/// A running stream, which stops when dropped.
struct Stream {
    stream: Retained<SCStream>,
    display: Display,
    display_id: CGDirectDisplayID,
    /// Of its pictures, in pixels.
    size: (usize, usize),
    is_faster: bool,
    /// Whether it leaves out every window of this process, also ones that open later.
    leaves_out_this_app: bool,
    /// Whether a frame has come from it.
    has_begun: bool,
    // The system may not keep these alive itself.
    _output: Retained<Output>,
    _queue: DispatchRetained<DispatchQueue>,
}

impl Stream {
    fn open(options: &Options, shared: &Arc<Shared>) -> Result<Self, CaptureError> {
        // Asking for the content without permission would make the system show its dialog.
        if !has_permission() {
            return Err(CaptureError::PermissionNeeded);
        }
        let content = shareable_content()?;
        let source = find_display(&content, |id| match &options.display_id {
            Some(wanted) => uuid(id).and_then(|uuid| uuid_text(&uuid)).as_ref() == Some(wanted),
            None => id == CGMainDisplayID(),
        })?;
        // SAFETY: plain getters.
        let (display_id, frame) = unsafe { (source.displayID(), rect(source.frame())) };
        // This also connects the process to the window server. Without that, making a filter
        // ends a process that has no user interface.
        let display = describe(display_id).ok_or(CaptureError::DisplayNotFound)?;
        if display.desktop != frame {
            return Err(display_changed());
        }

        let own_pid = process::id();
        // SAFETY: plain getters.
        let this_app = unsafe { content.applications() }
            .iter()
            .find(|app| u32::try_from(unsafe { app.processID() }) == Ok(own_pid));
        let left_out: Vec<_> = this_app.into_iter().collect();
        // SAFETY: called with objects that the system just listed.
        let filter = unsafe {
            SCContentFilter::initWithDisplay_excludingApplications_exceptingWindows(
                SCContentFilter::alloc(),
                &source,
                &NSArray::from_retained_slice(&left_out),
                &NSArray::new(),
            )
        };

        let size = picture_size(
            display.desktop,
            pixels_per_point(display_id),
            options.max_height,
        );
        let configuration = configuration(options, size, false);

        let id = shared.begin_stream();
        let output = Output::new(Link {
            shared: shared.clone(),
            stream: id,
        });
        let queue = DispatchQueue::new_with_target(
            "dev.pcstyle.pii-guard.capture",
            None,
            Some(&DispatchQueue::global_queue(
                GlobalQueueIdentifier::QualityOfService(DispatchQoS::UserInitiated),
            )),
        );
        // SAFETY: the filter and the configuration are complete, and the output may be called on
        // any thread.
        let stream = unsafe {
            let stream = SCStream::initWithFilter_configuration_delegate(
                SCStream::alloc(),
                &filter,
                &configuration,
                Some(ProtocolObject::from_ref(&*output)),
            );
            stream
                .addStreamOutput_type_sampleHandlerQueue_error(
                    ProtocolObject::from_ref(&*output),
                    SCStreamOutputType::Screen,
                    Some(&queue),
                )
                .map_err(|error| failure(&error))?;
            stream
        };
        let stream = Self {
            stream,
            display,
            display_id,
            size,
            is_faster: false,
            leaves_out_this_app: !left_out.is_empty(),
            has_begun: false,
            _output: output,
            _queue: queue,
        };
        // SAFETY: the block may be called on any thread.
        wait_for(|done| unsafe { stream.stream.startCaptureWithCompletionHandler(Some(done)) })?;
        Ok(stream)
    }

    /// Asks for new pictures of a screen that seems still.
    ///
    /// On a still screen macOS 27 stops confirming that nothing changed, and may hold back the
    /// next change. A new frame rate makes it send a few pictures. The same settings again don't.
    fn wake(&mut self, options: &Options) {
        self.is_faster = !self.is_faster;
        let configuration = configuration(options, self.size, self.is_faster);
        // Nobody waits for the answer, because a stream that stays silent is opened again.
        // SAFETY: the configuration is complete, and the handler may be left out.
        unsafe {
            self.stream
                .updateConfiguration_completionHandler(&configuration, None);
        }
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        // It fails when the stream has already ended, which is just as good.
        // SAFETY: the block may be called on any thread.
        let _ =
            wait_for(|done| unsafe { self.stream.stopCaptureWithCompletionHandler(Some(done)) });
    }
}

/// `faster` changes the frame rate by as little as possible.
fn configuration(
    options: &Options,
    (width, height): (usize, usize),
    faster: bool,
) -> Retained<SCStreamConfiguration> {
    let fps = i32::try_from(options.fps.max(1)).unwrap_or(i32::MAX);
    let fps = fps.saturating_add(faster.into());
    // SAFETY: all values are ones the system documents as valid.
    unsafe {
        let configuration = SCStreamConfiguration::new();
        configuration.setWidth(width);
        configuration.setHeight(height);
        configuration.setMinimumFrameInterval(CMTime::new(1, fps));
        configuration.setPixelFormat(kCVPixelFormatType_32BGRA);
        configuration.setColorSpaceName(kCGColorSpaceSRGB);
        configuration.setShowsCursor(options.cursor);
        // Up to three pictures are in use here at once. If the system ran out of buffers, it
        // could skip a change and then say that nothing changed.
        configuration.setQueueDepth(6);
        configuration
    }
}

/// Where a stream's callbacks go.
struct Link {
    shared: Arc<Shared>,
    stream: u32,
}

define_class!(
    // SAFETY: NSObject asks nothing of its subclasses, and this one has no `Drop`.
    #[unsafe(super(NSObject))]
    #[ivars = Link]
    struct Output;

    // SAFETY: NSObject does all of it.
    unsafe impl NSObjectProtocol for Output {}

    // SAFETY: the method has the signature that the protocol gives it.
    unsafe impl SCStreamOutput for Output {
        #[unsafe(method(stream:didOutputSampleBuffer:ofType:))]
        fn did_output(&self, _: &SCStream, sample: &CMSampleBuffer, kind: SCStreamOutputType) {
            if kind == SCStreamOutputType::Screen {
                let link = self.ivars();
                autoreleasepool(|_| link.shared.receive(link.stream, sample));
            }
        }
    }

    // SAFETY: the method has the signature that the protocol gives it.
    unsafe impl SCStreamDelegate for Output {
        #[unsafe(method(stream:didStopWithError:))]
        fn did_stop(&self, _: &SCStream, error: &NSError) {
            let link = self.ivars();
            link.shared.end(link.stream, failure(error));
        }
    }

    // Belongs to `SCStreamDelegate` too, but only since macOS 14. Debug builds would panic on
    // older systems if it were declared there.
    impl Output {
        /// Presenter Overlay shrinks and moves the screen inside the picture, so covers would end
        /// up in the wrong place.
        #[unsafe(method(outputVideoEffectDidStartForStream:))]
        fn did_start_overlay(&self, _: &SCStream) {
            let link = self.ivars();
            let error = "Presenter Overlay is on, turn it off in the menu bar";
            link.shared.end(link.stream, CaptureError::Failed(error.into()));
        }
    }
);

impl Output {
    fn new(link: Link) -> Retained<Self> {
        let this = Self::alloc().set_ivars(link);
        // SAFETY: NSObject's `init` takes nothing and returns the object.
        unsafe { msg_send![super(this), init] }
    }
}

/// Runs something that takes a completion handler, and waits until the system has called it.
fn wait_for(call: impl FnOnce(&DynBlock<dyn Fn(*mut NSError)>)) -> Result<(), CaptureError> {
    let (done, answer) = mpsc::channel();
    let block = RcBlock::new(move |error: *mut NSError| {
        // SAFETY: null, or an error that is valid during this call.
        let error = unsafe { error.as_ref() };
        let _ = done.send(error.map_or(Ok(()), |error| Err(failure(error))));
    });
    call(&block);
    answer
        .recv_timeout(ANSWER_LIMIT)
        .unwrap_or_else(|_| Err(no_answer()))
}

/// Lists the displays, windows and apps that can be recorded. The system calls `then` on a thread
/// of its own.
fn ask_for_content(
    then: impl Fn(Result<&SCShareableContent, CaptureError>) + Send + Sync + 'static,
) {
    let block = RcBlock::new(
        move |content: *mut SCShareableContent, error: *mut NSError| {
            // SAFETY: each is null or valid during this call.
            let (content, error) = unsafe { (content.as_ref(), error.as_ref()) };
            then(content.ok_or_else(|| error.map_or_else(no_answer, failure)));
        },
    );
    // SAFETY: the block may be called on any thread, because `then` may. Windows that aren't on
    // screen are included, because this app may have no others.
    unsafe {
        SCShareableContent::getShareableContentExcludingDesktopWindows_onScreenWindowsOnly_completionHandler(
            false, false, &block,
        );
    }
}

fn shareable_content() -> Result<Retained<SCShareableContent>, CaptureError> {
    struct Content(Retained<SCShareableContent>);
    // SAFETY: it is a list that never changes, and Apple marks it as safe to send.
    unsafe impl Send for Content {}

    let (done, answer) = mpsc::channel();
    ask_for_content(move |content| {
        let content = content.map(|content| Content(content.retain()));
        let _ = done.send(content);
    });
    let content = answer
        .recv_timeout(ANSWER_LIMIT)
        .unwrap_or_else(|_| Err(no_answer()))?;
    Ok(content.0)
}

fn find_display(
    content: &SCShareableContent,
    wanted: impl Fn(CGDirectDisplayID) -> bool,
) -> Result<Retained<SCDisplay>, CaptureError> {
    // SAFETY: plain getters.
    let displays = unsafe { content.displays() };
    if displays.is_empty() {
        return Err(display_asleep());
    }
    displays
        .iter()
        .find(|display| wanted(unsafe { display.displayID() }))
        .ok_or(CaptureError::DisplayNotFound)
}

/// Whether a window of this process may be visible.
fn own_windows_on_screen() -> bool {
    let windows =
        CGWindowListCopyWindowInfo(CGWindowListOption::OptionOnScreenOnly, kCGNullWindowID);
    let Some(windows) = windows else {
        return true;
    };
    // SAFETY: documented as an array of dictionaries whose keys are strings.
    let windows = unsafe { windows.cast_unchecked::<CFDictionary<CFString, CFType>>() };
    // SAFETY: a constant that the system defines.
    let owner = unsafe { kCGWindowOwnerPID };
    let own_pid = i64::from(process::id());
    windows.iter().any(|window| {
        let pid = window
            .get(owner)
            .and_then(|pid| pid.downcast::<CFNumber>().ok());
        pid.and_then(|pid| pid.as_i64()) == Some(own_pid)
    })
}

/// `None` when the display is gone.
fn describe(id: CGDirectDisplayID) -> Option<Display> {
    let uuid = uuid(id)?;
    let desktop = rect(CGDisplayBounds(id));
    let name = name(&uuid).unwrap_or_else(|| {
        if CGDisplayIsBuiltin(id) {
            "Built-in display"
        } else {
            "Display"
        }
        .into()
    });
    desktop.is_usable().then_some(Display {
        id: uuid_text(&uuid)?,
        name,
        desktop,
    })
}

/// The system keeps this the same for a display. The display's number can change at every start.
fn uuid(id: CGDirectDisplayID) -> Option<CFRetained<CFUUID>> {
    // The function in `objc2-color-sync` panics when the display is gone.
    #[link(name = "ColorSync", kind = "framework")]
    unsafe extern "C-unwind" {
        fn CGDisplayCreateUUIDFromDisplayID(display: CGDirectDisplayID) -> Option<NonNull<CFUUID>>;
    }
    // SAFETY: takes any number, and the caller owns the result.
    unsafe { CGDisplayCreateUUIDFromDisplayID(id).map(|uuid| CFRetained::from_raw(uuid)) }
}

fn uuid_text(uuid: &CFUUID) -> Option<String> {
    Some(CFUUID::new_string(None, Some(uuid))?.to_string())
}

/// AppKit has names too, but only on the main thread.
fn name(uuid: &CFUUID) -> Option<String> {
    // SAFETY: documented as a dictionary whose keys are strings.
    unsafe {
        ColorSyncDeviceCopyDeviceInfo(kColorSyncDisplayDeviceClass, uuid)?
            .cast_unchecked::<CFString, CFType>()
            .get(kColorSyncDeviceDescription)?
            .downcast::<CFString>()
            .ok()
            .map(|name| name.to_string())
    }
}

fn pixels_per_point(id: CGDirectDisplayID) -> f64 {
    let mode = CGDisplayCopyDisplayMode(id);
    let points = CGDisplayMode::width(mode.as_deref());
    let pixels = CGDisplayMode::pixel_width(mode.as_deref());
    if points == 0 || pixels == 0 {
        1.0
    } else {
        pixels as f64 / points as f64
    }
}

fn picture_size(desktop: Rect, pixels_per_point: f64, max_height: u32) -> (usize, usize) {
    let height = (desktop.h * pixels_per_point)
        .round()
        .min(f64::from(max_height))
        .max(1.0);
    let width = (desktop.w * height / desktop.h).round().max(1.0);
    (width as usize, height as usize)
}

fn rect(rect: CGRect) -> Rect {
    Rect::new(
        rect.origin.x,
        rect.origin.y,
        rect.size.width,
        rect.size.height,
    )
}

fn failure(error: &NSError) -> CaptureError {
    // SAFETY: a constant that the system defines since macOS 12.3.
    let from_capture = *error.domain() == *unsafe { SCStreamErrorDomain };
    match SCStreamErrorCode(error.code()) {
        SCStreamErrorCode::UserDeclined if from_capture => CaptureError::PermissionNeeded,
        SCStreamErrorCode::UserStopped if from_capture => {
            CaptureError::Failed("it was ended from the menu bar".into())
        }
        code => CaptureError::Failed(format!("{} ({})", error.localizedDescription(), code.0)),
    }
}

fn no_answer() -> CaptureError {
    CaptureError::Failed("the system doesn't answer".into())
}

fn display_changed() -> CaptureError {
    CaptureError::Failed("the display changed its size or position".into())
}

fn display_asleep() -> CaptureError {
    CaptureError::Failed("the display is asleep or the screen is locked".into())
}
