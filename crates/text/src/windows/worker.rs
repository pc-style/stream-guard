//! A thread that reads one window. All UI Automation calls happen on these threads.

use std::{
    ops::Range,
    sync::{
        Arc,
        mpsc::{Receiver, Sender, channel},
    },
    thread::{self, JoinHandle},
    time::Instant,
};

use pii_guard_core::{Rect, Unreadable};
use windows::{
    Win32::{
        Foundation::{HWND, LPARAM},
        System::{
            Com::{
                CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
                CoUninitialize, SAFEARRAY,
            },
            Ole::{
                SafeArrayAccessData, SafeArrayDestroy, SafeArrayGetDim, SafeArrayGetLBound,
                SafeArrayGetUBound, SafeArrayGetVartype, SafeArrayUnaccessData,
            },
            Variant::{VARIANT, VT_BSTR, VT_R8},
        },
        UI::{
            Accessibility::{
                CUIAutomation8, IUIAutomation2, IUIAutomationCacheRequest, IUIAutomationElement,
                IUIAutomationElementArray, IUIAutomationTextPattern, IUIAutomationTextRange,
                TextPatternRangeEndpoint, TextPatternRangeEndpoint_End,
                TextPatternRangeEndpoint_Start, TextUnit_Character, TextUnit_Line,
                TreeScope_Subtree, UIA_AriaRolePropertyId, UIA_BoundingRectanglePropertyId,
                UIA_ClassNamePropertyId, UIA_ComboBoxControlTypeId, UIA_ControlTypePropertyId,
                UIA_DocumentControlTypeId, UIA_E_TIMEOUT, UIA_EditControlTypeId,
                UIA_FrameworkIdPropertyId, UIA_GroupControlTypeId, UIA_HyperlinkControlTypeId,
                UIA_ImageControlTypeId, UIA_IsOffscreenPropertyId, UIA_IsPasswordPropertyId,
                UIA_LocalizedControlTypePropertyId, UIA_NamePropertyId, UIA_PaneControlTypeId,
                UIA_ScrollBarControlTypeId, UIA_SpinnerControlTypeId, UIA_TextControlTypeId,
                UIA_TextPatternId, UIA_TitleBarControlTypeId, UIA_ValueValuePropertyId,
                UIA_WindowControlTypeId,
            },
            WindowsAndMessaging::{EnumChildWindows, GetTitleBarInfo, TITLEBARINFO},
        },
    },
    core::{BOOL, BSTR},
};

use super::{
    list::{Key, Window, class_name, rect, use_physical_pixels},
    runs::{self, Element, Kind, Piece},
    seek::seek,
    vs_code::is_vs_code,
};

/// How long one request to an app may take, in milliseconds. The default is 20 seconds, which
/// would keep the thread of a hung app stuck for that long.
const CALL_LIMIT: u32 = 2000;
/// How many lines above and below the visible ones to look at for the rest of a wrapped line.
const WRAPPED_LINES: usize = 4;

pub(super) enum Job {
    Read {
        window: Window,
        deadline: Instant,
    },
    /// Finds a part of a piece from the last read.
    Locate {
        piece: usize,
        range: Range<usize>,
    },
}

pub(super) struct Answer {
    pub window: Key,
    /// The number of the job this answers.
    pub job: u64,
    pub result: Outcome,
}

pub(super) enum Outcome {
    Read(Result<WindowText, Unreadable>),
    Located(Option<Vec<Rect>>),
}

/// The text of one window.
pub(super) struct WindowText {
    /// Where the window was.
    pub frame: Rect,
    pub pieces: Vec<Piece>,
    /// Whether there is any text besides the title.
    pub has_content: bool,
    /// For windows with web pages, how much text those hold.
    pub page_text: Option<usize>,
}

/// The reader's end of a thread that reads one window.
pub(super) struct Worker {
    jobs: Sender<(u64, Job)>,
    thread: JoinHandle<()>,
    /// The job it is working on.
    pub busy_with: Option<u64>,
}

