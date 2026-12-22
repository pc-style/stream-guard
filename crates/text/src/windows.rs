//! Reads window text through UI Automation, the accessibility interface of Windows.
//!
//! The thread that uses the reader belongs to the host, which may be OBS. So the reader never
//! touches COM or DPI settings there. Every visible window gets a thread of its own instead. That
//! lets windows be read at the same time, and a hung app can block only its own thread. While it
//! does, its window is reported as timed out and gets no new work.

#[path = "windows/list.rs"]
mod list;
#[path = "windows/runs.rs"]
mod runs;
#[path = "windows/seek.rs"]
mod seek;
#[path = "windows/vs_code.rs"]
mod vs_code;
#[path = "windows/warm_up.rs"]
mod warm_up;
#[path = "windows/worker.rs"]
mod worker;

use std::{
    collections::HashMap,
    ops::Range,
    sync::{
        Arc,
        mpsc::{Receiver, Sender, channel},
    },
    time::{Duration, Instant},
};

use pii_guard_core::{
    Content, ReadError, ReadRequest, Reading, Rect, Run, RunId, TextReader, Unreadable,
    WindowReading,
};
use windows::{
    Win32::{
        Foundation::HMODULE,
        System::LibraryLoader::{
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_PIN,
            GetModuleHandleExW,
        },
    },
    core::PCWSTR,
};

use list::{Key, Window};
use warm_up::WarmUp;
use worker::{Answer, Job, Outcome, WindowText, Worker};

/// The most threads that may exist at once, including those stuck in apps that hang.
const MAX_THREADS: usize = 64;
/// How long finding one piece of text may take.
const LOCATE_LIMIT: Duration = Duration::from_millis(100);

pub(crate) fn reader() -> Result<Box<dyn TextReader>, ReadError> {
    keep_code_loaded();
    Ok(Box::new(Reader::new()))
}

/// Windows lets every program read the text of programs with the same rights.
pub(crate) fn has_permission() -> bool {
    true
}

pub(crate) fn request_permission() {}

/// OBS can unload its plugins, but a thread that is stuck in a hung app can't be stopped. It would
/// crash OBS if its code were gone when it wakes up.
fn keep_code_loaded() {
    let flags = GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_PIN;
    let address = PCWSTR(keep_code_loaded as fn() as *const u16);
    let mut module = HMODULE::default();
    // SAFETY: with this flag the address is not read as a string, only looked up. `module` is
    // valid for writes. When this fails, the code stays loaded as long as it would anyway.
    let _ = unsafe { GetModuleHandleExW(flags, address, &mut module) };
}

struct Reader {
    workers: HashMap<Key, Worker>,
    /// For windows with web pages, whether their text is complete yet.
    warm_ups: HashMap<Key, WarmUp>,
    /// The first run of each window in the latest reading, in order.
    runs: Vec<(u32, Key)>,
    /// The runs whose place can't be relied on, and the window that each one is in.
    movable: HashMap<RunId, Rect>,
    next_run: u32,
    /// Every thread holds a copy, so this counts them.
    threads: Arc<()>,
    last_job: u64,
    answers: Sender<Answer>,
    inbox: Receiver<Answer>,
}

