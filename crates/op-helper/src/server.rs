//! The pipe server: create the one instance, verify the one client, run the
//! handshake, serve requests until the UI goes (design sections 2, 3, 4).
//!
//! Any verification, handshake, framing or protocol failure ends the
//! session with no reply and a distinct [`Exit`] code; the helper never
//! resynchronises a stream it no longer understands (3.4).

use std::path::PathBuf;
use std::time::Duration;

use op_proto::frame::{FrameError, Transport, TransportError, read_frame, write_frame};
use op_proto::win::Owned;
use op_proto::win::pipe::Pipe;
use op_proto::{
    CONNECT_TIMEOUT, ClientHello, HELLO_TIMEOUT, HelloStatus, IdGuard, Nonce, PROTOCOL_VERSION,
    RequestFrame, ResponseFrame, ServerHello, decode, encode,
};

use crate::handler::{Control, Handler, SessionInfo};
use crate::win;

const WRITE_TIMEOUT: Duration = Duration::from_secs(5);

/// Why the helper exited. The value is the process exit code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
pub enum Exit {
    CleanShutdown = 0,
    /// The pipe closed: the UI exited or closed it.
    UiGonePipe = 10,
    /// The UI process handle was signalled.
    UiGoneProcess = 11,
    /// The pipe name was taken (squatter, or a second helper).
    PipeCreateFailed = 20,
    ConnectTimeout = 21,
    PeerPidMismatch = 30,
    PeerImageMismatch = 31,
    PeerTokenMismatch = 32,
    NonceMismatch = 33,
    VersionMismatch = 34,
    PeerSessionMismatch = 35,
    ProtocolViolation = 40,
    /// A response could not be written: the UI went away mid-reply.
    WriteFailed = 41,
    BadArgs = 50,
    /// The claimed UI process could not be opened or found.
    UiNotFound = 51,
    NotElevated = 60,
    /// The helper or the UI binary is not in an admin-only directory.
    NotInstalled = 61,
    /// Another helper still holds the machine journal (it is finishing a
    /// request the UI gave up on). This helper exits before creating its
    /// pipe and changes nothing; the client reports it as
    /// `ConnectError::JournalInUse`.
    JournalInUse = op_proto::client::HELPER_EXIT_JOURNAL_IN_USE as i32,
    Internal = 70,
}

impl Exit {
    pub fn code(self) -> i32 {
        self as i32
    }
}

/// Everything the server checks the client against. Built from the
/// validated command line by `main`, or directly by tests.
#[derive(Debug, Clone)]
pub struct ServerConfig {
    pub pipe_name: String,
    pub ui_pid: u32,
    /// Canonical account SID (see [`win::canonical_user_sid`]).
    pub ui_sid: String,
    pub nonce: Nonce,
    /// `<helper directory>\oxidepanel.exe` in production.
    pub expected_ui_image: PathBuf,
    pub connect_timeout: Duration,
}

impl ServerConfig {
    pub fn new(
        pipe_name: String,
        ui_pid: u32,
        ui_sid: String,
        nonce: Nonce,
        expected_ui_image: PathBuf,
    ) -> Self {
        Self {
            pipe_name,
            ui_pid,
            ui_sid,
            nonce,
            expected_ui_image,
            connect_timeout: CONNECT_TIMEOUT,
        }
    }
}

/// A created pipe waiting for its client.
pub struct Listening {
    pipe: Pipe,
    // Declared after `pipe`: the pipe's watch handle refers to it.
    ui_proc: Option<Owned>,
    /// True when the UI process could not be opened (5.4): the image check
    /// falls back to the process name, which proves nothing on its own.
    weak_image_check: bool,
}

impl Listening {
    /// The server pipe handle (tests read its descriptor back).
    pub fn pipe_handle(&self) -> windows::Win32::Foundation::HANDLE {
        self.pipe.handle()
    }
}

