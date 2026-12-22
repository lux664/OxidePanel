//! The UI side of the channel: launch the helper, connect, verify it, run
//! the handshake, send requests.
//!
//! # Use from the UI (never from the UI thread)
//!
//! ```no_run
//! use op_proto::Request;
//! use op_proto::client::{StartError, start_helper};
//!
//! fn on_worker_thread(helper_exe: &std::path::Path) {
//!     match start_helper(helper_exe, None) {
//!         Ok(mut session) => {
//!             let _reply = session.client.request(Request::Ping);
//!         }
//!         Err(StartError::Declined) => { /* "Administrator permission was declined" */ }
//!         Err(_other) => { /* show the error */ }
//!     }
//! }
//! ```
//!
//! [`launch_elevated`] shows a UAC prompt. Tests never call it, nor
//! [`start_helper`]; they drive [`connect`] against an in-process server.

use std::path::Path;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{
    ERROR_CANCELLED, ERROR_FILE_NOT_FOUND, ERROR_PIPE_BUSY, HANDLE, HWND, WAIT_OBJECT_0,
};
use windows::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
};
use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows::Win32::System::SystemInformation::GetSystemDirectoryW;
use windows::Win32::System::Threading::{GetExitCodeProcess, GetProcessId, WaitForSingleObject};
use windows::Win32::UI::Shell::{
    SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
    ShellExecuteExW,
};
use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
use windows::core::{PCWSTR, w};

use super::acl::{AclFailure, check_admin_only_writable};
use super::pipe::{Pipe, open_client};
use super::{Owned, current_user_sid, new_pipe_name, random_bytes, wide, wide_os, win32_code};
use crate::frame::{FrameError, read_frame};
use crate::handshake::Nonce;
use crate::message::RequestIds;
use crate::{CONNECT_TIMEOUT, HelperError, PROTOCOL_VERSION, Reply, Request};

/// File name of the helper binary, next to the UI's.
pub const HELPER_EXE_NAME: &str = "oxidepanel-helper.exe";

const WRITE_TIMEOUT: Duration = Duration::from_secs(5);

/// The helper's exit code when another helper still holds the machine
/// journal (`op_helper::server::Exit::JournalInUse` is defined from this).
/// It exits before creating its pipe and changes nothing; [`start_helper`]
/// reports it as [`ConnectError::JournalInUse`].
pub const HELPER_EXIT_JOURNAL_IN_USE: u32 = 62;

/// How often [`start_helper`] looks whether the helper exited while it
/// waits for the helper's pipe.
const EXIT_POLL: Duration = Duration::from_millis(100);

/// What one launch binds together (1.3). Nothing here is secret from the
/// same user; the name and nonce bind one connection to one launch.
#[derive(Debug, Clone)]
pub struct SessionParams {
    pub pipe_name: String,
    pub nonce: Nonce,
    pub ui_pid: u32,
    pub ui_sid: String,
}

impl SessionParams {
    /// Fresh random pipe name and nonce for this process and user.
    pub fn generate() -> Option<Self> {
        Some(Self {
            pipe_name: new_pipe_name(),
            nonce: Nonce(random_bytes::<32>()),
            ui_pid: std::process::id(),
            ui_sid: current_user_sid()?,
        })
    }

    /// The helper's arguments (1.3).
    pub fn command_line(&self) -> String {
        format!(
            "--pipe {} --ui-pid {} --ui-sid {} --nonce {}",
            self.pipe_name,
            self.ui_pid,
            self.ui_sid,
            self.nonce.to_hex()
        )
    }
}

/// Why launching the helper did not produce a process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LaunchError {
    /// The user declined the UAC prompt (`ERROR_CANCELLED`). Nothing
    /// changed; do not retry on your own (1.5).
    Declined,
    /// The helper is not in an admin-only directory (portable build, or a
    /// tampered install): elevating it would hand admin to whoever can
    /// replace it (section 6).
    NotInstalled(AclFailure),
    /// `ShellExecuteExW` failed for another reason ("reinstall or repair").
    Failed { code: u32 },
    /// The shell returned no process handle.
    NoProcess,
}

