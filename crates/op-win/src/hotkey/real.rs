//! `RegisterHotKey` on a thread of its own.
//!
//! `WM_HOTKEY` is posted to the thread that registered the hotkey, so one
//! dedicated thread registers, unregisters and receives. It sits blocked in
//! `GetMessageW` (no timers, no polling) and wakes only for a key press or a
//! request. Requests travel over a channel and a posted thread message wakes
//! the thread; the caller waits for the answer, so a conflict is reported to
//! the caller that asked.
//!
//! **Never constructed by tests or by a development session:** registering a
//! hotkey is live system state. Tests use [`super::FakeHotkeys`].

use super::{HotkeyError, Hotkeys, OnPress, Shortcut};
use crate::Error;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::JoinHandle;
use std::time::Duration;
use windows::Win32::Foundation::{ERROR_HOTKEY_ALREADY_REGISTERED, LPARAM, WPARAM};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    HOT_KEY_MODIFIERS, MOD_NOREPEAT, RegisterHotKey, UnregisterHotKey,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetMessageW, MSG, PM_NOREMOVE, PeekMessageW, PostThreadMessageW, WM_APP, WM_HOTKEY, WM_QUIT,
};
use windows::core::HRESULT;

/// Posted to the hotkey thread: "a request is waiting in the channel".
const WM_REQUEST: u32 = WM_APP + 1;

/// How long a caller waits for the hotkey thread before giving up.
const REPLY_TIMEOUT: Duration = Duration::from_secs(3);

struct Request {
    shortcut: Option<Shortcut>,
    /// Set by the caller when it gave up waiting: the thread then skips the
    /// request instead of applying it late (the app would show "failed" while
    /// Windows holds the shortcut).
    abandoned: Arc<AtomicBool>,
    reply: mpsc::SyncSender<Result<(), HotkeyError>>,
}

/// The real hotkey: one thread, at most one registered combination.
pub struct SystemHotkeys {
    thread_id: u32,
    requests: Mutex<mpsc::Sender<Request>>,
    join: Mutex<Option<JoinHandle<()>>>,
}

impl SystemHotkeys {
    /// Starts the hotkey thread. Nothing is registered until [`Hotkeys::set`].
    /// `on_press` runs on that thread each time the shortcut is pressed.
    pub fn start(on_press: OnPress) -> Result<SystemHotkeys, Error> {
        let (req_tx, req_rx) = mpsc::channel::<Request>();
        let (ready_tx, ready_rx) = mpsc::sync_channel::<u32>(1);
        let join = std::thread::Builder::new()
            .name("OxidePanel hotkey".into())
            .spawn(move || run(on_press, req_rx, ready_tx))
            .map_err(|e| Error::new("start the hotkey thread", e.to_string()))?;
        let thread_id = ready_rx
            .recv_timeout(REPLY_TIMEOUT)
            .map_err(|e| Error::new("start the hotkey thread", e.to_string()))?;
        Ok(SystemHotkeys {
            thread_id,
            requests: Mutex::new(req_tx),
            join: Mutex::new(Some(join)),
        })
    }

    fn wake(&self, msg: u32) -> bool {
        // SAFETY: plain message post to a thread id; a dead thread makes the
        // call fail, which the caller reports.
        unsafe { PostThreadMessageW(self.thread_id, msg, WPARAM(0), LPARAM(0)) }.is_ok()
    }
}

impl Hotkeys for SystemHotkeys {
    fn set(&self, shortcut: Option<Shortcut>) -> Result<(), HotkeyError> {
        if let Some(s) = shortcut {
            // Defence in depth: values come from `Shortcut::new`, which has
            // already applied the rules.
            Shortcut::new(s.modifiers(), s.key()).map_err(HotkeyError::Invalid)?;
        }
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        let abandoned = Arc::new(AtomicBool::new(false));
        {
            let tx = self.requests.lock().unwrap_or_else(|e| e.into_inner());
            tx.send(Request {
                shortcut,
                abandoned: abandoned.clone(),
                reply: reply_tx,
            })
            .map_err(|_| HotkeyError::Failed("the hotkey thread has stopped".into()))?;
        }
        if !self.wake(WM_REQUEST) {
            return Err(HotkeyError::Failed("the hotkey thread has stopped".into()));
        }
        match reply_rx.recv_timeout(REPLY_TIMEOUT) {
            Ok(result) => result,
            Err(_) => {
                abandoned.store(true, Ordering::Release);
                Err(HotkeyError::Failed(
                    "the hotkey thread did not answer".into(),
                ))
            }
        }
    }
}