impl Worker {
    /// Starts a thread, which ends when the worker is dropped and its last job is done. It holds
    /// `alive` until then.
    pub(super) fn start(window: Key, answers: Sender<Answer>, alive: Arc<()>) -> Option<Self> {
        let (jobs, inbox) = channel();
        let thread = thread::Builder::new()
            .name("pii-guard-text".into())
            .spawn(move || {
                let _alive = alive;
                work(window, &inbox, &answers);
            })
            .ok()?;
        Some(Self {
            jobs,
            thread,
            busy_with: None,
        })
    }

    pub(super) fn send(&mut self, number: u64, job: Job) -> bool {
        let sent = self.jobs.send((number, job)).is_ok();
        self.busy_with = sent.then_some(number);
        sent
    }

    pub(super) fn has_ended(&self) -> bool {
        self.thread.is_finished()
    }
}

fn work(window: Key, jobs: &Receiver<(u64, Job)>, answers: &Sender<Answer>) {
    use_physical_pixels();
    // Declared first, so that it goes last.
    let com = Com::enter();
    let mut session = None;
    for (number, job) in jobs {
        if session.is_none() && com.is_some() {
            session = Session::new().ok();
        }
        let result = match (job, &mut session) {
            (Job::Read { window, deadline }, Some(session)) => {
                Outcome::Read(session.read(&window, deadline))
            }
            (Job::Read { .. }, None) => Outcome::Read(Err(Unreadable::Failed)),
            (Job::Locate { piece, range }, session) => {
                Outcome::Located(session.as_ref().and_then(|s| s.locate(piece, range)))
            }
        };
        let answer = Answer {
            window,
            job: number,
            result,
        };
        if answers.send(answer).is_err() {
            return;
        }
    }
}

/// This thread's place in COM's multithreaded apartment, where Microsoft wants UI Automation
/// clients to be.
struct Com;

impl Com {
    fn enter() -> Option<Self> {
        // SAFETY: this runs on a new thread of our own, so nobody else has set up COM on it.
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }
            .is_ok()
            .then_some(Self)
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        // SAFETY: matches the successful call in `enter`, on the same thread. `work` drops
        // everything made with COM before this.
        unsafe { CoUninitialize() };
    }
}

/// Everything a thread needs to read its window. Never leaves the thread.
struct Session {
    automation: IUIAutomation2,
    request: IUIAutomationCacheRequest,
    /// The text of each piece from the last read, and where to look for it.
    pieces: Vec<(String, Option<Source>)>,
    /// Whether the window belongs to VS Code or an editor made from it. Found out only once.
    is_vs_code: Option<bool>,
}

/// What can say where a text is.
enum Source {
    /// Holds nothing but the text.
    Pattern(IUIAutomationTextPattern),
    Range(IUIAutomationTextRange),
}

