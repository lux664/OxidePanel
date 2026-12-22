//! Length-prefixed framing: a `u32` little-endian body length, then the body.
//!
//! The pipe runs in byte mode with this explicit prefix (rather than in
//! message mode) so the same code runs over [`MemTransport`] in tests (2.4).

use std::collections::VecDeque;
use std::time::Duration;

use crate::{BODY_TIMEOUT, MAX_FRAME_LEN};

/// A transport-level failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransportError {
    /// The peer closed the pipe. `partial` is true if some bytes of the
    /// requested read had already arrived.
    Closed { partial: bool },
    /// The bounded wait expired.
    TimedOut,
    /// The watched peer process exited while we were waiting.
    PeerGone,
    /// Any other Win32 error.
    Os(u32),
}

/// A byte stream with bounded waits.
pub trait Transport {
    /// Fills `buf` completely. `None` waits without a time limit; the wait
    /// still ends on [`TransportError::Closed`] or
    /// [`TransportError::PeerGone`].
    fn read_exact(
        &mut self,
        buf: &mut [u8],
        timeout: Option<Duration>,
    ) -> Result<(), TransportError>;
    /// Writes all of `buf`.
    fn write_all(&mut self, buf: &[u8], timeout: Option<Duration>) -> Result<(), TransportError>;
}

/// A framing failure. Every variant except a clean
/// `Transport(Closed { partial: false })` between frames is session-fatal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameError {
    /// The transport failed between frames.
    Transport(TransportError),
    /// The declared length exceeds [`MAX_FRAME_LEN`].
    TooLarge(u32),
    /// Zero-length frames are never valid.
    Empty,
    /// The peer closed, or stalled past [`BODY_TIMEOUT`], in the middle of a
    /// frame.
    Truncated,
}

impl From<TransportError> for FrameError {
    fn from(e: TransportError) -> Self {
        match e {
            TransportError::Closed { partial: true } => FrameError::Truncated,
            other => FrameError::Transport(other),
        }
    }
}

impl std::fmt::Display for FrameError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FrameError::Transport(e) => write!(f, "transport: {e:?}"),
            FrameError::TooLarge(n) => write!(f, "frame of {n} bytes exceeds {MAX_FRAME_LEN}"),
            FrameError::Empty => f.write_str("empty frame"),
            FrameError::Truncated => f.write_str("truncated frame"),
        }
    }
}

impl std::error::Error for FrameError {}

/// Writes one frame. Refuses empty and oversized bodies without writing.
pub fn write_frame<T: Transport + ?Sized>(
    t: &mut T,
    body: &[u8],
    timeout: Option<Duration>,
) -> Result<(), FrameError> {
    if body.is_empty() {
        return Err(FrameError::Empty);
    }
    if body.len() > MAX_FRAME_LEN {
        return Err(FrameError::TooLarge(
            u32::try_from(body.len()).unwrap_or(u32::MAX),
        ));
    }
    let mut buf = Vec::with_capacity(4 + body.len());
    // Lossless: checked against MAX_FRAME_LEN above.
    buf.extend_from_slice(&(body.len() as u32).to_le_bytes());
    buf.extend_from_slice(body);
    t.write_all(&buf, timeout)?;
    Ok(())
}

/// Reads one frame. `header_timeout` bounds the wait for the next frame to
/// start (`None` = idle wait); the body always gets [`BODY_TIMEOUT`]. The
/// declared length is checked before the body is allocated.
pub fn read_frame<T: Transport + ?Sized>(
    t: &mut T,
    header_timeout: Option<Duration>,
) -> Result<Vec<u8>, FrameError> {
    let mut len = [0u8; 4];
    t.read_exact(&mut len, header_timeout)?;
    let n = u32::from_le_bytes(len);
    if n == 0 {
        return Err(FrameError::Empty);
    }
    if n as usize > MAX_FRAME_LEN {
        return Err(FrameError::TooLarge(n));
    }
    let mut body = vec![0u8; n as usize];
    match t.read_exact(&mut body, Some(BODY_TIMEOUT)) {
        Ok(()) => Ok(body),
        // The header arrived, so a close or a stall now is mid-frame.
        Err(TransportError::Closed { .. }) | Err(TransportError::TimedOut) => {
            Err(FrameError::Truncated)
        }
        Err(e) => Err(e.into()),
    }
}

/// In-memory transport for tests: reads from `input`, appends writes to
/// `output`. Reading past the end of `input` reports a close.
#[derive(Debug, Default)]
pub struct MemTransport {
    pub input: VecDeque<u8>,
    pub output: Vec<u8>,
}