impl TextReader for Reader {
    fn read(&mut self, request: &ReadRequest) -> Result<Reading, ReadError> {
        let started = Instant::now();
        let deadline = started + request.budget;
        self.runs.clear();
        self.movable.clear();
        self.next_run = 0;

        // The answers that came too late for earlier readings, so that those threads get new jobs.
        while let Ok(answer) = self.inbox.try_recv() {
            self.finish(&answer);
        }

        let windows = list::visible_windows(request)?;
        self.workers
            .retain(|key, _| windows.iter().any(|w| w.key == *key));
        self.warm_ups.retain(|key, _| key.still_exists());

        // Ask all windows at once, then wait for as many answers as there is time for.
        let mut waiting = HashMap::new();
        for (i, window) in windows.iter().enumerate() {
            if window.blocked.is_none() {
                let job = Job::Read {
                    window: window.clone(),
                    deadline,
                };
                if let Some(number) = self.start(window.key, job) {
                    waiting.insert(number, i);
                }
            }
        }
        let mut texts: Vec<_> = windows.iter().map(|_| Err(Unreadable::TimedOut)).collect();
        while !waiting.is_empty() {
            let Some(answer) = self.next_answer(deadline) else {
                break;
            };
            if let (Some(i), Outcome::Read(text)) = (waiting.remove(&answer.job), answer.result) {
                texts[i] = text;
            }
        }

        let readings = windows.into_iter().zip(texts);
        let windows = readings
            .map(|(window, text)| self.report(window, text))
            .collect();
        Ok(Reading {
            started,
            finished: Instant::now(),
            windows,
        })
    }

    fn locate(&mut self, run: RunId, range: Range<usize>) -> Option<Vec<Rect>> {
        let bytes = range.len();
        let found = self.ask_for_place(run, range);
        // It was in view when it was read.
        let found = found.filter(|places| !places.is_empty());
        match self.movable.get(&run) {
            Some(&window) => Some(runs::all_over(window, found, bytes)),
            None => found,
        }
    }
}

impl Reader {
    fn new() -> Self {
        let (answers, inbox) = channel();
        Self {
            workers: HashMap::new(),
            warm_ups: HashMap::new(),
            runs: Vec::new(),
            movable: HashMap::new(),
            next_run: 0,
            threads: Arc::new(()),
            last_job: 0,
            answers,
            inbox,
        }
    }

    /// Where the app says that a part of a run is.
    fn ask_for_place(&mut self, run: RunId, range: Range<usize>) -> Option<Vec<Rect>> {
        let window = self
            .runs
            .partition_point(|&(first, _)| first <= run.0)
            .checked_sub(1)?;
        let (first, key) = *self.runs.get(window)?;
        let piece = usize::try_from(run.0 - first).ok()?;
        let number = self.start(key, Job::Locate { piece, range })?;
        let deadline = Instant::now() + LOCATE_LIMIT;
        loop {
            let answer = self.next_answer(deadline)?;
            if let (true, Outcome::Located(rects)) = (answer.job == number, answer.result) {
                return rects;
            }
        }
    }

    /// Gives a job to the thread of a window and returns the job's number. `None` when the thread
    /// is still stuck in an earlier one, or when there are too many threads.
    fn start(&mut self, window: Key, job: Job) -> Option<u64> {
        // A thread only ends by itself when it crashed.
        if self.workers.get(&window).is_some_and(Worker::has_ended) {
            self.workers.remove(&window);
        }
        if !self.workers.contains_key(&window) {
            if Arc::strong_count(&self.threads) > MAX_THREADS {
                return None;
            }
            let worker = Worker::start(window, self.answers.clone(), self.threads.clone())?;
            self.workers.insert(window, worker);
        }
        let worker = self.workers.get_mut(&window)?;
        if worker.busy_with.is_some() {
            return None;
        }
        self.last_job += 1;
        worker.send(self.last_job, job).then_some(self.last_job)
    }

    /// Waits for any thread to finish its job, which may be one that nobody waits for any more.
    fn next_answer(&mut self, deadline: Instant) -> Option<Answer> {
        let time_left = deadline.saturating_duration_since(Instant::now());
        let answer = self.inbox.recv_timeout(time_left).ok()?;
        self.finish(&answer);
        Some(answer)
    }

    /// Notes that a thread has finished its job.
    fn finish(&mut self, answer: &Answer) {
        if let Some(worker) = self.workers.get_mut(&answer.window)
            && worker.busy_with == Some(answer.job)
        {
            worker.busy_with = None;
        }
    }