/// The helper process, as the shell started it. Holding the handle pins the
/// PID (so the server-PID check cannot be fooled by reuse) and gives the
/// UI's second "helper gone" signal.
#[derive(Debug)]
pub struct HelperProcess {
    handle: Owned,
    pid: u32,
}

impl HelperProcess {
    /// Wraps a process handle the caller owns.
    pub fn from_handle(handle: Owned) -> Option<Self> {
        // SAFETY: a valid process handle; GetProcessId only queries it.
        let pid = unsafe { GetProcessId(handle.0) };
        (pid != 0).then_some(Self { handle, pid })
    }

    pub fn pid(&self) -> u32 {
        self.pid
    }

    pub fn handle(&self) -> HANDLE {
        self.handle.0
    }

    /// True if the process exited within `timeout`. Never ends it.
    pub fn wait_exit(&self, timeout: Duration) -> bool {
        let ms = u32::try_from(timeout.as_millis()).unwrap_or(u32::MAX - 1);
        // SAFETY: valid process handle.
        unsafe { WaitForSingleObject(self.handle.0, ms) == WAIT_OBJECT_0 }
    }

    /// True if the process has exited (does not wait).
    pub fn has_exited(&self) -> bool {
        self.wait_exit(Duration::ZERO)
    }

    /// The exit code, once the process has exited; `None` while it runs, or
    /// if the handle may not read it.
    pub fn exit_code(&self) -> Option<u32> {
        if !self.has_exited() {
            return None;
        }
        let mut code = 0u32;
        // SAFETY: valid process handle and out pointer.
        unsafe { GetExitCodeProcess(self.handle.0, &mut code) }
            .ok()
            .map(|()| code)
    }

    /// Opens process `pid` with only the rights this type uses (wait and
    /// read the exit code). Tests use it on processes they started.
    #[doc(hidden)]
    pub fn open_for_tests(pid: u32) -> Option<Self> {
        use windows::Win32::System::Threading::{
            OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
        };
        // SAFETY: plain query; the returned handle is owned below.
        let h = unsafe {
            OpenProcess(
                PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
                false,
                pid,
            )
        }
        .ok()?;
        Self::from_handle(Owned(h))
    }
}

/// Starts `helper_exe` elevated through the `runas` verb (1.2).
///
/// **Shows a UAC prompt.** Call it only from a worker thread (the call
/// blocks while the prompt is up), only as the direct result of a user
/// action that needs admin, and only after [`check_admin_only_writable`]
/// passed for `helper_exe` (which this function checks again).
pub fn launch_elevated(
    helper_exe: &Path,
    params: &SessionParams,
    owner_window: Option<HWND>,
) -> Result<HelperProcess, LaunchError> {
    check_admin_only_writable(helper_exe).map_err(LaunchError::NotInstalled)?;

    let file = wide_os(helper_exe.as_os_str());
    let args = wide(&params.command_line());
    let mut sysdir = vec![0u16; 260];
    // SAFETY: the buffer is valid for its length.
    let n = unsafe { GetSystemDirectoryW(Some(&mut sysdir)) } as usize;
    if n == 0 || n >= sysdir.len() {
        return Err(LaunchError::Failed {
            code: super::last_error(),
        });
    }
    sysdir.truncate(n);
    sysdir.push(0);

    // The shell may hand the launch to COM-based handlers; initialise COM
    // on this worker thread as ShellExecuteEx's documentation asks.
    // SAFETY: balanced by CoUninitialize below when it succeeded.
    let com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };

    let mut sei = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
        hwnd: owner_window.unwrap_or_default(),
        lpVerb: w!("runas"),
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: PCWSTR(args.as_ptr()),
        lpDirectory: PCWSTR(sysdir.as_ptr()),
        nShow: SW_HIDE.0,
        ..Default::default()
    };
    // SAFETY: every string outlives the call; the struct is fully initialised.
    let r = unsafe { ShellExecuteExW(&mut sei) };
    if com.is_ok() {
        // SAFETY: paired with the successful CoInitializeEx above.
        unsafe { CoUninitialize() };
    }
    match r {
        Ok(()) => {
            if sei.hProcess.is_invalid() || sei.hProcess.0.is_null() {
                return Err(LaunchError::NoProcess);
            }
            HelperProcess::from_handle(Owned(sei.hProcess)).ok_or(LaunchError::NoProcess)
        }
        Err(e) if win32_code(&e) == ERROR_CANCELLED.0 => Err(LaunchError::Declined),
        Err(e) => Err(LaunchError::Failed {
            code: win32_code(&e),
        }),
    }
}