impl MemTransport {
    /// A transport whose peer has sent exactly `bytes` and then closed.
    pub fn with_input(bytes: &[u8]) -> Self {
        Self {
            input: bytes.iter().copied().collect(),
            output: Vec::new(),
        }
    }
}

impl Transport for MemTransport {
    fn read_exact(&mut self, buf: &mut [u8], _: Option<Duration>) -> Result<(), TransportError> {
        if self.input.len() < buf.len() {
            let partial = !self.input.is_empty();
            self.input.clear();
            return Err(TransportError::Closed { partial });
        }
        let n = buf.len();
        for (dst, src) in buf.iter_mut().zip(self.input.drain(..n)) {
            *dst = src;
        }
        Ok(())
    }

    fn write_all(&mut self, buf: &[u8], _: Option<Duration>) -> Result<(), TransportError> {
        self.output.extend_from_slice(buf);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let mut t = MemTransport::default();
        write_frame(&mut t, b"hello", None).unwrap();
        assert_eq!(t.output, [5, 0, 0, 0, b'h', b'e', b'l', b'l', b'o']);
        let mut r = MemTransport::with_input(&t.output);
        assert_eq!(read_frame(&mut r, None).unwrap(), b"hello");
        assert_eq!(
            read_frame(&mut r, None),
            Err(FrameError::Transport(TransportError::Closed {
                partial: false
            }))
        );
    }

    #[test]
    fn largest_frame_accepted() {
        let body = vec![7u8; MAX_FRAME_LEN];
        let mut t = MemTransport::default();
        write_frame(&mut t, &body, None).unwrap();
        let mut r = MemTransport::with_input(&t.output);
        assert_eq!(read_frame(&mut r, None).unwrap().len(), MAX_FRAME_LEN);
    }

    #[test]
    fn oversize_rejected_without_reading_body() {
        let mut bytes = (MAX_FRAME_LEN as u32 + 1).to_le_bytes().to_vec();
        bytes.extend_from_slice(&[0; 16]);
        let mut r = MemTransport::with_input(&bytes);
        assert_eq!(
            read_frame(&mut r, None),
            Err(FrameError::TooLarge(MAX_FRAME_LEN as u32 + 1))
        );
        // The body was never consumed.
        assert_eq!(r.input.len(), 16);
        let mut r = MemTransport::with_input(&u32::MAX.to_le_bytes());
        assert_eq!(
            read_frame(&mut r, None),
            Err(FrameError::TooLarge(u32::MAX))
        );
        // The sending side refuses too.
        let big = vec![0u8; MAX_FRAME_LEN + 1];
        let mut w = MemTransport::default();
        assert_eq!(
            write_frame(&mut w, &big, None),
            Err(FrameError::TooLarge(MAX_FRAME_LEN as u32 + 1))
        );
        assert!(w.output.is_empty());
    }

    #[test]
    fn zero_length_rejected_both_ways() {
        let mut r = MemTransport::with_input(&0u32.to_le_bytes());
        assert_eq!(read_frame(&mut r, None), Err(FrameError::Empty));
        assert_eq!(
            write_frame(&mut MemTransport::default(), &[], None),
            Err(FrameError::Empty)
        );
    }

    #[test]
    fn truncated_header_and_body_detected() {
        let mut r = MemTransport::with_input(&[5, 0]);
        assert_eq!(read_frame(&mut r, None), Err(FrameError::Truncated));
        let mut bytes = 100u32.to_le_bytes().to_vec();
        bytes.extend_from_slice(&[1; 10]);
        let mut r = MemTransport::with_input(&bytes);
        assert_eq!(read_frame(&mut r, None), Err(FrameError::Truncated));
    }

    /// A transport whose body read stalls: the body timeout is a truncation.
    #[test]
    fn stalled_body_is_truncation() {
        struct Stall(bool);
        impl Transport for Stall {
            fn read_exact(
                &mut self,
                buf: &mut [u8],
                timeout: Option<Duration>,
            ) -> Result<(), TransportError> {
                if !self.0 {
                    self.0 = true;
                    buf.copy_from_slice(&8u32.to_le_bytes());
                    return Ok(());
                }
                assert_eq!(timeout, Some(BODY_TIMEOUT));
                Err(TransportError::TimedOut)
            }
            fn write_all(&mut self, _: &[u8], _: Option<Duration>) -> Result<(), TransportError> {
                Ok(())
            }
        }
        assert_eq!(
            read_frame(&mut Stall(false), None),
            Err(FrameError::Truncated)
        );
    }
}
