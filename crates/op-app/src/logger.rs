//! Logging. Two parts:
//!
//! - A minimal `log` backend: every record goes to the debugger stream (see
//!   `op_win::diag`). Debug builds log at `debug`, release builds at `info`.
//! - `oxidepanel.log`, a plain text file in the app's data folder that
//!   records the administrator helper's life (start, start failures with
//!   their codes, loss, exit codes, shutdown), so one start failure can be
//!   told from another without a debugger. Local only: no telemetry, no
//!   network.
//!
//! What the file may hold is fixed by [`Event`]: its fields are fixed words
//! and numbers only, never text from a request, a setting, a page or the
//! disk. So no request parameter, setting value, variable, network or host
//! name, or path inside the user profile can reach it. The program folder
//! is reported only as protected or not.
//!
//! Lines are appended by a thread of their own (the UI thread never waits
//! on the disk); the file is capped at [`CAP`] bytes, after which it is
//! renamed to `oxidepanel.old.log` (replacing an older one) and a new one
//! begins.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Sender};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use log::{LevelFilter, Log, Metadata, Record};

struct DebugLogger;

impl Log for DebugLogger {
    fn enabled(&self, m: &Metadata<'_>) -> bool {
        m.level() <= log::max_level()
    }

    fn log(&self, r: &Record<'_>) {
        if self.enabled(r.metadata()) {
            op_win::diag::debug_output(&format!(
                "[{}] {} {}: {}",
                op_core::PRODUCT_NAME,
                r.level(),
                r.target(),
                r.args()
            ));
        }
    }

    fn flush(&self) {}
}

static LOGGER: DebugLogger = DebugLogger;

/// Installs the logger. Call once, first thing in `main`.
pub fn init() {
    let level = if cfg!(debug_assertions) {
        LevelFilter::Debug
    } else {
        LevelFilter::Info
    };
    if log::set_logger(&LOGGER).is_ok() {
        log::set_max_level(level);
    }
}

// ---------------------------------------------------------------- the file

/// The log file's name, in the data folder.
pub const FILE: &str = "oxidepanel.log";
/// What a full log file is renamed to.
pub const OLD_FILE: &str = "oxidepanel.old.log";
/// About how large the file grows before it is set aside.
pub const CAP: u64 = 1024 * 1024;

/// A code that came with a helper start failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Code {
    None,
    /// A Windows error code.
    Windows(u32),
    /// The helper process's exit code, when it could be read.
    Exit(Option<u32>),
}

