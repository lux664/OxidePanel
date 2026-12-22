//! Optional waits on the request thread: the read-back retry and the DHCP
//! lease wait.
//!
//! They share one budget per request ([`OPTIONAL_WAIT_BUDGET`], started by
//! the handler for every request), and they stop at once when the UI
//! process has exited ([`UiWatch`]: one flag per server instance, bound to
//! the thread that serves its requests and set by the server's watcher). A
//! wait that is cut short only skips confirmation: the write itself has
//! already been made or not, and the record is finished as unknown when its
//! outcome is not confirmed. So a request can delay the helper's exit by one
//! Windows call at most, never by a wait.
//!
//! Worst case per request: [`OPTIONAL_WAIT_BUDGET`] (4 s) of these waits,
//! plus a service start or stop wait of up to `op_proto::HELPER_OS_WAIT`
//! (30 s, its own bound; also cut short when the UI exits), plus the
//! Windows calls (a few WMI calls for an IPv4 change). The UI's
//! `REQUEST_HARD_TIMEOUT` (45 s) stays above that.

use std::cell::{Cell, RefCell};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// The optional waits one request may spend in total.
pub const OPTIONAL_WAIT_BUDGET: Duration = op_proto::HELPER_CONFIRM_WAIT;

/// Longest single sleep, so a UI exit is noticed quickly.
const SLICE: Duration = Duration::from_millis(50);

thread_local! {
    static DEADLINE: Cell<Option<Instant>> = const { Cell::new(None) };
    /// The flag of the server instance this thread serves, if any.
    static UI_GONE: RefCell<Option<Arc<AtomicBool>>> = const { RefCell::new(None) };
}

/// One server instance's "the UI has exited" flag, fresh for each instance
/// and bound to the thread that serves its requests while this guard lives
/// (the previous binding comes back on drop). Nothing is process-wide, so a
/// UI that exited in one server instance never affects another.
pub struct UiWatch {
    flag: Arc<AtomicBool>,
    prev: Option<Arc<AtomicBool>>,
}

impl UiWatch {
    /// A new, unset flag, bound to this thread.
    pub fn bind() -> Self {
        let flag = Arc::new(AtomicBool::new(false));
        let prev = UI_GONE.with(|g| g.replace(Some(Arc::clone(&flag))));
        Self { flag, prev }
    }

    /// A setter for the watcher thread: call it once the UI has exited.
    pub fn marker(&self) -> impl FnOnce() + Send + 'static {
        let flag = Arc::clone(&self.flag);
        move || flag.store(true, Ordering::SeqCst)
    }
}

impl Drop for UiWatch {
    fn drop(&mut self) {
        let prev = self.prev.take();
        UI_GONE.with(|g| *g.borrow_mut() = prev);
    }
}

fn bound_flag() -> Option<Arc<AtomicBool>> {
    UI_GONE.with(|g| g.borrow().clone())
}

/// True once the UI of the server this thread serves has exited.
pub fn ui_gone() -> bool {
    gone_here() || bound_flag().is_some_and(|f| f.load(Ordering::SeqCst))
}

#[cfg(test)]
thread_local! {
    static GONE_HERE: Cell<bool> = const { Cell::new(false) };
}

/// Tests: the UI counts as gone for requests on this thread only.
#[cfg(test)]
pub fn set_ui_gone_on_this_thread(gone: bool) {
    GONE_HERE.with(|g| g.set(gone));
}

#[cfg(test)]
fn gone_here() -> bool {
    GONE_HERE.with(Cell::get)
}

#[cfg(not(test))]
fn gone_here() -> bool {
    false
}

/// Starts this thread's budget for one request.
pub fn start_request() {
    DEADLINE.with(|d| d.set(Some(Instant::now() + OPTIONAL_WAIT_BUDGET)));
}

/// Sleeps up to `d` within the request's budget. False, without sleeping
/// further, once the budget is spent or the UI is gone: the caller stops
/// waiting. With no budget started (tests), only `d` limits it.
pub fn pause(d: Duration) -> bool {
    !gone_here() && pause_with(bound_flag().as_deref(), DEADLINE.with(Cell::get), d)
}

fn pause_with(gone: Option<&AtomicBool>, deadline: Option<Instant>, d: Duration) -> bool {
    let end = match deadline {
        Some(dl) => (Instant::now() + d).min(dl),
        None => Instant::now() + d,
    };
    loop {
        if gone.is_some_and(|g| g.load(Ordering::SeqCst)) {
            return false;
        }
        let now = Instant::now();
        if now >= end {
            break;
        }
        std::thread::sleep((end - now).min(SLICE));
    }
    deadline.is_none_or(|dl| Instant::now() < dl)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn a_pause_ends_when_the_ui_goes() {
        let gone = Arc::new(AtomicBool::new(false));
        let g = Arc::clone(&gone);
        let t = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(30));
            g.store(true, Ordering::SeqCst);
        });
        let start = Instant::now();
        assert!(!pause_with(Some(&gone), None, Duration::from_secs(10)));
        assert!(start.elapsed() < Duration::from_secs(2));
        t.join().unwrap();
        // Already gone: no sleep at all.
        let start = Instant::now();
        assert!(!pause_with(Some(&gone), None, Duration::from_secs(10)));
        assert!(start.elapsed() < Duration::from_millis(200));
    }

    #[test]
    fn pauses_share_the_request_budget() {
        let gone = AtomicBool::new(false);
        let deadline = Some(Instant::now() + Duration::from_millis(60));
        let start = Instant::now();
        assert!(pause_with(Some(&gone), deadline, Duration::from_millis(20)));
        // Asks for 10 s, gets the rest of the budget, then says stop.
        assert!(!pause_with(Some(&gone), deadline, Duration::from_secs(10)));
        assert!(start.elapsed() < Duration::from_secs(2));
        assert!(!pause_with(Some(&gone), deadline, Duration::from_millis(1)));
    }

    /// R3: each server instance has its own flag; one whose UI exited does
    /// not leave the next one, on this or another thread, marked gone.
    #[test]
    fn a_gone_ui_does_not_outlive_its_server_instance() {
        assert!(!ui_gone());
        {
            let first = UiWatch::bind();
            assert!(!ui_gone());
            first.marker()();
            assert!(ui_gone());
            assert!(!pause(Duration::from_secs(10)));
            let other = std::thread::spawn(|| {
                let _w = UiWatch::bind();
                ui_gone()
            });
            assert!(!other.join().unwrap(), "another instance is not gone");
            {
                let _second = UiWatch::bind();
                assert!(!ui_gone(), "a new instance starts fresh");
            }
            assert!(ui_gone(), "the outer binding comes back");
        }
        assert!(!ui_gone());
    }

    #[test]
    fn without_a_budget_only_the_pause_limits() {
        assert!(pause_with(None, None, Duration::ZERO));
    }
}