    fn report(&mut self, window: Window, text: Result<WindowText, Unreadable>) -> WindowReading {
        let is_desktop = window.is_desktop();
        let content = match window.blocked.map_or(text, Err) {
            Err(why) => Content::Unreadable(why),
            Ok(text) => match self.doubt(&window, &text) {
                Some(why) => Content::Unreadable(why),
                None => Content::Text(self.number(window.key, text)),
            },
        };
        WindowReading {
            id: window.key.id(),
            app: window.app,
            frame: window.frame,
            solid: (!window.see_through)
                .then_some(window.frame)
                .into_iter()
                .collect(),
            is_desktop,
            content,
        }
    }

    /// Why the text of a window can't be all it shows.
    fn doubt(&mut self, window: &Window, text: &WindowText) -> Option<Unreadable> {
        match text.page_text {
            _ if window.is_overlay => None,
            Some(amount) => {
                let warm_up = self.warm_ups.entry(window.key).or_default();
                warm_up.judge(Instant::now(), amount)
            }
            None if text.has_content || window.is_desktop() => None,
            None => Some(Unreadable::NoText),
        }
    }

    fn number(&mut self, window: Key, text: WindowText) -> Vec<Run> {
        self.runs.push((self.next_run, window));
        let runs = (self.next_run..).zip(text.pieces).map(|(id, piece)| {
            let id = RunId(id);
            if piece.may_have_moved {
                self.movable.insert(id, text.frame);
            }
            Run {
                id,
                text: piece.text,
                frame: piece.frame,
                password: piece.password,
                label: piece.label,
                element: None,
            }
        });
        let runs: Vec<Run> = runs.collect();
        self.next_run += runs.len() as u32;
        runs
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;
    use windows::{
        Win32::{
            Foundation::{HWND, LPARAM, POINT, WPARAM},
            Graphics::Gdi::ClientToScreen,
            UI::{
                Controls::EM_POSFROMCHAR,
                WindowsAndMessaging::{
                    CreateWindowExW, DispatchMessageW, ES_MULTILINE, GetMessageW, IsWindow, MSG,
                    PostMessageW, SendMessageW, SetWindowDisplayAffinity, WDA_EXCLUDEFROMCAPTURE,
                    WDA_MONITOR, WDA_NONE, WINDOW_EX_STYLE, WINDOW_STYLE, WM_CLOSE,
                    WS_OVERLAPPEDWINDOW, WS_VISIBLE,
                },
            },
        },
        core::w,
    };

    /// Opens a text box as a window of its own, on a thread that keeps it responsive.
    fn open_text_box() -> (isize, thread::JoinHandle<()>) {
        let (send, receive) = channel();
        let thread = thread::spawn(move || {
            list::use_physical_pixels();
            let style = WS_OVERLAPPEDWINDOW | WS_VISIBLE | WINDOW_STYLE(ES_MULTILINE as u32);
            let text = w!("first line\r\n👨‍👩‍👧 to ana@example.com!");
            // SAFETY: the class belongs to Windows and the text is a constant. The window is used
            // on this thread, except for messages, which may come from anywhere.
            unsafe {
                let window = CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    w!("EDIT"),
                    text,
                    style,
                    100,
                    100,
                    500,
                    200,
                    None,
                    None,
                    None,
                    None,
                )
                .unwrap();
                send.send(window.0 as isize).unwrap();
                let mut message = MSG::default();
                while IsWindow(Some(window)).as_bool()
                    && GetMessageW(&mut message, None, 0, 0).as_bool()
                {
                    DispatchMessageW(&message);
                }
            }
        });
        (receive.recv().unwrap(), thread)
    }

    fn close(window: HWND, thread: thread::JoinHandle<()>) {
        // SAFETY: closing a window has no preconditions.
        unsafe { PostMessageW(Some(window), WM_CLOSE, WPARAM(0), LPARAM(0)) }.unwrap();
        thread.join().unwrap();
    }

    fn request() -> ReadRequest {
        ReadRequest {
            display: Rect::new(0.0, 0.0, 10_000.0, 10_000.0),
            skip_own_windows: false,
            budget: Duration::from_secs(10),
            painted: None,
        }
    }

