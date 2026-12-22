//! The keep-or-revert guard shared by the real and fake display backends.
//!
//! [`Guarded`] wraps a [`RawDisplays`] (just "read the layout" and "apply a
//! plan") and adds the safety rule: an applied change is reverted unless it
//! is confirmed within a window. With a watchdog thread (the real backend)
//! the revert happens even if the UI is gone; in manual mode (the fake) a
//! test calls [`Guarded::expire`] to play the timeout.

use super::{
    ApplyOutcome, DisplayChange, DisplayError, DisplayId, DisplayLayout, DisplayPlan, DisplayRead,
    DisplayWrite, Mode, PendingRevert, plan_change, validate_plan,
};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// The minimal backend: what the guard needs from the OS (or the fake).
pub trait RawDisplays: Send + Sync + 'static {
    fn layout(&self) -> Result<DisplayLayout, DisplayError>;
    fn modes(&self, id: &DisplayId) -> Result<Vec<Mode>, DisplayError>;
    /// Applies a finished plan to every display it names.
    fn apply_plan(&self, plan: &DisplayPlan) -> Result<(), DisplayError>;
    fn supports_scale(&self) -> bool;
    fn supports_hdr(&self) -> bool;
    fn set_scale(&self, id: &DisplayId, percent: u32) -> Result<(), DisplayError>;
    fn set_hdr(&self, id: &DisplayId, on: bool) -> Result<(), DisplayError>;
}

/// Names one pending change.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct RevertToken(u64);

/// Where a change stands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RevertStatus {
    /// Applied; will revert when `remaining` runs out.
    Pending {
        remaining: Duration,
    },
    Kept,
    Reverting,
    Reverted,
    RevertFailed(String),
    /// Not a token this guard knows (or an older one).
    Unknown,
}

struct Armed {
    token: u64,
    before: DisplayPlan,
    after: DisplayPlan,
    deadline: Instant,
}

#[derive(Default)]
struct State {
    next: u64,
    armed: Option<Armed>,
    last: Option<(u64, RevertStatus)>,
}

struct Inner {
    state: Mutex<State>,
    cv: Condvar,
}

impl Inner {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// A [`RawDisplays`] with keep-or-revert.
pub struct Guarded<R: RawDisplays> {
    raw: Arc<R>,
    inner: Arc<Inner>,
    watchdog: AtomicBool,
}

impl<R: RawDisplays> Guarded<R> {
    /// Reverts by itself on a background thread when the window ends.
    pub fn with_watchdog(raw: R) -> Guarded<R> {
        Guarded::new(raw, true)
    }

    /// Reverts only when [`Guarded::expire`] is called (tests).
    pub fn manual(raw: R) -> Guarded<R> {
        Guarded::new(raw, false)
    }

    fn new(raw: R, watchdog: bool) -> Guarded<R> {
        Guarded {
            raw: Arc::new(raw),
            inner: Arc::new(Inner {
                state: Mutex::new(State::default()),
                cv: Condvar::new(),
            }),
            watchdog: AtomicBool::new(watchdog),
        }
    }

    pub fn raw(&self) -> &R {
        &self.raw
    }

    /// Plays the end of the window: reverts the pending change now.
    pub fn expire(&self) {
        let token = self.inner.lock().armed.as_ref().map(|a| a.token);
        if let Some(t) = token {
            Self::revert_token(&self.inner, &self.raw, t);
        }
    }

    fn revert_token(inner: &Inner, raw: &R, token: u64) -> bool {
        let before = {
            let mut g = inner.lock();
            match g.armed.take_if(|a| a.token == token) {
                Some(a) => {
                    g.last = Some((token, RevertStatus::Reverting));
                    a.before
                }
                None => return false,
            }
        };
        let status = match raw.apply_plan(&before) {
            Ok(()) => RevertStatus::Reverted,
            Err(e) => RevertStatus::RevertFailed(e.to_string()),
        };
        inner.lock().last = Some((token, status));
        inner.cv.notify_all();
        true
    }