/// Why connecting to a launched helper failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnectError {
    /// The pipe did not appear, or could not be opened, in time.
    Open { code: u32 },
    /// The pipe's server is not the process we launched: a squatter (2.6).
    ServerPidMismatch { expected: u32, actual: Option<u32> },
    /// The server runs in another session.
    SessionMismatch,
    /// The helper speaks another version: "OxidePanel was updated while
    /// running; restart it" (1.5).
    VersionMismatch { helper_version: u32 },
    /// Anything else during the handshake: an internal error.
    Handshake(String),
    /// The helper exited before its pipe appeared because another helper
    /// still holds the machine journal: it is finishing a request the UI
    /// gave up on. Nothing was changed. Show "The administrator helper is
    /// still finishing the last change; try again in a moment."
    JournalInUse,
    /// The helper exited before its pipe appeared, for another reason.
    /// `code` is its exit code, if this process may read it.
    HelperExited { code: Option<u32> },
}

pub use crate::session::ClientError;

/// A verified, handshaken connection to the helper. One request at a time.
pub struct HelperClient {
    pipe: Pipe,
    ids: RequestIds,
    helper_pid: u32,
    broken: bool,
}

impl std::fmt::Debug for HelperClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HelperClient")
            .field("helper_pid", &self.helper_pid)
            .field("broken", &self.broken)
            .finish()
    }
}

/// Opens the pipe, checks that its server is `expected_server_pid` in our
/// session, and runs the handshake (2.5, 2.6, 3.3). `watch` is the helper's
/// process handle, so waits end early if it dies; it must outlive the
/// client.
pub fn connect(
    params: &SessionParams,
    expected_server_pid: u32,
    watch: Option<HANDLE>,
    timeout: Duration,
) -> Result<HelperClient, ConnectError> {
    connect_with_version(
        params,
        expected_server_pid,
        watch,
        timeout,
        PROTOCOL_VERSION,
    )
}

/// [`connect`] announcing a chosen protocol version. Only tests use another
/// version (to see the mismatch path).
pub fn connect_with_version(
    params: &SessionParams,
    expected_server_pid: u32,
    watch: Option<HANDLE>,
    timeout: Duration,
    version: u32,
) -> Result<HelperClient, ConnectError> {
    let h = open_client(&params.pipe_name, timeout).map_err(|code| ConnectError::Open { code })?;
    let mut pipe = Pipe::new(h, watch).map_err(|code| ConnectError::Open { code })?;

    let actual = pipe.server_pid();
    if actual != Some(expected_server_pid) {
        return Err(ConnectError::ServerPidMismatch {
            expected: expected_server_pid,
            actual,
        });
    }
    let mut own_session = 0;
    // SAFETY: valid out pointer.
    let own = unsafe { ProcessIdToSessionId(std::process::id(), &mut own_session) }.is_ok();
    if !own || pipe.server_session() != Some(own_session) {
        return Err(ConnectError::SessionMismatch);
    }

    let helper_pid =
        crate::session::client_hello(&mut pipe, &params.nonce, version, Some(expected_server_pid))
            .map_err(|e| match e {
                crate::session::HandshakeError::VersionMismatch { helper_version } => {
                    ConnectError::VersionMismatch { helper_version }
                }
                crate::session::HandshakeError::Failed(m) => ConnectError::Handshake(m),
            })?;
    Ok(HelperClient {
        pipe,
        ids: RequestIds::default(),
        helper_pid,
        broken: false,
    })
}

