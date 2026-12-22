//! One end of the helper pipe, with overlapped I/O so every wait is bounded
//! and can also end when a watched peer process exits (2.4).

use std::time::{Duration, Instant};

use windows::Win32::Foundation::{
    ERROR_BROKEN_PIPE, ERROR_FILE_NOT_FOUND, ERROR_IO_PENDING, ERROR_NO_DATA, ERROR_PIPE_BUSY,
    ERROR_PIPE_CONNECTED, ERROR_PIPE_NOT_CONNECTED, GENERIC_READ, HANDLE, WAIT_OBJECT_0,
    WAIT_TIMEOUT,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_OVERLAPPED, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_NONE, FILE_WRITE_DATA,
    OPEN_EXISTING, ReadFile, SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT, WriteFile,
};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, GetNamedPipeClientProcessId, GetNamedPipeClientSessionId,
    GetNamedPipeServerProcessId, GetNamedPipeServerSessionId, WaitNamedPipeW,
};
use windows::Win32::System::Threading::{CreateEventW, WaitForMultipleObjects};
use windows::core::PCWSTR;

use super::{Owned, last_error, wide, win32_code};
use crate::frame::{Transport, TransportError};

/// Opens the pipe as a client the way the UI must (2.5): read plus
/// `FILE_WRITE_DATA` only (never `FILE_APPEND_DATA`, which on a pipe is the
/// right to create an instance), non-inheritable, overlapped, and with
/// `SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION` so the helper can read
/// our identity but not act as us. Retries `ERROR_FILE_NOT_FOUND` every
/// 20 ms and waits out `ERROR_PIPE_BUSY`, all within `timeout`.
pub fn open_client(name: &str, timeout: Duration) -> Result<Owned, u32> {
    open_with_flags(
        name,
        FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
        timeout,
    )
}

/// Like [`open_client`] with caller-chosen flags. Only tests use other
/// flags (a client without SQOS must be refused by the helper).
pub fn open_with_flags(
    name: &str,
    flags: FILE_FLAGS_AND_ATTRIBUTES,
    timeout: Duration,
) -> Result<Owned, u32> {
    let w = wide(name);
    let deadline = Instant::now() + timeout;
    loop {
        // SAFETY: `w` is NUL-terminated and outlives the call; no security
        // attributes means a non-inheritable handle.
        let r = unsafe {
            CreateFileW(
                PCWSTR(w.as_ptr()),
                GENERIC_READ.0 | FILE_WRITE_DATA.0,
                FILE_SHARE_NONE,
                None,
                OPEN_EXISTING,
                flags,
                None,
            )
        };
        match r {
            Ok(h) => return Ok(Owned(h)),
            Err(e) => {
                let code = win32_code(&e);
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return Err(code);
                }
                if code == ERROR_FILE_NOT_FOUND.0 {
                    std::thread::sleep(Duration::from_millis(20).min(left));
                } else if code == ERROR_PIPE_BUSY.0 {
                    // SAFETY: as above.
                    unsafe {
                        let _ = WaitNamedPipeW(
                            PCWSTR(w.as_ptr()),
                            u32::try_from(left.as_millis()).unwrap_or(u32::MAX - 1),
                        );
                    }
                } else {
                    return Err(code);
                }
            }
        }
    }
}

/// One pipe end: the handle, an event for overlapped I/O, and an optional
/// peer process handle whose exit ends any wait with
/// [`TransportError::PeerGone`].
pub struct Pipe {
    h: Owned,
    ev: Owned,
    watch: Option<HANDLE>,
}

// SAFETY: the pipe and event handles are owned kernel handles, usable from
// any thread; `watch` is a kernel handle the creator keeps alive. A `Pipe`
// is used by one thread at a time (`&mut self` for all I/O).
unsafe impl Send for Pipe {}

impl Pipe {
    /// `watch` must stay valid for the life of the pipe; the caller keeps
    /// the owning handle.
    pub fn new(h: Owned, watch: Option<HANDLE>) -> Result<Self, u32> {
        // SAFETY: a manual-reset, initially unsignalled, unnamed event.
        let ev = unsafe { CreateEventW(None, true, false, PCWSTR::null()) }
            .map_err(|e| win32_code(&e))?;
        Ok(Self {
            h,
            ev: Owned(ev),
            watch,
        })
    }

    pub fn handle(&self) -> HANDLE {
        self.h.0
    }

    /// Server side: waits for the client, the watched process, or the
    /// timeout.
    pub fn accept(&mut self, timeout: Duration) -> Result<(), TransportError> {
        let mut ov = OVERLAPPED {
            hEvent: self.ev.0,
            ..Default::default()
        };
        // SAFETY: `ov` lives until `finish` has waited for or cancelled the
        // operation.
        match unsafe { ConnectNamedPipe(self.h.0, Some(&mut ov)) } {
            Ok(()) => Ok(()),
            Err(e) if win32_code(&e) == ERROR_PIPE_CONNECTED.0 => Ok(()),
            Err(e) if win32_code(&e) == ERROR_IO_PENDING.0 => {
                self.finish(&mut ov, Some(timeout)).map(|_| ())
            }
            Err(e) => Err(TransportError::Os(win32_code(&e))),
        }
    }

