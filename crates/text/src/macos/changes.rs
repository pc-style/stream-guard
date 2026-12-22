//! Listens for apps that say something in them changed.
//!
//! Some browsers say so all the time and others never do, so silence proves nothing. It only
//! allows an unchanged window to be read a little less often.

use std::{
    collections::{BTreeMap, HashMap},
    ffi::c_void,
    ptr::{self, NonNull},
    sync::{
        Mutex, MutexGuard, PoisonError,
        atomic::{AtomicU64, Ordering},
        mpsc::{self, Receiver, Sender, TryRecvError},
    },
    thread,
    time::Duration,
};

use objc2_application_services::{AXError, AXObserver, AXUIElement};
use objc2_core_foundation::{
    CFRetained, CFRunLoop, CFRunLoopRunResult, CFString, kCFRunLoopDefaultMode,
};

/// Registered on the app itself, which passes on what happens to every element inside it.
const NOTIFICATIONS: [&str; 16] = [
    "AXCreated",
    "AXFocusedUIElementChanged",
    "AXFocusedWindowChanged",
    "AXLayoutChanged",
    "AXLiveRegionChanged",
    "AXLoadComplete",
    "AXMainWindowChanged",
    "AXMoved",
    "AXResized",
    "AXRowCountChanged",
    "AXSelectedChildrenChanged",
    "AXTitleChanged",
    "AXUIElementDestroyed",
    "AXValueChanged",
    "AXWindowMoved",
    "AXWindowResized",
];

/// How long the listening thread takes to notice a new command.
const CHECK: Duration = Duration::from_millis(100);

/// The number of the latest change in each app. Apps that aren't listened to are missing. All
/// readers in this process share this, so a number is never used twice.
static LATEST: Mutex<BTreeMap<i32, u64>> = Mutex::new(BTreeMap::new());

fn all_latest() -> MutexGuard<'static, BTreeMap<i32, u64>> {
    LATEST.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Another number than before when this app has said that something changed since. `None` when
/// nobody is listening to it.
pub(super) fn latest(pid: i32) -> Option<u64> {
    all_latest().get(&pid).copied()
}

fn note(pid: i32) {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    all_latest().insert(pid, NEXT.fetch_add(1, Ordering::Relaxed));
}

enum Command {
    Listen(i32),
    Forget(i32),
}

/// A thread that listens until this is dropped.
pub(super) struct Listener(Sender<Command>);

impl Listener {
    /// Without the thread, every window is simply read every time.
    pub(super) fn start() -> Self {
        let (commands, received) = mpsc::channel();
        let _ = thread::Builder::new()
            .name("pii-guard-changes".into())
            .spawn(move || listen(&received));
        Self(commands)
    }

    pub(super) fn add(&self, pid: i32) {
        let _ = self.0.send(Command::Listen(pid));
    }

    pub(super) fn remove(&self, pid: i32) {
        let _ = self.0.send(Command::Forget(pid));
    }
}

fn listen(commands: &Receiver<Command>) {
    let mut observers = HashMap::new();
    loop {
        // SAFETY: a constant of the system.
        let mode = unsafe { kCFRunLoopDefaultMode };
        let result = CFRunLoop::run_in_mode(mode, CHECK.as_secs_f64(), false);
        // With nothing to listen to, the run loop returns at once.
        let mut next = if result == CFRunLoopRunResult::Finished {
            commands.recv().map_err(|_| TryRecvError::Disconnected)
        } else {
            commands.try_recv()
        };
        loop {
            match next {
                Ok(Command::Listen(pid)) => {
                    if let Some(observer) = observe(pid) {
                        observers.insert(pid, observer);
                        note(pid);
                    }
                }
                Ok(Command::Forget(pid)) => stop(&mut observers, pid),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    let pids: Vec<i32> = observers.keys().copied().collect();
                    pids.into_iter().for_each(|pid| stop(&mut observers, pid));
                    return;
                }
            }
            next = commands.try_recv();
        }
    }
}

fn observe(pid: i32) -> Option<CFRetained<AXObserver>> {
    let mut observer = ptr::null_mut();
    // SAFETY: the callback has the right signature, and `observer` is valid for the write.
    let error = unsafe { AXObserver::create(pid, Some(changed), NonNull::from(&mut observer)) };
    let observer = NonNull::new(observer).filter(|_| error == AXError::Success)?;
    // SAFETY: the call above handed over a reference.
    let observer = unsafe { CFRetained::from_raw(observer) };
    // SAFETY: any number is allowed as the process ID.
    let app = unsafe { AXUIElement::new_application(pid) };
    // SAFETY: stores the number in this element. An app that hangs must not keep the others
    // waiting.
    unsafe { app.set_messaging_timeout(0.25) };
    let mut registered = false;
    for name in NOTIFICATIONS {
        let name = CFString::from_static_str(name);
        // The process ID itself, not a pointer to it, so nothing has to outlive the observer.
        let context = ptr::without_provenance_mut(pid as usize);
        // SAFETY: all arguments are valid, and the callback never follows the context.
        match unsafe { observer.add_notification(&app, &name, context) } {
            AXError::Success => registered = true,
            AXError::CannotComplete => return None,
            _ => {}
        }
    }
    if !registered {
        return None;
    }
    // SAFETY: the observer is valid, and so is the constant.
    unsafe {
        let source = observer.run_loop_source();
        CFRunLoop::current()?.add_source(Some(&source), kCFRunLoopDefaultMode);
    }
    Some(observer)
}

fn stop(observers: &mut HashMap<i32, CFRetained<AXObserver>>, pid: i32) {
    all_latest().remove(&pid);
    if let (Some(observer), Some(run_loop)) = (observers.remove(&pid), CFRunLoop::current()) {
        // SAFETY: the observer is valid, and so is the constant.
        unsafe {
            run_loop.remove_source(Some(&observer.run_loop_source()), kCFRunLoopDefaultMode);
        }
    }
}

unsafe extern "C-unwind" fn changed(
    _: NonNull<AXObserver>,
    _: NonNull<AXUIElement>,
    _: NonNull<CFString>,
    context: *mut c_void,
) {
    note(context.addr() as i32);
}
