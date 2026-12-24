//! Starts Chrome, serves it the test page, and passes messages between the two over the
//! DevTools protocol.

use std::{
    collections::{HashMap, VecDeque},
    fs,
    io::{self, BufRead, BufReader, ErrorKind, Write},
    net::{TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use serde::Deserialize;
use serde_json::{Value, json};
use tungstenite::{Message, WebSocket, client::client};

use crate::Failure;

const PAGE: &str = include_str!("page.html");
const START_LIMIT: Duration = Duration::from_secs(30);
const REPLY_LIMIT: Duration = Duration::from_secs(20);

/// Where a letter is, as x, y, width and height from the page's top left.
pub type Letter = [f32; 4];

/// The letters of each secret, without a place where one doesn't show.
pub type Secrets = Vec<Vec<Option<Letter>>>;

/// What the page reported for each of its pictures, by tab and number.
pub type Layouts = HashMap<(u8, u16), Secrets>;

/// What the page sends.
#[derive(Deserialize)]
#[serde(untagged)]
enum Report {
    Layout {
        tab: u8,
        n: u16,
        secrets: Secrets,
    },
    /// Something the page asks the browser to do.
    Command {
        method: String,
        params: Value,
    },
    Done {
        done: String,
    },
    Scenes {
        scenes: Vec<String>,
    },
}

/// The browser's processes and its temporary profile, removed when dropped.
struct Chrome {
    process: Child,
    profile: PathBuf,
}

pub struct Browser {
    socket: WebSocket<TcpStream>,
    last_id: u64,
    /// Reports that arrived while something else was awaited.
    reports: VecDeque<Report>,
    /// The connection to the first tab, which plays the scenes.
    session: String,
    /// The window and the tabs, for scenes that move or switch them.
    ids: Value,
    pub scenes: Vec<String>,
    pub layouts: Layouts,
    _chrome: Chrome,
}

impl Browser {
    pub fn start(chrome: &Path, flags: &[String]) -> Result<Self, Failure> {
        let port = serve()?;
        let mut chrome = Chrome::start(chrome, flags)?;
        let mut browser = Self {
            socket: chrome.connect()?,
            last_id: 0,
            reports: VecDeque::new(),
            session: String::new(),
            ids: Value::Null,
            scenes: Vec::new(),
            layouts: Layouts::new(),
            _chrome: chrome,
        };
        browser.open_tabs(port)?;
        Ok(browser)
    }

    fn open_tabs(&mut self, port: u16) -> Result<(), Failure> {
        let targets = self.call("", "Target.getTargets", json!({}))?;
        let first = targets["targetInfos"]
            .as_array()
            .and_then(|all| all.iter().find(|t| t["type"] == "page"))
            .ok_or("Chrome has no tab")?["targetId"]
            .clone();
        let second =
            self.call("", "Target.createTarget", json!({ "url": "about:blank" }))?["targetId"]
                .clone();
        self.open(&second, port, 2)?;
        // A tab in the background doesn't draw, so the second one must have reported before it
        // goes there.
        self.wait_until(START_LIMIT, |b| b.layouts.contains_key(&(2, 1)))?;
        self.call("", "Target.activateTarget", json!({ "targetId": first }))?;
        self.session = self.open(&first, port, 1)?;
        self.wait_until(START_LIMIT, |b| !b.scenes.is_empty())?;
        let window = self.call(
            "",
            "Browser.getWindowForTarget",
            json!({ "targetId": first }),
        )?;
        self.ids = json!({ "windowId": window["windowId"], "tabs": [first, second] });
        Ok(())
    }

    fn open(&mut self, target: &Value, port: u16, tab: u8) -> Result<String, Failure> {
        let attached = self.call(
            "",
            "Target.attachToTarget",
            json!({ "targetId": target, "flatten": true }),
        )?;
        let session = attached["sessionId"]
            .as_str()
            .ok_or("Chrome gave no session")?
            .to_owned();
        self.call(&session, "Runtime.enable", json!({}))?;
        self.call(
            &session,
            "Runtime.addBinding",
            json!({ "name": "leaktest" }),
        )?;
        let url = format!("http://127.0.0.1:{port}/?tab={tab}");
        self.call(&session, "Page.navigate", json!({ "url": url }))?;
        Ok(session)
    }

    /// Plays a scene to its end.
    pub fn play(&mut self, scene: &str) -> Result<(), Failure> {
        let call = format!("void play({}, {})", json!(scene), self.ids);
        self.evaluate(&call)?;
        let until = Instant::now() + Duration::from_secs(60);
        loop {
            match self.next_report(until)? {
                Some(Report::Done { done }) if done == scene => return Ok(()),
                Some(report) => self.handle(report)?,
                None => return Err(format!("the scene {scene:?} did not finish").into()),
            }
        }
    }

    /// Clears the page after a scene.
    pub fn wipe(&mut self) -> Result<(), Failure> {
        self.evaluate("wipe()")
    }

    fn evaluate(&mut self, script: &str) -> Result<(), Failure> {
        let session = self.session.clone();
        let result = self.call(
            &session,
            "Runtime.evaluate",
            json!({ "expression": script, "userGesture": true }),
        )?;
        match result.get("exceptionDetails") {
            Some(details) => Err(format!("the test page failed: {details}").into()),
            None => Ok(()),
        }
    }

    fn wait_until(
        &mut self,
        limit: Duration,
        ready: impl Fn(&Self) -> bool,
    ) -> Result<(), Failure> {
        let until = Instant::now() + limit;
        while !ready(self) {
            let report = self
                .next_report(until)?
                .ok_or("the test page did not load")?;
            self.handle(report)?;
        }
        Ok(())
    }

    fn handle(&mut self, report: Report) -> Result<(), Failure> {
        match report {
            Report::Layout { tab, n, secrets } => {
                self.layouts.insert((tab, n), secrets);
            }
            Report::Command { method, params } => {
                let session = self.session.clone();
                self.call(&session, &method, params)?;
            }
            Report::Scenes { scenes } => self.scenes = scenes,
            Report::Done { .. } => {}
        }
        Ok(())
    }

    /// Sends a command and waits for its answer.
    fn call(&mut self, session: &str, method: &str, params: Value) -> Result<Value, Failure> {
        self.last_id += 1;
        let id = self.last_id;
        let mut command = json!({ "id": id, "method": method, "params": params });
        if !session.is_empty() {
            command["sessionId"] = json!(session);
        }
        self.socket.send(Message::text(command.to_string()))?;
        let until = Instant::now() + REPLY_LIMIT;
        loop {
            let Some(mut message) = self.receive(until)? else {
                return Err(format!("Chrome did not answer {method}").into());
            };
            if message["id"] == id {
                return match message.get("error") {
                    Some(error) => Err(format!("{method}: {error}").into()),
                    None => Ok(message["result"].take()),
                };
            }
            self.keep_report(&message)?;
        }
    }

    fn next_report(&mut self, until: Instant) -> Result<Option<Report>, Failure> {
        loop {
            if let Some(report) = self.reports.pop_front() {
                return Ok(Some(report));
            }
            let Some(message) = self.receive(until)? else {
                return Ok(None);
            };
            self.keep_report(&message)?;
        }
    }

    fn keep_report(&mut self, message: &Value) -> Result<(), Failure> {
        if message["method"] == "Runtime.bindingCalled" {
            let payload = message["params"]["payload"]
                .as_str()
                .ok_or("an empty report")?;
            self.reports.push_back(serde_json::from_str(payload)?);
        } else if message["method"] == "Runtime.exceptionThrown" {
            return Err(format!(
                "the test page failed: {}",
                message["params"]["exceptionDetails"]
            )
            .into());
        }
        Ok(())
    }

    /// The next message, or `None` when none came before `until`.
    fn receive(&mut self, until: Instant) -> Result<Option<Value>, Failure> {
        loop {
            match self.socket.read() {
                Ok(Message::Text(text)) => return Ok(Some(serde_json::from_str(&text)?)),
                Ok(_) => {}
                Err(tungstenite::Error::Io(e))
                    if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
                Err(e) => return Err(format!("lost the connection to Chrome: {e}").into()),
            }
            if Instant::now() >= until {
                return Ok(None);
            }
        }
    }
}

impl Chrome {
    fn start(program: &Path, flags: &[String]) -> Result<Self, Failure> {
        let profile = std::env::temp_dir().join(format!("leaktest-{}", std::process::id()));
        let process = Command::new(program)
            .arg(format!("--user-data-dir={}", profile.display()))
            .args([
                "--remote-debugging-port=0",
                "--force-renderer-accessibility",
                "--force-device-scale-factor=1",
                "--force-color-profile=srgb",
                "--disable-background-timer-throttling",
                "--no-first-run",
                "--no-default-browser-check",
                "--window-position=60,40",
                "--window-size=1500,900",
            ])
            .args(flags)
            .arg("about:blank")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("{} did not start: {e}", program.display()))?;
        Ok(Self { process, profile })
    }

    fn connect(&mut self) -> Result<WebSocket<TcpStream>, Failure> {
        // Chrome picks a free port and writes it here, followed by the path to connect to.
        let file = self.profile.join("DevToolsActivePort");
        let until = Instant::now() + START_LIMIT;
        let (port, path) = loop {
            if let Some((port, path)) = fs::read_to_string(&file)
                .ok()
                .as_deref()
                .and_then(|s| s.split_once('\n'))
            {
                break (port.parse::<u16>()?, path.trim().to_owned());
            }
            if let Some(status) = self.process.try_wait()? {
                return Err(format!("Chrome ended right after it started: {status}").into());
            }
            if Instant::now() >= until {
                return Err("Chrome did not open its DevTools port".into());
            }
            thread::sleep(Duration::from_millis(50));
        };
        let stream = TcpStream::connect(("127.0.0.1", port))?;
        stream.set_nodelay(true)?;
        let (socket, _) = client(format!("ws://127.0.0.1:{port}{path}"), stream)
            .map_err(|e| format!("Chrome refused the DevTools connection: {e}"))?;
        socket
            .get_ref()
            .set_read_timeout(Some(Duration::from_millis(50)))?;
        Ok(socket)
    }
}

impl Drop for Chrome {
    fn drop(&mut self) {
        // Nothing can be done about a failure here, and the test is over.
        let _ = self.process.kill();
        let _ = self.process.wait();
        // Chrome's other processes take a moment to notice, and may still write to the profile.
        for _ in 0..20 {
            if fs::remove_dir_all(&self.profile).is_ok() {
                break;
            }
            thread::sleep(Duration::from_millis(100));
        }
    }
}

/// Serves the test page to every request, and returns the port.
fn serve() -> io::Result<u16> {
    let listener = TcpListener::bind(("127.0.0.1", 0))?;
    let port = listener.local_addr()?.port();
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            // Chrome also opens connections it doesn't use, which must not hold up the others.
            thread::spawn(move || answer(stream));
        }
    });
    Ok(port)
}

fn answer(stream: TcpStream) -> io::Result<()> {
    let mut lines = BufReader::new(&stream).lines();
    while lines
        .next()
        .transpose()?
        .is_some_and(|line| !line.is_empty())
    {}
    write!(
        &stream,
        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{PAGE}",
        PAGE.len()
    )
}