    /// Waits for the pending operation on `ov`; on timeout or peer exit it
    /// cancels the operation and waits for the cancellation, because `ov`
    /// and the I/O buffer live on the caller's stack.
    fn finish(
        &self,
        ov: &mut OVERLAPPED,
        timeout: Option<Duration>,
    ) -> Result<u32, TransportError> {
        let ms = timeout.map_or(u32::MAX, |d| {
            u32::try_from(d.as_millis())
                .unwrap_or(u32::MAX - 1)
                .min(u32::MAX - 1)
        });
        let mut hs = vec![self.ev.0];
        if let Some(w) = self.watch {
            hs.push(w);
        }
        // SAFETY: every handle in `hs` is valid for the duration of the wait.
        let r = unsafe { WaitForMultipleObjects(&hs, false, ms) };
        let outcome = if r == WAIT_OBJECT_0 {
            None
        } else if r.0 == WAIT_OBJECT_0.0 + 1 {
            Some(TransportError::PeerGone)
        } else if r == WAIT_TIMEOUT {
            Some(TransportError::TimedOut)
        } else {
            Some(TransportError::Os(last_error()))
        };
        let mut n = 0u32;
        // SAFETY: `ov` is the OVERLAPPED of the operation started on this
        // handle; waiting (bWait = TRUE) after the cancel guarantees the
        // kernel no longer touches it when we return.
        unsafe {
            if let Some(err) = outcome {
                let _ = CancelIoEx(self.h.0, Some(ov));
                let _ = GetOverlappedResult(self.h.0, ov, &mut n, true);
                return Err(err);
            }
            match GetOverlappedResult(self.h.0, ov, &mut n, false) {
                Ok(()) => Ok(n),
                Err(e) => Err(map_io_error(win32_code(&e), false)),
            }
        }
    }

    /// PID of the process that created this pipe instance.
    pub fn server_pid(&self) -> Option<u32> {
        let mut p = 0;
        // SAFETY: valid pipe handle and out pointer.
        unsafe { GetNamedPipeServerProcessId(self.h.0, &mut p) }.ok()?;
        Some(p)
    }

    pub fn server_session(&self) -> Option<u32> {
        let mut p = 0;
        // SAFETY: valid pipe handle and out pointer.
        unsafe { GetNamedPipeServerSessionId(self.h.0, &mut p) }.ok()?;
        Some(p)
    }

    /// PID of the connected client, as the kernel reports it.
    pub fn client_pid(&self) -> Option<u32> {
        let mut p = 0;
        // SAFETY: valid pipe handle and out pointer.
        unsafe { GetNamedPipeClientProcessId(self.h.0, &mut p) }.ok()?;
        Some(p)
    }

    pub fn client_session(&self) -> Option<u32> {
        let mut p = 0;
        // SAFETY: valid pipe handle and out pointer.
        unsafe { GetNamedPipeClientSessionId(self.h.0, &mut p) }.ok()?;
        Some(p)
    }
}

fn map_io_error(code: u32, partial: bool) -> TransportError {
    if code == ERROR_BROKEN_PIPE.0 || code == ERROR_PIPE_NOT_CONNECTED.0 || code == ERROR_NO_DATA.0
    {
        TransportError::Closed { partial }
    } else {
        TransportError::Os(code)
    }
}

impl Transport for Pipe {
    fn read_exact(
        &mut self,
        buf: &mut [u8],
        timeout: Option<Duration>,
    ) -> Result<(), TransportError> {
        let deadline = timeout.map(|t| Instant::now() + t);
        let mut got = 0;
        while got < buf.len() {
            let left = deadline.map(|d| d.saturating_duration_since(Instant::now()));
            if left.is_some_and(|l| l.is_zero()) {
                return Err(TransportError::TimedOut);
            }
            let mut ov = OVERLAPPED {
                hEvent: self.ev.0,
                ..Default::default()
            };
            // SAFETY: the buffer slice and `ov` outlive the operation:
            // `finish` waits for completion or cancellation.
            let r = unsafe { ReadFile(self.h.0, Some(&mut buf[got..]), None, Some(&mut ov)) };
            let n = match r {
                Ok(()) => self.finish(&mut ov, Some(Duration::ZERO)),
                Err(e) if win32_code(&e) == ERROR_IO_PENDING.0 => self.finish(&mut ov, left),
                Err(e) => Err(map_io_error(win32_code(&e), got > 0)),
            };
            match n {
                Ok(0) => return Err(TransportError::Closed { partial: got > 0 }),
                Ok(n) => got += n as usize,
                Err(TransportError::Closed { .. }) => {
                    return Err(TransportError::Closed { partial: got > 0 });
                }
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    fn write_all(&mut self, buf: &[u8], timeout: Option<Duration>) -> Result<(), TransportError> {
        let mut done = 0;
        while done < buf.len() {
            let mut ov = OVERLAPPED {
                hEvent: self.ev.0,
                ..Default::default()
            };
            // SAFETY: as in `read_exact`.
            let r = unsafe { WriteFile(self.h.0, Some(&buf[done..]), None, Some(&mut ov)) };
            let n = match r {
                Ok(()) => self.finish(&mut ov, Some(Duration::ZERO)),
                Err(e) if win32_code(&e) == ERROR_IO_PENDING.0 => self.finish(&mut ov, timeout),
                Err(e) => Err(map_io_error(win32_code(&e), false)),
            }?;
            if n == 0 {
                return Err(TransportError::Closed { partial: done > 0 });
            }
            done += n as usize;
        }
        Ok(())
    }
}