impl HelperClient {
    pub fn helper_pid(&self) -> u32 {
        self.helper_pid
    }

    /// Sends one request and waits for its response. `Ok(Err(_))` is a
    /// per-request error and the session continues; `Err(_)` ends it.
    pub fn request(&mut self, request: Request) -> Result<Result<Reply, HelperError>, ClientError> {
        if self.broken {
            return Err(ClientError::Closed);
        }
        let r = self.request_inner(request);
        if r.is_err() {
            self.broken = true;
        }
        r
    }

    fn request_inner(
        &mut self,
        request: Request,
    ) -> Result<Result<Reply, HelperError>, ClientError> {
        crate::session::exchange_default(&mut self.pipe, &mut self.ids, request)
    }

    /// Asks the helper to exit and waits for its acknowledgement.
    pub fn shutdown(mut self) -> Result<(), ClientError> {
        match self.request(Request::Shutdown)? {
            Ok(Reply::ShuttingDown) => Ok(()),
            other => Err(ClientError::Protocol(format!(
                "unexpected answer to Shutdown: {other:?}"
            ))),
        }
    }

    /// Writes raw bytes to the pipe. Only for tests of the helper's
    /// protocol-violation handling.
    #[doc(hidden)]
    pub fn send_raw_for_tests(&mut self, bytes: &[u8]) -> Result<(), ClientError> {
        use crate::frame::Transport;
        self.pipe
            .write_all(bytes, Some(WRITE_TIMEOUT))
            .map_err(|e| map_frame_error(e.into()))
    }

    /// Waits for the helper to close the pipe. Only for tests.
    #[doc(hidden)]
    pub fn expect_closed_for_tests(&mut self, timeout: Duration) -> bool {
        matches!(
            read_frame(&mut self.pipe, Some(timeout)),
            Err(FrameError::Transport(crate::TransportError::Closed { .. }))
                | Err(FrameError::Transport(crate::TransportError::PeerGone))
                | Err(FrameError::Truncated)
        )
    }
}

use crate::session::map_frame_error;

/// A running helper session: the connection and the process behind it.
/// Fields drop in order, so the pipe closes before the process handle.
#[derive(Debug)]
pub struct HelperSession {
    pub client: HelperClient,
    pub process: HelperProcess,
}

impl HelperSession {
    /// Gives the session up without asking the helper anything (it hung,
    /// or the connection broke): closes the pipe now and keeps the helper's
    /// process handle. The helper exits once whatever it is doing returns
    /// and it finds the pipe closed. Ask the returned handle
    /// ([`HelperProcess::wait_exit`], [`HelperProcess::has_exited`]) before
    /// starting another helper: while the old one runs it holds the machine
    /// journal, and a new one would only exit with
    /// [`ConnectError::JournalInUse`]. Never ends the process.
    pub fn abandon(self) -> HelperProcess {
        let HelperSession { client, process } = self;
        drop(client);
        process
    }
}

/// Why [`start_helper`] failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartError {
    /// The user declined the prompt. Show "Administrator permission was
    /// declined" with **Try again**; no automatic retry.
    Declined,
    /// Portable build or unprotected install: no helper (6.3).
    NotInstalled(AclFailure),
    /// The helper could not start ("reinstall or repair").
    Failed { code: u32 },
    /// It started but never connected, or the connection failed
    /// verification or the handshake.
    Connect(ConnectError),
    /// This process's own identity could not be read.
    NoIdentity,
}