    fn spawn_watchdog(&self, token: u64) {
        let (inner, raw) = (self.inner.clone(), self.raw.clone());
        let spawned = std::thread::Builder::new()
            .name("display-revert".into())
            .spawn(move || {
                let mut g = inner.lock();
                loop {
                    let Some(a) = g.armed.as_ref().filter(|a| a.token == token) else {
                        return;
                    };
                    let now = Instant::now();
                    if now >= a.deadline {
                        break;
                    }
                    let wait = a.deadline - now;
                    g = inner
                        .cv
                        .wait_timeout(g, wait)
                        .unwrap_or_else(|e| e.into_inner())
                        .0;
                }
                drop(g);
                Self::revert_token(&inner, &raw, token);
            });
        if spawned.is_err() {
            // No thread, no safety net: undo at once rather than leave an
            // unguarded change.
            Self::revert_token(&self.inner, &self.raw, token);
        }
    }
}

impl<R: RawDisplays> DisplayRead for Guarded<R> {
    fn layout(&self) -> Result<DisplayLayout, DisplayError> {
        self.raw.layout()
    }

    fn modes(&self, id: &DisplayId) -> Result<Vec<Mode>, DisplayError> {
        self.raw.modes(id)
    }
}

impl<R: RawDisplays> DisplayWrite for Guarded<R> {
    fn apply(
        &self,
        change: &DisplayChange,
        window: Duration,
    ) -> Result<PendingRevert, DisplayError> {
        let mut g = self.inner.lock();
        if g.armed.is_some() || matches!(g.last, Some((_, RevertStatus::Reverting))) {
            return Err(DisplayError::Busy);
        }
        let before = self.raw.layout()?.plan();
        let target = plan_change(&before, change)?;
        self.raw.apply_plan(&target)?;
        g.next += 1;
        let token = g.next;
        g.armed = Some(Armed {
            token,
            before: before.clone(),
            after: target.clone(),
            deadline: Instant::now() + window,
        });
        g.last = None;
        drop(g);
        if self.watchdog.load(Ordering::Relaxed) {
            self.spawn_watchdog(token);
        }
        Ok(PendingRevert {
            token: RevertToken(token),
            window,
            before,
            after: target,
        })
    }

    fn confirm(&self, token: RevertToken) -> Result<ApplyOutcome, DisplayError> {
        let armed = {
            let mut g = self.inner.lock();
            let Some(a) = g.armed.take_if(|a| a.token == token.0) else {
                return Err(DisplayError::Expired);
            };
            g.last = Some((token.0, RevertStatus::Kept));
            a
        };
        self.inner.cv.notify_all();
        // What Windows really ended with (it may adjust a request).
        let after = self.raw.layout().map(|l| l.plan()).unwrap_or(armed.after);
        Ok(ApplyOutcome {
            before: armed.before,
            after,
        })
    }

    fn revert(&self, token: RevertToken) -> Result<(), DisplayError> {
        if !Self::revert_token(&self.inner, &self.raw, token.0) {
            return Err(DisplayError::Expired);
        }
        match self.status(token) {
            RevertStatus::RevertFailed(m) => Err(DisplayError::Invalid(m)),
            _ => Ok(()),
        }
    }

    fn status(&self, token: RevertToken) -> RevertStatus {
        let g = self.inner.lock();
        if let Some(a) = g.armed.as_ref().filter(|a| a.token == token.0) {
            return RevertStatus::Pending {
                remaining: a.deadline.saturating_duration_since(Instant::now()),
            };
        }
        match &g.last {
            Some((t, s)) if *t == token.0 => s.clone(),
            _ => RevertStatus::Unknown,
        }
    }

    fn restore(&self, target: &DisplayPlan) -> Result<(), DisplayError> {
        let g = self.inner.lock();
        if g.armed.is_some() {
            return Err(DisplayError::Busy);
        }
        let layout = self.raw.layout()?;
        for e in &target.entries {
            if layout.get(&e.id).is_none() {
                return Err(DisplayError::Gone(e.id.clone()));
            }
        }
        validate_plan(target)?;
        self.raw.apply_plan(target)?;
        drop(g);
        Ok(())
    }

    fn supports_scale(&self) -> bool {
        self.raw.supports_scale()
    }

    fn supports_hdr(&self) -> bool {
        self.raw.supports_hdr()
    }

    fn set_scale(&self, id: &DisplayId, percent: u32) -> Result<(), DisplayError> {
        if !self.raw.supports_scale() {
            return Err(DisplayError::Unsupported("changing the scale"));
        }
        self.raw.set_scale(id, percent)
    }

    fn set_hdr(&self, id: &DisplayId, on: bool) -> Result<(), DisplayError> {
        if !self.raw.supports_hdr() {
            return Err(DisplayError::Unsupported("turning HDR on or off"));
        }
        self.raw.set_hdr(id, on)
    }
}