// SAFETY, for all calls to UI Automation below: the interfaces are used only on the thread that
// made them, while it is in the multithreaded apartment. The wrappers check results for errors
// and null pointers, and own what they return.
impl Session {
    fn new() -> windows::core::Result<Self> {
        unsafe {
            let automation: IUIAutomation2 =
                CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)?;
            // Reading works without these two. The second keeps it from ever moving the focus.
            let _ = automation.SetTransactionTimeout(CALL_LIMIT);
            let _ = automation.SetAutoSetFocus(false);

            // Fetches everything about all elements on screen in a single request.
            let request = automation.CreateCacheRequest()?;
            for property in [
                UIA_NamePropertyId,
                UIA_ValueValuePropertyId,
                UIA_ControlTypePropertyId,
                UIA_FrameworkIdPropertyId,
                UIA_IsPasswordPropertyId,
                UIA_BoundingRectanglePropertyId,
                UIA_LocalizedControlTypePropertyId,
                UIA_AriaRolePropertyId,
                UIA_ClassNamePropertyId,
            ] {
                request.AddProperty(property)?;
            }
            // Asking for this also makes Chrome work out the position of every line.
            request.AddPattern(UIA_TextPatternId)?;
            request.SetTreeScope(TreeScope_Subtree)?;
            // Not limited to what Windows calls the control view: browsers leave the text in
            // links and table cells out of that.
            let on_screen = automation
                .CreatePropertyCondition(UIA_IsOffscreenPropertyId, &VARIANT::from(false))?;
            request.SetTreeFilter(&on_screen)?;

            Ok(Self {
                automation,
                request,
                pieces: Vec::new(),
                is_vs_code: None,
            })
        }
    }

    fn read(&mut self, window: &Window, deadline: Instant) -> Result<WindowText, Unreadable> {
        self.pieces.clear();
        // These hide the lines they paint from everyone who asks, or give wrong places for them.
        // The disk can be slow, so this isn't done while listing the windows.
        let program = window.program.as_deref().filter(|_| window.is_chromium);
        if *self
            .is_vs_code
            .get_or_insert_with(|| program.is_some_and(is_vs_code))
        {
            return Err(Unreadable::NoText);
        }
        let handle = window.key.handle();
        let root = unsafe {
            self.automation
                .ElementFromHandleBuildCache(handle, &self.request)
        };
        let (mut elements, patterns) = collect(root.map_err(reason)?, deadline)?;
        let pages = runs::pages(&elements);
        if runs::has_painted_text(&elements, &pages) {
            return Err(Unreadable::NoText);
        }

        let mut ranges: Vec<Option<IUIAutomationTextRange>> = vec![None; elements.len()];
        for (i, pattern) in patterns.iter().enumerate() {
            let Some(pattern) = pattern else { continue };
            if !runs::needs_shown_text(&elements, &pages, i) {
                continue;
            }
            check(deadline)?;
            match shown_text(pattern, &elements[i].name) {
                Ok((range, text)) => {
                    elements[i].shown = Some(text);
                    ranges[i] = Some(range);
                }
                // Without the text, the window can't be read in full.
                Err(e) if elements[i].value.is_empty() => return Err(reason(e)),
                Err(_) => {}
            }
        }

        let title = window.has_title.then(|| title_frame(handle, &window.frame));
        let pieces = runs::pieces(&elements, &pages, title);
        self.pieces.extend(pieces.iter().map(|piece| {
            let source = piece.element.and_then(|i| {
                if piece.shown {
                    ranges[i].clone().map(Source::Range)
                } else {
                    patterns[i].clone().map(Source::Pattern)
                }
            });
            (piece.text.clone(), source)
        }));

        let page_text = runs::page_text(&elements, &pages, &pieces, &window.frame);
        // Browsers list their pages late.
        let has_page = window.is_firefox || hosts_chromium(handle);
        Ok(WindowText {
            frame: window.frame,
            has_content: runs::has_content(&elements, &pieces),
            page_text: page_text.or(has_page.then_some(0)),
            pieces,
        })
    }

    fn locate(&self, piece: usize, wanted: Range<usize>) -> Option<Vec<Rect>> {
        let (text, source) = self.pieces.get(piece)?;
        let (before, wanted) = (text.get(..wanted.start)?, text.get(wanted)?);
        if wanted.is_empty() {
            return None;
        }
        unsafe {
            let whole = match source.as_ref()? {
                Source::Pattern(pattern) => pattern.DocumentRange().ok()?,
                Source::Range(range) => range.clone(),
            };
            if text_of(&whole).ok()? != *text {
                return None;
            }

            // Start with nothing, at the beginning. Move the end past what comes before, make
            // that the start, and move the end past the wanted text.
            let part = whole.Clone().ok()?;
            let (start, end) = (TextPatternRangeEndpoint_Start, TextPatternRangeEndpoint_End);
            part.MoveEndpointByRange(end, &whole, start).ok()?;
            seek(before, |by| step(&part, by))?;
            part.MoveEndpointByRange(start, &part, end).ok()?;
            let starts_blank = wanted.starts_with(char::is_whitespace);
            seek(wanted, |by| {
                let (moved, text) = step(&part, by)?;
                // White space in front may belong to what comes before.
                let text = if starts_blank {
                    &text
                } else {
                    text.trim_start()
                };
                Some((moved, text.to_owned()))
            })?;
            line_rects(&part)
        }
    }
}

