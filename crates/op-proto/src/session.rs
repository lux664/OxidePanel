//! The UI's half of a session over any [`Transport`]: the hello exchange and
//! one request/response round trip.
//!
//! [`crate::client`] runs these over the verified named pipe; tests run the
//! very same code over [`duplex`], an in-memory pipe, against the helper's
//! real request loop. Nothing here depends on Windows.

use std::collections::VecDeque;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant};

use crate::frame::{FrameError, Transport, TransportError, read_frame, write_frame};
use crate::{
    ClientHello, HELLO_TIMEOUT, HelloStatus, HelperError, Nonce, REQUEST_HARD_TIMEOUT, Reply,
    Request, RequestFrame, RequestIds, ResponseFrame, ServerHello, decode, encode,
};

/// Bound on writing one frame.
pub const WRITE_TIMEOUT: Duration = Duration::from_secs(5);

/// Why the hello exchange failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HandshakeError {
    /// The helper speaks another version: "OxidePanel was updated while
    /// running; restart it" (1.5).
    VersionMismatch { helper_version: u32 },
    /// Anything else: an internal error.
    Failed(String),
}

/// Sends the client hello and checks the reply. `expected_pid` is the
/// launched helper's process id, when known. Returns the helper's pid.
pub fn client_hello<T: Transport + ?Sized>(
    t: &mut T,
    nonce: &Nonce,
    version: u32,
    expected_pid: Option<u32>,
) -> Result<u32, HandshakeError> {
    let hello = ClientHello {
        protocol_version: version,
        nonce: nonce.0,
    };
    write_frame(t, &hello.encode(), Some(HELLO_TIMEOUT))
        .map_err(|e| HandshakeError::Failed(format!("sending hello: {e}")))?;
    let body = read_frame(t, Some(HELLO_TIMEOUT))
        .map_err(|e| HandshakeError::Failed(format!("no hello reply: {e}")))?;
    let reply = ServerHello::decode(&body)
        .ok_or_else(|| HandshakeError::Failed("malformed hello reply".into()))?;
    if let Some(pid) = expected_pid
        && reply.helper_pid != pid
    {
        return Err(HandshakeError::Failed(format!(
            "hello from pid {}, expected {pid}",
            reply.helper_pid
        )));
    }
    match reply.status {
        HelloStatus::VersionMismatch => Err(HandshakeError::VersionMismatch {
            helper_version: reply.protocol_version,
        }),
        HelloStatus::Accepted if reply.protocol_version != version => {
            Err(HandshakeError::VersionMismatch {
                helper_version: reply.protocol_version,
            })
        }
        HelloStatus::Accepted => Ok(reply.helper_pid),
    }
}

/// A request that did not produce a response. Every variant ends the
/// session: the UI handles it as a helper crash (4.3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClientError {
    /// The helper closed the pipe or exited. The outcome of an in-flight
    /// request is unknown.
    Closed,
    /// No response within [`REQUEST_HARD_TIMEOUT`]: the helper is hung.
    Hung,
    /// The request does not fit in one frame.
    TooLarge,
    /// The response was malformed or answered another id.
    Protocol(String),
}

impl std::fmt::Display for ClientError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}

impl std::error::Error for ClientError {}

/// Maps a framing failure while waiting for a response.
pub fn map_frame_error(e: FrameError) -> ClientError {
    match e {
        FrameError::Transport(TransportError::TimedOut) => ClientError::Hung,
        FrameError::Transport(_) | FrameError::Truncated => ClientError::Closed,
        FrameError::TooLarge(_) => ClientError::Protocol("oversized response".into()),
        FrameError::Empty => ClientError::Protocol("empty response".into()),
    }
}

/// Sends one request and waits (at most `timeout`) for its response.
/// `Ok(Err(_))` is a per-request error and the session continues; `Err(_)`
/// ends it.
pub fn exchange<T: Transport + ?Sized>(
    t: &mut T,
    ids: &mut RequestIds,
    request: Request,
    timeout: Duration,
) -> Result<Result<Reply, HelperError>, ClientError> {
    let id = ids.next();
    let body = encode(&RequestFrame { id, request }).map_err(|_| ClientError::TooLarge)?;
    write_frame(t, &body, Some(WRITE_TIMEOUT)).map_err(map_frame_error)?;
    let body = read_frame(t, Some(timeout)).map_err(map_frame_error)?;
    let resp: ResponseFrame =
        decode(&body).ok_or_else(|| ClientError::Protocol("undecodable response".into()))?;
    if resp.id != id {
        return Err(ClientError::Protocol(format!(
            "response to {} while waiting for {id}",
            resp.id
        )));
    }
    Ok(resp.result)
}