impl Drop for SystemHotkeys {
    fn drop(&mut self) {
        // The thread unregisters its hotkey on the way out.
        self.wake(WM_QUIT);
        if let Some(j) = self.join.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = j.join();
        }
    }
}

fn run(on_press: OnPress, requests: mpsc::Receiver<Request>, ready: mpsc::SyncSender<u32>) {
    // Create this thread's message queue before announcing the thread id, so
    // an early `PostThreadMessageW` is not lost.
    let mut msg = MSG::default();
    // SAFETY: `msg` is valid writable storage; PM_NOREMOVE leaves the queue
    // alone and only forces its creation.
    let _ = unsafe { PeekMessageW(&mut msg, None, WM_APP, WM_APP, PM_NOREMOVE) };
    // SAFETY: no arguments; returns this thread's id.
    let id = unsafe { GetCurrentThreadId() };
    if ready.send(id).is_err() {
        return;
    }
    let mut registered: Option<(i32, Shortcut)> = None;
    loop {
        // SAFETY: `msg` is valid storage; a null hwnd takes thread messages.
        let r = unsafe { GetMessageW(&mut msg, None, 0, 0) };
        if r.0 <= 0 {
            break; // WM_QUIT, or an error
        }
        match msg.message {
            WM_HOTKEY => {
                if registered.is_some_and(|(id, _)| id as usize == msg.wParam.0) {
                    on_press();
                }
            }
            WM_REQUEST => {
                while let Ok(req) = requests.try_recv() {
                    if req.abandoned.load(Ordering::Acquire) {
                        continue;
                    }
                    let result = apply(&mut registered, req.shortcut);
                    let _ = req.reply.send(result);
                }
            }
            _ => {}
        }
    }
    if let Some((id, _)) = registered {
        // SAFETY: unregisters this thread's own hotkey.
        let _ = unsafe { UnregisterHotKey(None, id) };
    }
}

/// Replaces the registration: the new combination is registered under the
/// other id first, then the old one released, so a failure changes nothing.
fn apply(
    registered: &mut Option<(i32, Shortcut)>,
    wanted: Option<Shortcut>,
) -> Result<(), HotkeyError> {
    match (wanted, *registered) {
        (None, None) => Ok(()),
        (None, Some((id, _))) => {
            // SAFETY: unregisters this thread's own hotkey.
            unsafe { UnregisterHotKey(None, id) }.map_err(|e| HotkeyError::Failed(e.message()))?;
            *registered = None;
            Ok(())
        }
        (Some(s), Some((_, current))) if s == current => Ok(()),
        (Some(s), old) => {
            let id = match old {
                Some((1, _)) => 2,
                _ => 1,
            };
            // SAFETY: registers on this thread with a null window, so
            // WM_HOTKEY comes to this thread's queue.
            let result = unsafe {
                RegisterHotKey(
                    None,
                    id,
                    HOT_KEY_MODIFIERS(s.win32_modifiers()) | MOD_NOREPEAT,
                    s.vk(),
                )
            };
            if let Err(e) = result {
                return Err(
                    if e.code() == HRESULT::from_win32(ERROR_HOTKEY_ALREADY_REGISTERED.0) {
                        HotkeyError::InUse
                    } else {
                        HotkeyError::Failed(e.message())
                    },
                );
            }
            if let Some((old_id, _)) = old {
                // SAFETY: releases this thread's previous hotkey.
                let _ = unsafe { UnregisterHotKey(None, old_id) };
            }
            *registered = Some((id, s));
            Ok(())
        }
    }
}