fn step(range: &IUIAutomationTextRange, by: i32) -> Option<(i32, String)> {
    let end = TextPatternRangeEndpoint_End;
    let moved = unsafe { range.MoveEndpointByUnit(end, TextUnit_Character, by) }.ok()?;
    Some((moved, text_of(range).ok()?))
}

/// All elements below `root`, in reading order, and their text patterns. Only looks at what was
/// fetched along with `root`, so it doesn't talk to the app.
fn collect(
    root: IUIAutomationElement,
    deadline: Instant,
) -> Result<(Vec<Element>, Vec<Option<IUIAutomationTextPattern>>), Unreadable> {
    let mut elements = Vec::new();
    let mut patterns = Vec::new();
    // The open elements, each with the children still to visit. Not recursive, because apps can
    // nest elements deeper than the stack goes.
    let mut open: Vec<(usize, Option<IUIAutomationElementArray>, i32, i32)> = Vec::new();
    let mut next = Some(root);
    loop {
        if let Some(element) = next.take() {
            check(deadline)?;
            elements.push(describe(&element).map_err(reason)?);
            patterns.push(unsafe { element.GetCachedPatternAs(UIA_TextPatternId) }.ok());
            let children = children(&element).map_err(reason)?;
            let count = match &children {
                Some(children) => unsafe { children.Length() }.map_err(reason)?,
                None => 0,
            };
            open.push((elements.len() - 1, children, 0, count));
        }
        let Some((index, children, at, count)) = open.last_mut() else {
            return Ok((elements, patterns));
        };
        match children {
            Some(children) if *at < *count => {
                next = Some(unsafe { children.GetElement(*at) }.map_err(reason)?);
                *at += 1;
            }
            _ => {
                elements[*index].end = elements.len();
                open.pop();
            }
        }
    }
}

fn children(
    element: &IUIAutomationElement,
) -> windows::core::Result<Option<IUIAutomationElementArray>> {
    match unsafe { element.GetCachedChildren() } {
        Ok(children) => Ok(Some(children)),
        // Success without a list means that there are none.
        Err(e) if e.code().is_ok() => Ok(None),
        Err(e) => Err(e),
    }
}

fn describe(element: &IUIAutomationElement) -> windows::core::Result<Element> {
    unsafe {
        let framework = element.CachedFrameworkId().unwrap_or_default();
        let (is_chromium, is_firefox) = (framework == "Chrome", framework == "Gecko");
        // Both describe a canvas as a picture, but leave out something that they say about real
        // ones. With `true`, Windows doesn't fill it in.
        let is_canvas = || {
            let left_out = if is_chromium {
                UIA_LocalizedControlTypePropertyId
            } else {
                UIA_AriaRolePropertyId
            };
            let said = element.GetCachedPropertyValueEx(left_out, true)?;
            windows::core::Result::Ok(text_in(&said).is_none_or(|said| said.is_empty()))
        };
        let control = element.CachedControlType()?;
        let kind = if control == UIA_DocumentControlTypeId {
            if is_chromium || is_firefox {
                Kind::Page
            } else {
                Kind::Document
            }
        } else if control == UIA_ImageControlTypeId && (is_chromium || is_firefox) && is_canvas()? {
            Kind::Canvas
        } else if [
            UIA_EditControlTypeId,
            UIA_ComboBoxControlTypeId,
            UIA_SpinnerControlTypeId,
        ]
        .contains(&control)
        {
            Kind::Field
        } else if control == UIA_TextControlTypeId {
            Kind::Text
        } else if control == UIA_HyperlinkControlTypeId {
            Kind::Link
        } else if [
            UIA_WindowControlTypeId,
            UIA_PaneControlTypeId,
            UIA_GroupControlTypeId,
        ]
        .contains(&control)
        {
            Kind::Container
        } else if control == UIA_TitleBarControlTypeId {
            Kind::TitleBar
        } else if control == UIA_ScrollBarControlTypeId {
            Kind::ScrollBar
        } else {
            Kind::Other
        };
        // Elements without a value give an empty one.
        let value = element.GetCachedPropertyValue(UIA_ValueValuePropertyId)?;
        Ok(Element {
            end: 0,
            kind,
            name: to_string(&element.CachedName()?),
            value: text_in(&value).unwrap_or_default(),
            shown: None,
            password: element.CachedIsPassword()?.as_bool(),
            classes: to_string(&element.CachedClassName()?),
            is_chromium,
            frame: rect(element.CachedBoundingRectangle()?),
        })
    }
}