/// [`exchange`] with the production per-request limit.
pub fn exchange_default<T: Transport + ?Sized>(
    t: &mut T,
    ids: &mut RequestIds,
    request: Request,
) -> Result<Result<Reply, HelperError>, ClientError> {
    exchange(t, ids, request, REQUEST_HARD_TIMEOUT)
}

/// One end of an in-memory pipe (see [`duplex`]). Dropping it closes the
/// pipe for the other end, like a process exiting.
#[derive(Debug)]
pub struct ChannelTransport {
    tx: Sender<Vec<u8>>,
    rx: Receiver<Vec<u8>>,
    buf: VecDeque<u8>,
}

/// A connected pair of in-memory transports, for running the client and the
/// helper's real request loop in one process (tests).
pub fn duplex() -> (ChannelTransport, ChannelTransport) {
    let (a_tx, b_rx) = channel();
    let (b_tx, a_rx) = channel();
    (
        ChannelTransport {
            tx: a_tx,
            rx: a_rx,
            buf: VecDeque::new(),
        },
        ChannelTransport {
            tx: b_tx,
            rx: b_rx,
            buf: VecDeque::new(),
        },
    )
}

impl Transport for ChannelTransport {
    fn read_exact(
        &mut self,
        buf: &mut [u8],
        timeout: Option<Duration>,
    ) -> Result<(), TransportError> {
        let deadline = timeout.map(|t| Instant::now() + t);
        let mut got = 0;
        while got < buf.len() {
            if let Some(b) = self.buf.pop_front() {
                buf[got] = b;
                got += 1;
                continue;
            }
            let chunk = match deadline {
                None => self.rx.recv().map_err(|_| RecvTimeoutError::Disconnected),
                Some(d) => self
                    .rx
                    .recv_timeout(d.saturating_duration_since(Instant::now())),
            };
            match chunk {
                Ok(c) => self.buf.extend(c),
                Err(RecvTimeoutError::Timeout) => return Err(TransportError::TimedOut),
                Err(RecvTimeoutError::Disconnected) => {
                    return Err(TransportError::Closed { partial: got > 0 });
                }
            }
        }
        Ok(())
    }

    fn write_all(&mut self, buf: &[u8], _: Option<Duration>) -> Result<(), TransportError> {
        self.tx
            .send(buf.to_vec())
            .map_err(|_| TransportError::Closed { partial: false })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::PROTOCOL_VERSION;

    fn serve_one(mut t: ChannelTransport, version: u32, status: HelloStatus) {
        let hello = read_frame(&mut t, None).unwrap();
        assert!(ClientHello::decode(&hello).is_some());
        let reply = ServerHello {
            protocol_version: version,
            status,
            helper_pid: 42,
        };
        write_frame(&mut t, &reply.encode(), None).unwrap();
        if status == HelloStatus::Accepted {
            let body = read_frame(&mut t, None).unwrap();
            let req: RequestFrame = decode(&body).unwrap();
            let resp = ResponseFrame {
                id: req.id,
                result: Ok(Reply::Pong),
            };
            write_frame(&mut t, &encode(&resp).unwrap(), None).unwrap();
        }
    }

    #[test]
    fn hello_and_one_request_over_memory() {
        let (mut c, s) = duplex();
        let h = std::thread::spawn(move || serve_one(s, PROTOCOL_VERSION, HelloStatus::Accepted));
        let nonce = Nonce([1; 32]);
        assert_eq!(
            client_hello(&mut c, &nonce, PROTOCOL_VERSION, Some(42)),
            Ok(42)
        );
        let mut ids = RequestIds::default();
        assert_eq!(
            exchange_default(&mut c, &mut ids, Request::Ping),
            Ok(Ok(Reply::Pong))
        );
        h.join().unwrap();
        // The server end is gone: the next request sees a closed pipe.
        assert_eq!(
            exchange_default(&mut c, &mut ids, Request::Ping),
            Err(ClientError::Closed)
        );
    }

    /// Includes a helper of version 5 (no environment, redirect or
    /// `Requested` replies) and one of version 4 (error replies without
    /// their journal record): the client is told, and sends nothing else.
    #[test]
    fn version_mismatch_is_reported() {
        assert_eq!(PROTOCOL_VERSION, 6);
        for helper in [99, 5, 4] {
            let (mut c, s) = duplex();
            let h = std::thread::spawn(move || serve_one(s, helper, HelloStatus::VersionMismatch));
            assert_eq!(
                client_hello(&mut c, &Nonce([1; 32]), PROTOCOL_VERSION, None),
                Err(HandshakeError::VersionMismatch {
                    helper_version: helper
                })
            );
            h.join().unwrap();
        }
    }

    #[test]
    fn a_silent_helper_times_out() {
        let (mut c, _s) = duplex();
        let mut ids = RequestIds::default();
        assert_eq!(
            exchange(&mut c, &mut ids, Request::Ping, Duration::from_millis(20)),
            Err(ClientError::Hung)
        );
    }
}