/// Launches `helper_exe` (normally `<directory of oxidepanel.exe>\
/// oxidepanel-helper.exe`), connects and handshakes. **Shows a UAC prompt**; see [`launch_elevated`].
///
/// On a failure after the helper process was created, the process is let
/// go of here; use [`start_helper_keeping`] to keep it.
pub fn start_helper(
    helper_exe: &Path,
    owner_window: Option<HWND>,
) -> Result<HelperSession, StartError> {
    start_helper_keeping(helper_exe, owner_window).map_err(|f| f.error)
}

/// [`start_helper`], but a failure after the helper process was created
/// (its pipe never opened in time, the handshake failed, a version
/// mismatch, an early exit) also returns that process
/// ([`StartFailure::process`]). It may still be running (and holding the
/// machine journal): the caller keeps it and starts no other helper until
/// [`HelperProcess::has_exited`] (or [`HelperProcess::wait_exit`]) says it
/// has gone. Never ends the process. **Shows a UAC prompt**.
pub fn start_helper_keeping(
    helper_exe: &Path,
    owner_window: Option<HWND>,
) -> Result<HelperSession, StartFailure> {
    let params = SessionParams::generate()
        .ok_or_else(|| StartFailure::without_process(StartError::NoIdentity))?;
    let process = launch_elevated(helper_exe, &params, owner_window).map_err(|e| {
        StartFailure::without_process(match e {
            LaunchError::Declined => StartError::Declined,
            LaunchError::NotInstalled(f) => StartError::NotInstalled(f),
            LaunchError::Failed { code } => StartError::Failed { code },
            LaunchError::NoProcess => StartError::Failed { code: 0 },
        })
    })?;
    connect_or_keep(process, |process| {
        connect_until_exit(
            CONNECT_TIMEOUT,
            |slice| connect(&params, process.pid(), Some(process.handle()), slice),
            || process.has_exited().then(|| process.exit_code()),
        )
    })
    .map(|(client, process)| HelperSession { client, process })
}

/// The session once `connect` succeeds; otherwise the failure, carrying
/// the process.
fn connect_or_keep<C>(
    process: HelperProcess,
    connect: impl FnOnce(&HelperProcess) -> Result<C, ConnectError>,
) -> Result<(C, HelperProcess), StartFailure> {
    match connect(&process) {
        Ok(client) => Ok((client, process)),
        Err(e) => Err(StartFailure {
            error: StartError::Connect(e),
            process: Some(process),
        }),
    }
}

/// Why [`start_helper_keeping`] failed, and the helper process if one was
/// created.
#[derive(Debug)]
pub struct StartFailure {
    pub error: StartError,
    /// The helper process, when the failure came after it was created. It
    /// may still be running: keep it until it has exited.
    pub process: Option<HelperProcess>,
}

impl StartFailure {
    fn without_process(error: StartError) -> Self {
        StartFailure {
            error,
            process: None,
        }
    }
}

/// Tries `attempt` (a connect with the given time slice) until it succeeds,
/// fails for a reason other than the pipe not being there yet (or busy),
/// `timeout` passes, or the helper has exited (`exited`: `Some(exit code if
/// readable)` once it has). A helper that exits before its pipe appears is
/// reported at once, not after the whole connect timeout:
/// [`ConnectError::JournalInUse`] for [`HELPER_EXIT_JOURNAL_IN_USE`], else
/// [`ConnectError::HelperExited`]. Any other open failure (access denied,
/// say) is reported at once, as a single connect would.
fn connect_until_exit<T>(
    timeout: Duration,
    mut attempt: impl FnMut(Duration) -> Result<T, ConnectError>,
    exited: impl Fn() -> Option<Option<u32>>,
) -> Result<T, ConnectError> {
    let deadline = Instant::now() + timeout;
    loop {
        let began = Instant::now();
        let slice = deadline.saturating_duration_since(began).min(EXIT_POLL);
        match attempt(slice) {
            Err(ConnectError::Open { code }) => {
                if let Some(exit) = exited() {
                    return Err(match exit {
                        Some(HELPER_EXIT_JOURNAL_IN_USE) => ConnectError::JournalInUse,
                        code => ConnectError::HelperExited { code },
                    });
                }
                if !pipe_not_ready(code) || Instant::now() >= deadline {
                    return Err(ConnectError::Open { code });
                }
                // An attempt that gave up before its slice was used must not
                // turn this into a busy loop: wait out the rest of it.
                let rest = slice.saturating_sub(began.elapsed());
                if !rest.is_zero() {
                    std::thread::sleep(rest);
                }
            }
            other => return other,
        }
    }
}