/// Opens the UI process and creates the pipe. After this returns, the UI
/// can connect.
pub fn listen(cfg: &ServerConfig) -> Result<Listening, Exit> {
    if !op_proto::is_valid_pipe_name(&cfg.pipe_name) {
        return Err(Exit::BadArgs);
    }
    if win::canonical_user_sid(&cfg.ui_sid).as_deref() != Some(cfg.ui_sid.as_str()) {
        return Err(Exit::BadArgs);
    }
    // Hold the UI's handle from the start: its PID cannot be reused while
    // we hold it, and it is the second "UI gone" signal (2.6, step 0).
    let (ui_proc, weak_image_check) = match win::open_process_for_watch(cfg.ui_pid) {
        Ok(h) => (Some(h), false),
        // Cross-account elevation may forbid this (5.4). Continue only if
        // the process at least exists in our session.
        Err(_) if win::process_name_by_wts(cfg.ui_pid).is_some() => (None, true),
        Err(_) => return Err(Exit::UiNotFound),
    };
    let h =
        win::create_server_pipe(&cfg.pipe_name, &cfg.ui_sid).map_err(|_| Exit::PipeCreateFailed)?;
    let watch = ui_proc.as_ref().map(|o| o.raw());
    let pipe = Pipe::new(h, watch).map_err(|_| Exit::Internal)?;
    Ok(Listening {
        pipe,
        ui_proc,
        weak_image_check,
    })
}

/// Waits for the client, verifies it, runs the handshake and serves
/// requests with `handler` until the session ends.
pub fn serve(l: Listening, cfg: &ServerConfig, handler: &mut Handler) -> Exit {
    let Listening {
        mut pipe,
        ui_proc,
        weak_image_check,
    } = l;

    match pipe.accept(cfg.connect_timeout) {
        Ok(()) => {}
        Err(TransportError::PeerGone) => return Exit::UiGoneProcess,
        Err(_) => return Exit::ConnectTimeout,
    }

    // Kernel-reported facts, before reading a byte (2.6, steps 1-3).
    if pipe.client_pid() != Some(cfg.ui_pid) {
        return Exit::PeerPidMismatch;
    }
    let image_ok = if weak_image_check {
        let expected = cfg
            .expected_ui_image
            .file_name()
            .map(|n| n.to_string_lossy().into_owned());
        let actual = win::process_name_by_wts(cfg.ui_pid);
        matches!((expected, actual), (Some(e), Some(a)) if e.eq_ignore_ascii_case(&a))
    } else {
        ui_proc
            .as_ref()
            .and_then(|h| win::process_image(h.raw()))
            .is_some_and(|img| {
                img.as_os_str()
                    .to_string_lossy()
                    .eq_ignore_ascii_case(&cfg.expected_ui_image.as_os_str().to_string_lossy())
            })
    };
    if !image_ok {
        return Exit::PeerImageMismatch;
    }
    let own_session = win::session_of(std::process::id());
    if own_session.is_none() || pipe.client_session() != own_session {
        return Exit::PeerSessionMismatch;
    }

    // The hello, then the token behind it (step 4), then the nonce (step
    // 5), then the version (step 6).
    let hello = match read_frame(&mut pipe, Some(HELLO_TIMEOUT)) {
        Ok(b) => b,
        Err(e) => return gone_or(e, Exit::ProtocolViolation),
    };
    let ident = match win::client_identity(pipe.handle()) {
        Ok(i) => i,
        Err(_) => return Exit::PeerTokenMismatch,
    };
    if ident.impersonation_level > win::IDENTIFICATION_LEVEL
        || ident.user_sid != cfg.ui_sid
        || ident.integrity_rid != win::MEDIUM_RID
        || ident.elevated
        || Some(ident.session_id) != own_session
    {
        return Exit::PeerTokenMismatch;
    }
    handler.set_session(SessionInfo {
        acting_for: ident.user_sid,
        logon_luid: ident.logon_luid,
        ui_pid: cfg.ui_pid,
    });
    // A request still waiting when the UI exits stops waiting (see
    // `wait`). A second handle to the same process (its PID cannot be
    // reused while `ui_proc` is held), so the pipe's watch keeps its own.
    // The thread blocks in one wait and ends with the process. Without a
    // handle (cross-account, 5.4) waits run to their own bounds.
    // The flag is this instance's own, bound to this (the request) thread
    // until `serve` returns.
    let watch = crate::wait::UiWatch::bind();
    if ui_proc.is_some()
        && let Ok(h) = win::open_process_for_watch(cfg.ui_pid)
    {
        let mark = watch.marker();
        let _ = std::thread::Builder::new()
            .name("ui-exit-watch".into())
            .spawn(move || {
                if win::wait_for_exit(&h) {
                    mark();
                }
            });
    }
    serve_after_hello(&mut pipe, &hello, &cfg.nonce, PROTOCOL_VERSION, handler)
}