/// One line of `oxidepanel.log`. Fixed words and numbers only (see the
/// module notes).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    /// The app started.
    AppStart,
    /// Whether the helper could be started at all: `None` when it could,
    /// otherwise why not.
    HelperAvailability(Option<&'static str>),
    /// The start-up check reached the program folder: whether only
    /// administrators can change it.
    ProgramFolder { protected: bool },
    /// A helper start was attempted (the UAC prompt, in a real start).
    HelperStarting,
    /// The helper started and answered.
    HelperStarted,
    /// The prompt was declined.
    HelperDeclined,
    /// The helper did not start: why, in fixed words, and the code.
    HelperStartFailed { why: &'static str, code: Code },
    /// The helper is a different version.
    HelperVersionMismatch { helper_version: u32 },
    /// The connection to a running helper was lost.
    HelperLost,
    /// A helper process the app kept (lost, or left by a failed start) has
    /// exited, with this exit code if it could be read.
    HelperExited { code: Option<u32> },
    /// A request was refused because a kept helper process still runs.
    HelperStillRunning,
    /// The app asked the helper to exit (clean shutdown).
    HelperShutdownSent,
}

impl Event {
    /// The line's text, without its timestamp.
    pub fn text(&self) -> String {
        match *self {
            Event::AppStart => format!(
                "app started: {} {} ({} build)",
                op_core::PRODUCT_NAME,
                env!("CARGO_PKG_VERSION"),
                if cfg!(debug_assertions) {
                    "debug"
                } else {
                    "release"
                }
            ),
            Event::HelperAvailability(None) => "administrator helper: available".into(),
            Event::HelperAvailability(Some(why)) => {
                format!("administrator helper: not available ({why})")
            }
            Event::ProgramFolder { protected: true } => "program folder: protected".into(),
            Event::ProgramFolder { protected: false } => "program folder: not protected".into(),
            Event::HelperStarting => "administrator helper: starting".into(),
            Event::HelperStarted => "administrator helper: started".into(),
            Event::HelperDeclined => "administrator helper: declined at the prompt".into(),
            Event::HelperStartFailed { why, code } => match code {
                Code::None => format!("administrator helper: start failed ({why})"),
                Code::Windows(c) => {
                    format!("administrator helper: start failed ({why}), Windows error {c}")
                }
                Code::Exit(Some(c)) => {
                    format!("administrator helper: start failed ({why}), exit code {c}")
                }
                Code::Exit(None) => {
                    format!("administrator helper: start failed ({why}), exit code unreadable")
                }
            },
            Event::HelperVersionMismatch { helper_version } => format!(
                "administrator helper: start failed (protocol version {helper_version}, \
                 expected {})",
                op_proto::PROTOCOL_VERSION
            ),
            Event::HelperLost => "administrator helper: lost (stopped or stopped answering)".into(),
            Event::HelperExited { code: Some(c) } => {
                format!("administrator helper: kept process exited, exit code {c}")
            }
            Event::HelperExited { code: None } => {
                "administrator helper: kept process exited, exit code unreadable".into()
            }
            Event::HelperStillRunning => {
                "administrator helper: request refused, the earlier helper process still runs"
                    .into()
            }
            Event::HelperShutdownSent => "administrator helper: asked to exit (app closing)".into(),
        }
    }
}

enum Message {
    Line(String),
    Flush(Sender<()>),
}

/// The writer thread's inbox, once [`open`] has been called.
static SINK: OnceLock<Mutex<Sender<Message>>> = OnceLock::new();

/// Starts writing `oxidepanel.log` in `dir` (the app's data folder) and
/// records the app's start. Call once, from `main`; later calls do nothing.
pub fn open(dir: &Path) {
    let dir = dir.to_path_buf();
    let (tx, rx) = mpsc::channel::<Message>();
    if SINK.set(Mutex::new(tx)).is_err() {
        return;
    }
    let started = std::thread::Builder::new()
        .name("oxidepanel-log".into())
        .spawn(move || {
            for m in rx {
                match m {
                    Message::Line(l) => {
                        if let Err(e) = append(&dir, &l) {
                            log::warn!("log file: {}", e.kind());
                        }
                    }
                    Message::Flush(done) => {
                        let _ = done.send(());
                    }
                }
            }
        });
    if let Err(e) = started {
        log::warn!("log file thread: {e}");
    }
    event(Event::AppStart);
}

/// Records `e`: in the file (if [`open`] was called) and in the debugger
/// stream. Never waits on the disk.
pub fn event(e: Event) {
    let text = e.text();
    log::info!("{text}");
    #[cfg(test)]
    CAPTURED.with(|c| c.borrow_mut().push(e));
    if let Some(sink) = SINK.get() {
        let line = format!("{} {text}", stamp(now_ms()));
        let _ = sink
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .send(Message::Line(line));
    }
}

/// Waits up to `timeout` for the lines sent so far to be written (at
/// shutdown, off the UI thread).
pub fn flush(timeout: Duration) {
    let Some(sink) = SINK.get() else {
        return;
    };
    let (tx, rx) = mpsc::channel();
    let sent = sink
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .send(Message::Flush(tx));
    if sent.is_ok() {
        let _ = rx.recv_timeout(timeout);
    }
}

/// Appends `line` to `dir`'s log file, setting a full file aside first.
pub(crate) fn append(dir: &Path, line: &str) -> std::io::Result<()> {
    let path = dir.join(FILE);
    if fs::metadata(&path).is_ok_and(|m| m.len() >= CAP) {
        let old: PathBuf = dir.join(OLD_FILE);
        let _ = fs::remove_file(&old);
        fs::rename(&path, &old)?;
    }
    let mut f = OpenOptions::new().create(true).append(true).open(&path)?;
    writeln!(f, "{line}")
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// `YYYY-MM-DD HH:MM:SS`, local time.
fn stamp(ms: u64) -> String {
    let t = crate::pages::history::local_time(ms);
    // Time zones are whole minutes: the seconds are the UTC ones.
    let s = (ms / 1000) % 60;
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{s:02}",
        t.year, t.month, t.day, t.hour, t.minute
    )
}

#[cfg(test)]
thread_local! {
    static CAPTURED: std::cell::RefCell<Vec<Event>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// The events recorded on this thread so far, oldest first; clears them
/// (tests only).
#[cfg(test)]
pub fn take_captured() -> Vec<Event> {
    CAPTURED.with(|c| std::mem::take(&mut *c.borrow_mut()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let d =
            std::env::temp_dir().join(format!("oxidepanel-log-test-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn lines_are_appended_and_a_full_file_is_set_aside() {
        let d = scratch("cap");
        append(&d, "one").unwrap();
        append(&d, "two").unwrap();
        assert_eq!(fs::read_to_string(d.join(FILE)).unwrap(), "one\ntwo\n");
        // Fill it past the cap: the next line starts a new file.
        fs::write(d.join(FILE), vec![b'x'; CAP as usize]).unwrap();
        append(&d, "three").unwrap();
        assert_eq!(fs::read_to_string(d.join(FILE)).unwrap(), "three\n");
        assert_eq!(fs::metadata(d.join(OLD_FILE)).unwrap().len(), CAP);
        // Again: the older one is replaced, never a third file.
        fs::write(d.join(FILE), vec![b'y'; CAP as usize]).unwrap();
        append(&d, "four").unwrap();
        assert_eq!(fs::read(d.join(OLD_FILE)).unwrap()[0], b'y');
        assert_eq!(fs::read_dir(&d).unwrap().count(), 2);
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_line_has_a_local_timestamp() {
        let s = stamp(0);
        assert_eq!(s.len(), "1970-01-01 00:00:00".len(), "{s}");
        assert!(s.ends_with(":00"), "{s}");
    }

    #[test]
    fn start_failures_carry_their_codes() {
        let t = Event::HelperStartFailed {
            why: "closed before it was ready",
            code: Code::Exit(Some(61)),
        }
        .text();
        assert!(t.contains("exit code 61"), "{t}");
        let t = Event::HelperStartFailed {
            why: "could not be started",
            code: Code::Windows(1223),
        }
        .text();
        assert!(t.contains("Windows error 1223"), "{t}");
        let t = Event::AppStart.text();
        assert!(t.contains(env!("CARGO_PKG_VERSION")), "{t}");
        assert!(t.contains("debug build"), "{t}");
    }
}