    /// Where the text box itself says that a character starts.
    fn position_of(window: HWND, character: usize) -> POINT {
        // SAFETY: the message takes a number and returns two, and `point` outlives the call.
        unsafe {
            let packed = SendMessageW(window, EM_POSFROMCHAR, Some(WPARAM(character)), None).0;
            let mut point = POINT {
                x: i32::from(packed as i16),
                y: i32::from((packed >> 16) as i16),
            };
            assert!(ClientToScreen(window, &mut point).as_bool());
            point
        }
    }

    #[test]
    fn text_after_an_emoji_is_found_where_the_app_drew_it() {
        let (id, thread) = open_text_box();
        let mut reader = reader().unwrap();
        // The first reading of a new window often fails. The engine covers it and reads again.
        let runs = (0..10).find_map(|_| {
            thread::sleep(Duration::from_millis(100));
            let reading = reader.read(&request()).unwrap();
            let window = reading.windows.into_iter().find(|w| w.id == id as u64)?;
            match window.content {
                Content::Text(runs) => Some(runs),
                Content::Unreadable(_) => None,
            }
        });
        let runs = runs.expect("the text box was not read");
        let secret = "ana@example.com";
        // The title bar shows the same text, but can't say where it is.
        let found = runs.iter().find_map(|run| {
            let start = run.text.find(secret)?;
            reader.locate(run.id, start..start + secret.len())
        });

        // Counted in UTF-16 units: 12 for the first line, 8 for the emoji and 4 for " to ".
        let window = HWND(id as *mut _);
        let (start, end) = (
            position_of(window, 24),
            position_of(window, 24 + secret.len()),
        );
        close(window, thread);

        let found = found.expect("the text was not located");
        assert_eq!(found.len(), 1);
        let near = |a: f64, b: i32| (a - f64::from(b)).abs() <= 2.0;
        assert!(
            near(found[0].x, start.x) && near(found[0].y, start.y),
            "{found:?} {start:?}"
        );
        assert!(near(found[0].right(), end.x), "{found:?} {end:?}");
    }

    #[test]
    fn a_window_that_answered_too_late_is_read_again() {
        let (id, thread) = open_text_box();
        let mut reader = reader().unwrap();
        let mut is_read = |budget| {
            let request = ReadRequest {
                budget,
                ..request()
            };
            let reading = reader.read(&request).unwrap();
            let window = reading.windows.iter().find(|w| w.id == id as u64);
            matches!(window.map(|w| &w.content), Some(Content::Text(_)))
        };
        // No window can answer in no time.
        let first = is_read(Duration::ZERO);
        thread::sleep(Duration::from_secs(5));
        let second = is_read(Duration::from_secs(10));
        close(HWND(id as *mut _), thread);
        assert_eq!([first, second], [false, true]);
    }

    #[test]
    fn a_text_that_may_have_moved_is_everywhere_when_its_app_does_not_answer() {
        let window = Rect::new(0.0, 0.0, 800.0, 600.0);
        let mut reader = Reader::new();
        reader.movable.insert(RunId(0), window);
        // Nobody can be asked about either of them.
        let found = reader.locate(RunId(0), 0..5);
        assert!(found.is_some_and(|rects| rects.contains(&window)));
        assert_eq!(reader.locate(RunId(1), 0..5), None);
    }

    #[test]
    fn only_windows_that_captures_leave_out_are_not_reported() {
        let (id, thread) = open_text_box();
        let window = HWND(id as *mut _);
        let is_reported = |affinity| {
            // SAFETY: the window belongs to this process.
            unsafe { SetWindowDisplayAffinity(window, affinity) }.unwrap();
            let windows = list::visible_windows(&request()).unwrap();
            windows.iter().any(|w| w.key.handle() == window)
        };
        let reported = [WDA_NONE, WDA_MONITOR, WDA_EXCLUDEFROMCAPTURE].map(is_reported);
        close(window, thread);
        assert_eq!(reported, [true, true, false]);
    }
}