/// The open failures [`super::pipe::open_with_flags`] itself waits on: the
/// pipe does not exist yet, or all its instances are busy. Only these are
/// worth another attempt.
fn pipe_not_ready(code: u32) -> bool {
    code == ERROR_FILE_NOT_FOUND.0 || code == ERROR_PIPE_BUSY.0
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const NOT_FOUND: u32 = 2;

    /// A child that runs until its standard input closes, with no window.
    fn waiting_child() -> std::process::Child {
        Command::new("cmd.exe")
            .args(["/d", "/c", "set /p x="])
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("cmd.exe starts")
    }

    #[test]
    fn a_kept_process_handle_tells_running_from_exited_and_reads_the_code() {
        let mut child = waiting_child();
        let p = HelperProcess::open_for_tests(child.id()).expect("open child");
        assert_eq!(p.pid(), child.id());
        assert!(!p.has_exited());
        assert!(!p.wait_exit(Duration::from_millis(50)));
        assert_eq!(p.exit_code(), None, "no code while it runs");

        drop(child.stdin.take()); // EOF: `set /p` returns, cmd exits
        assert!(p.wait_exit(Duration::from_secs(10)));
        assert!(p.has_exited());
        assert!(p.exit_code().is_some());
        let _ = child.wait();
    }

    #[test]
    fn the_exit_code_is_the_childs_own() {
        let mut child = Command::new("cmd.exe")
            .args(["/d", "/c", "exit 62"])
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("cmd.exe starts");
        let p = HelperProcess::open_for_tests(child.id()).expect("open child");
        assert!(p.wait_exit(Duration::from_secs(10)));
        assert_eq!(p.exit_code(), Some(HELPER_EXIT_JOURNAL_IN_USE));
        let _ = child.wait();
    }

    #[test]
    fn a_helper_that_exits_for_a_held_journal_is_told_apart_at_once() {
        let start = Instant::now();
        let tries = std::cell::Cell::new(0);
        let r: Result<(), _> = connect_until_exit(
            Duration::from_secs(10),
            |_| {
                tries.set(tries.get() + 1);
                Err(ConnectError::Open { code: NOT_FOUND })
            },
            || (tries.get() >= 3).then_some(Some(HELPER_EXIT_JOURNAL_IN_USE)),
        );
        assert_eq!(r, Err(ConnectError::JournalInUse));
        assert_eq!(tries.get(), 3);
        assert!(start.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn other_early_exits_carry_their_code_or_none() {
        for (code, want) in [
            (Some(61), ConnectError::HelperExited { code: Some(61) }),
            (None, ConnectError::HelperExited { code: None }),
        ] {
            let r: Result<(), _> = connect_until_exit(
                Duration::from_secs(10),
                |_| Err(ConnectError::Open { code: NOT_FOUND }),
                || Some(code),
            );
            assert_eq!(r, Err(want));
        }
    }

    #[test]
    fn a_running_helper_whose_pipe_never_appears_times_out_as_before() {
        let r: Result<(), _> = connect_until_exit(
            Duration::from_millis(250),
            |slice| {
                std::thread::sleep(slice);
                Err(ConnectError::Open { code: NOT_FOUND })
            },
            || None,
        );
        assert_eq!(r, Err(ConnectError::Open { code: NOT_FOUND }));
    }

    #[test]
    fn a_failed_connect_hands_back_the_running_process() {
        let mut child = waiting_child();
        let p = HelperProcess::open_for_tests(child.id()).expect("open child");
        let r: Result<((), HelperProcess), _> =
            connect_or_keep(p, |_| Err(ConnectError::Open { code: NOT_FOUND }));
        let Err(f) = r else {
            panic!("expected a failure");
        };
        assert_eq!(
            f.error,
            StartError::Connect(ConnectError::Open { code: NOT_FOUND })
        );
        let kept = f.process.expect("the process comes back");
        assert_eq!(kept.pid(), child.id());
        assert!(!kept.has_exited(), "still running: the caller must wait");
        drop(child.stdin.take()); // EOF: `set /p` returns, cmd exits
        assert!(kept.wait_exit(Duration::from_secs(10)));
        let _ = child.wait();
    }

    #[test]
    fn a_connected_session_keeps_its_process() {
        let mut child = waiting_child();
        let p = HelperProcess::open_for_tests(child.id()).expect("open child");
        let (client, kept) = connect_or_keep(p, |_| Ok(7)).expect("connected");
        assert_eq!(client, 7);
        assert_eq!(kept.pid(), child.id());
        drop(child.stdin.take());
        let _ = child.wait();
    }

    #[test]
    fn a_failure_before_any_process_carries_none() {
        let f = StartFailure::without_process(StartError::Declined);
        assert_eq!(f.error, StartError::Declined);
        assert!(f.process.is_none());
    }

    const ACCESS_DENIED: u32 = 5;
    const PIPE_BUSY: u32 = 231;

    #[test]
    fn an_open_failure_that_waiting_cannot_cure_is_reported_at_once() {
        let start = Instant::now();
        let tries = std::cell::Cell::new(0);
        let r: Result<(), _> = connect_until_exit(
            Duration::from_secs(10),
            |_| {
                tries.set(tries.get() + 1);
                Err(ConnectError::Open {
                    code: ACCESS_DENIED,
                })
            },
            || None,
        );
        assert_eq!(
            r,
            Err(ConnectError::Open {
                code: ACCESS_DENIED
            })
        );
        assert_eq!(tries.get(), 1, "one attempt, not a loop to the deadline");
        assert!(start.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn a_helper_that_exited_is_still_told_apart_behind_any_open_failure() {
        let r: Result<(), _> = connect_until_exit(
            Duration::from_secs(10),
            |_| {
                Err(ConnectError::Open {
                    code: ACCESS_DENIED,
                })
            },
            || Some(Some(HELPER_EXIT_JOURNAL_IN_USE)),
        );
        assert_eq!(r, Err(ConnectError::JournalInUse));
    }

    #[test]
    fn an_attempt_that_returns_early_does_not_spin() {
        for code in [NOT_FOUND, PIPE_BUSY] {
            let start = Instant::now();
            let tries = std::cell::Cell::new(0u32);
            let r: Result<(), _> = connect_until_exit(
                Duration::from_millis(500),
                |_| {
                    // Gives up at once, without using its slice.
                    tries.set(tries.get() + 1);
                    Err(ConnectError::Open { code })
                },
                || None,
            );
            assert_eq!(r, Err(ConnectError::Open { code }));
            assert!(start.elapsed() >= Duration::from_millis(500));
            // One attempt per 100 ms slice, not thousands.
            assert!(tries.get() <= 8, "{code}: {} attempts", tries.get());
        }
    }

    #[test]
    fn success_and_other_errors_pass_straight_through() {
        let mut tries = 0;
        let r = connect_until_exit(
            Duration::from_secs(10),
            |_| {
                tries += 1;
                if tries < 2 {
                    Err(ConnectError::Open { code: NOT_FOUND })
                } else {
                    Ok(7)
                }
            },
            || None,
        );
        assert_eq!(r, Ok(7));
        let r: Result<(), _> = connect_until_exit(
            Duration::from_secs(10),
            |_| Err(ConnectError::SessionMismatch),
            || Some(Some(HELPER_EXIT_JOURNAL_IN_USE)),
        );
        assert_eq!(r, Err(ConnectError::SessionMismatch));
    }
}