/// Reads the client hello, then [`serve_after_hello`]. For transports whose
/// peer is already trusted: the in-process test channel.
pub fn serve_stream<T: Transport + ?Sized>(
    t: &mut T,
    nonce: &Nonce,
    version: u32,
    handler: &mut Handler,
) -> Exit {
    let hello = match read_frame(t, Some(HELLO_TIMEOUT)) {
        Ok(b) => b,
        Err(e) => return gone_or(e, Exit::ProtocolViolation),
    };
    serve_after_hello(t, &hello, nonce, version, handler)
}

/// Checks the hello's nonce and version, answers it, then serves requests
/// until the UI goes or asks to shut down. Transport-independent: the pipe
/// server runs it after verifying the peer, tests run it over memory.
/// `version` is the helper's protocol version (tests pass another one to
/// exercise the mismatch path).
pub fn serve_after_hello<T: Transport + ?Sized>(
    t: &mut T,
    hello: &[u8],
    nonce: &Nonce,
    version: u32,
    handler: &mut Handler,
) -> Exit {
    let Some(hello) = ClientHello::decode(hello) else {
        return Exit::ProtocolViolation;
    };
    // Nonce first: an unauthenticated peer learns nothing, not even our
    // version.
    if !nonce.matches(&hello.nonce) {
        return Exit::NonceMismatch;
    }
    let pid = std::process::id();
    if hello.protocol_version != version {
        let reply = ServerHello {
            protocol_version: version,
            status: HelloStatus::VersionMismatch,
            helper_pid: pid,
        };
        let _ = write_frame(t, &reply.encode(), Some(WRITE_TIMEOUT));
        return Exit::VersionMismatch;
    }
    let reply = ServerHello {
        protocol_version: version,
        status: HelloStatus::Accepted,
        helper_pid: pid,
    };
    if write_frame(t, &reply.encode(), Some(WRITE_TIMEOUT)).is_err() {
        return Exit::WriteFailed;
    }

    // Serve. No idle timeout (4.1); one request at a time.
    let mut ids = IdGuard::default();
    loop {
        let body = match read_frame(t, None) {
            Ok(b) => b,
            Err(e) => return gone_or(e, Exit::ProtocolViolation),
        };
        let Some(frame) = decode::<RequestFrame>(&body) else {
            return Exit::ProtocolViolation;
        };
        if !ids.accept(frame.id) {
            return Exit::ProtocolViolation;
        }
        // A request that is running completes (within its own bound) and is
        // journalled even if the UI disappears meanwhile (4.2).
        let (result, control) = handler.handle(frame.request);
        let resp = ResponseFrame {
            id: frame.id,
            result,
        };
        let Ok(bytes) = encode(&resp) else {
            return Exit::Internal;
        };
        if write_frame(t, &bytes, Some(WRITE_TIMEOUT)).is_err() {
            return Exit::WriteFailed;
        }
        if control == Control::Exit {
            return Exit::CleanShutdown;
        }
    }
}

/// Maps a clean end of stream to "UI gone"; anything else is `otherwise`.
fn gone_or(e: FrameError, otherwise: Exit) -> Exit {
    match e {
        FrameError::Transport(TransportError::Closed { .. }) => Exit::UiGonePipe,
        FrameError::Transport(TransportError::PeerGone) => Exit::UiGoneProcess,
        _ => otherwise,
    }
}

/// [`listen`] then [`serve`].
pub fn run(cfg: &ServerConfig, handler: &mut Handler) -> Exit {
    match listen(cfg) {
        Ok(l) => serve(l, cfg, handler),
        Err(e) => e,
    }
}

#[cfg(test)]
mod tests {
    use super::Exit;

    /// The UI tells a held journal from any other early exit by this code.
    #[test]
    fn a_held_journal_exits_with_the_code_the_ui_reads() {
        assert_eq!(
            u32::try_from(Exit::JournalInUse.code()).ok(),
            Some(op_proto::client::HELPER_EXIT_JOURNAL_IN_USE)
        );
    }
}