/// The text that a property holds, if it holds one.
fn text_in(value: &VARIANT) -> Option<String> {
    // SAFETY: the type says which of the fields is in use, and it is read before the others.
    unsafe {
        let value = &value.Anonymous.Anonymous;
        (value.vt == VT_BSTR).then(|| to_string(&value.Anonymous.bstrVal))
    }
}

/// The text that an element shows, as one range from the first to the last visible line. Browsers
/// and others give one range per line, and a long key can span several.
fn shown_text(
    pattern: &IUIAutomationTextPattern,
    name: &str,
) -> windows::core::Result<(IUIAutomationTextRange, String)> {
    let (start, end) = (TextPatternRangeEndpoint_Start, TextPatternRangeEndpoint_End);
    unsafe {
        let whole = pattern.DocumentRange()?;
        // Plain labels are named after their text, so most need only this one look. Terminals are
        // labels too, but their name is something else.
        let limit = i32::try_from(name.len() + 1).unwrap_or(i32::MAX);
        if !name.is_empty() && to_string(&whole.GetText(limit)?) == name {
            return Ok((whole, name.to_owned()));
        }

        let visible = pattern.GetVisibleRanges().and_then(|ranges| {
            let last = ranges.Length()? - 1;
            let visible = ranges.GetElement(0)?;
            if last > 0 {
                visible.MoveEndpointByRange(end, &ranges.GetElement(last)?, end)?;
            }
            Ok(visible)
        });
        // Some apps can't tell what is visible.
        let range = visible.unwrap_or(whole);
        let mut text = text_of(&range)?;
        let extended = [
            add_wrapped_lines(&range, start),
            !text.ends_with('\n') && add_wrapped_lines(&range, end),
        ];
        if extended.contains(&true) {
            text = text_of(&range)?;
        }
        Ok((range, text))
    }
}

/// Extends one end of `range` by the rest of its line, when that is wrapped and partly scrolled
/// out of view. Otherwise the visible part of a long key would not look like one. Returns whether
/// there was more.
fn add_wrapped_lines(range: &IUIAutomationTextRange, side: TextPatternRangeEndpoint) -> bool {
    let is_start = side == TextPatternRangeEndpoint_Start;
    let (inner, by) = if is_start {
        (TextPatternRangeEndpoint_End, -1)
    } else {
        (TextPatternRangeEndpoint_Start, 1)
    };
    // Returns whether there can be even more, or nothing when this was too much already.
    let add_line = || unsafe {
        let line = range.Clone().ok()?;
        line.MoveEndpointByRange(inner, range, side).ok()?;
        line.MoveEndpointByUnit(side, TextUnit_Line, by).ok()?;
        let text = text_of(&line).ok()?;
        let is_other_line = if is_start {
            text.ends_with('\n')
        } else {
            text.starts_with(['\r', '\n'])
        };
        if text.is_empty() || is_other_line {
            return None;
        }
        range.MoveEndpointByRange(side, &line, side).ok()?;
        Some(is_start || !text.ends_with('\n'))
    };
    let mut extended = false;
    for _ in 0..WRAPPED_LINES {
        let more = add_line();
        extended |= more.is_some();
        if more != Some(true) {
            break;
        }
    }
    extended
}

fn text_of(range: &IUIAutomationTextRange) -> windows::core::Result<String> {
    Ok(to_string(&unsafe { range.GetText(-1) }?))
}

/// Text editors end lines with a lone carriage return, which others wouldn't take for a new line.
/// Both are one byte, so ranges stay right.
fn to_string(text: &BSTR) -> String {
    let text = String::from_utf16_lossy(text);
    let mut chars = text.chars().peekable();
    let mut converted = String::with_capacity(text.len());
    while let Some(c) = chars.next() {
        let ends_line = c == '\r' && chars.peek() != Some(&'\n');
        converted.push(if ends_line { '\n' } else { c });
    }
    converted
}

/// One rectangle for each line of `range`, or `None` when the app doesn't know them all.
fn line_rects(range: &IUIAutomationTextRange) -> Option<Vec<Rect>> {
    let numbers = SafeArray(unsafe { range.GetBoundingRectangles() }.ok()?).numbers()?;
    let (rects, _) = numbers.as_chunks::<4>();
    let rects: Vec<Rect> = rects
        .iter()
        .map(|&[x, y, w, h]| Rect::new(x, y, w, h))
        .collect();
    (!rects.is_empty() && rects.iter().all(Rect::is_usable)).then_some(rects)
}

/// An array that Windows made for us.
struct SafeArray(*mut SAFEARRAY);

impl SafeArray {
    fn numbers(&self) -> Option<Vec<f64>> {
        if self.0.is_null() {
            return None;
        }
        // SAFETY: the array is valid until dropped. The checks make sure that it is a list of
        // numbers before it is read as one, and it is locked while it is read.
        unsafe {
            if SafeArrayGetDim(self.0) != 1 || SafeArrayGetVartype(self.0).ok()? != VT_R8 {
                return None;
            }
            let last = i64::from(SafeArrayGetUBound(self.0, 1).ok()?);
            let first = i64::from(SafeArrayGetLBound(self.0, 1).ok()?);
            let length = usize::try_from(last - first + 1).ok()?;
            if length == 0 {
                return Some(Vec::new());
            }
            let mut data = std::ptr::null_mut();
            SafeArrayAccessData(self.0, &mut data).ok()?;
            let numbers = std::slice::from_raw_parts(data.cast::<f64>(), length).to_vec();
            let _ = SafeArrayUnaccessData(self.0);
            Some(numbers)
        }
    }
}

impl Drop for SafeArray {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: the array was given to us, and nothing points into it any more.
            let _ = unsafe { SafeArrayDestroy(self.0) };
        }
    }
}

/// Where the system draws a window's title. An empty rectangle, which means unknown, when it
/// won't say.
fn title_frame(window: HWND, frame: &Rect) -> Rect {
    let mut info = TITLEBARINFO {
        cbSize: size_of::<TITLEBARINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: `info` says how large it is, and outlives the call.
    if unsafe { GetTitleBarInfo(window, &mut info) }.is_err() {
        return Rect::default();
    }
    Rect::new(
        frame.x,
        frame.y,
        frame.w,
        rect(info.rcTitleBar).bottom() - frame.y,
    )
}

/// Whether Chrome, Edge, or an app built with their engine draws a page in this window. Each page
/// has a small window of its own, which menus and tooltips lack.
fn hosts_chromium(window: HWND) -> bool {
    let mut found = false;
    // SAFETY: `check_child` only runs during this call, while `found` is alive and not used by
    // anything else.
    let _ = unsafe {
        EnumChildWindows(
            Some(window),
            Some(check_child),
            LPARAM(&raw mut found as isize),
        )
    };
    found
}

/// SAFETY: `found` must point to a `bool` that nothing else uses during the call.
unsafe extern "system" fn check_child(window: HWND, found: LPARAM) -> BOOL {
    let is_page = class_name(window) == "Chrome_RenderWidgetHostHWND";
    if is_page {
        // SAFETY: guaranteed by the caller.
        unsafe { *(found.0 as *mut bool) = true };
    }
    (!is_page).into()
}

fn check(deadline: Instant) -> Result<(), Unreadable> {
    if Instant::now() < deadline {
        Ok(())
    } else {
        Err(Unreadable::TimedOut)
    }
}

fn reason(error: windows::core::Error) -> Unreadable {
    if error.code().0 as u32 == UIA_E_TIMEOUT {
        Unreadable::TimedOut
    } else {
        Unreadable::Failed
    }
}
