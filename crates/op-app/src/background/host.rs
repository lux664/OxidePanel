//! The real window host (GPUI) and the real OS backends. Nothing here is
//! exercised by a test: tests use the fakes in `testing.rs`.

use super::{Backends, WindowHost};
use crate::Placement;
use crate::shell::{self, Start};
use gpui::{
    AnyWindowHandle, App, AppContext, Context, Entity, GraphicalEnvironment, Window,
    WindowingRequest,
};
use op_core::PageId;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

/// After the window loses the foreground, a tray click within this long
/// still counts as "it was in front": the click itself is what took the
/// foreground away.
const TRAY_GRACE: Duration = Duration::from_millis(400);

/// Where the window was when it was hidden.
#[derive(Default)]
struct Saved {
    placement: Option<Placement>,
    page: Option<PageId>,
}

/// Follows the window's activation (an entity, because GPUI observers belong
/// to one).
struct ActivityProbe;

/// The real window host. Clones share state (the reveal task holds one).
#[derive(Clone, Default)]
pub struct GpuiHost(Rc<Inner>);

#[derive(Default)]
struct Inner {
    saved: RefCell<Saved>,
    deactivated: Cell<Option<Instant>>,
    probe: RefCell<Option<Entity<ActivityProbe>>>,
    /// A window is being opened after switching GPUI back to windowed mode.
    revealing: Cell<bool>,
}

impl GpuiHost {
    pub fn new() -> GpuiHost {
        GpuiHost::default()
    }

    /// Hooks a freshly opened main window: the close button asks background
    /// mode first, and activation is tracked for the tray's toggle.
    pub fn attach(&self, handle: AnyWindowHandle, cx: &mut App) {
        let this = self.clone();
        let probe = cx.new(|_| ActivityProbe);
        handle
            .update(cx, |_, window: &mut Window, cx| {
                window.on_window_should_close(cx, |_, cx| super::close_requested(cx));
                probe.update(cx, |_, pcx: &mut Context<ActivityProbe>| {
                    pcx.observe_window_activation(window, move |_, window, _| {
                        if !window.is_window_active() {
                            this.0.deactivated.set(Some(Instant::now()));
                        }
                    })
                    .detach();
                });
            })
            .ok();
        *self.0.probe.borrow_mut() = Some(probe);
    }

    fn main_window(cx: &App) -> Option<AnyWindowHandle> {
        cx.windows().first().copied()
    }
}

impl WindowHost for GpuiHost {
    fn is_open(&self, cx: &mut App) -> bool {
        Self::main_window(cx).is_some()
    }

    fn is_foreground(&self, grace: bool, cx: &mut App) -> bool {
        let Some(w) = Self::main_window(cx) else {
            return false;
        };
        let active = w
            .update(cx, |_, window, _| window.is_window_active())
            .unwrap_or(false);
        active
            || (grace
                && self
                    .0
                    .deactivated
                    .get()
                    .is_some_and(|t| t.elapsed() < TRAY_GRACE))
    }

    fn show(&self, page: Option<PageId>, cx: &mut App) {
        if let Some(w) = Self::main_window(cx) {
            // `activate_window` restores a minimised window and works around
            // the foreground lock (the same route the single-instance
            // hand-over uses).
            w.update(cx, |_, window, cx| {
                window.activate_window();
                if let Some(p) = page {
                    shell::open_page(p, window, cx);
                }
                shell::focus_search_selected(window, cx);
            })
            .ok();
            return;
        }
        if self.0.revealing.replace(true) {
            return;
        }
        let (placement, saved_page) = {
            let s = self.0.saved.borrow();
            (s.placement, s.page)
        };
        let start = Start {
            page: page.or(saved_page),
            query: None,
        };
        // GPUI went headless when the window was hidden (see `hide`). The
        // switch itself is finished when the call returns, so a hide and a
        // summon in quick succession cannot interleave their switches.
        if let Err(e) = switch_windowing(
            WindowingRequest::Windowed(GraphicalEnvironment::detect()),
            cx,
        ) {
            // Already windowed, for example: carry on and try to open.
            log::warn!("switching back to windowed mode: {e}");
        }
        let opening = crate::open_main_window(start, placement, cx);
        let this = self.clone();
        cx.spawn(async move |cx| {
            // `revealing` is cleared whatever happens.
            match opening.await {
                Ok(handle) => cx.update(|cx| {
                    // The untyped handle: updating a `WindowHandle<Shell>`
                    // leases the shell, which `focus_search_selected` reads.
                    let window: AnyWindowHandle = handle.into();
                    this.attach(window, cx);
                    // A reopened window starts on the saved page; the search
                    // box gets the keyboard with its text selected, as for a
                    // window that was only brought forward.
                    window
                        .update(cx, |_, window, cx| shell::focus_search_selected(window, cx))
                        .ok();
                }),
                Err(e) => {
                    log::error!("could not reopen the window: {e}");
                    // The controller decides: stay hidden if something can
                    // still bring the window back, otherwise quit.
                    cx.update(super::reopen_failed);
                }
            }
            this.0.revealing.set(false);
        })
        .detach();
    }

    fn hide(&self, cx: &mut App) {
        let Some(w) = Self::main_window(cx) else {
            return;
        };
        let mut saved = Saved::default();
        w.update(cx, |_, window, cx| {
            saved.placement = Some(Placement {
                bounds: window.window_bounds(),
                display: window.display(cx).map(|d| d.id()),
            });
            saved.page = shell::current_page(cx);
            window.remove_window();
        })
        .ok();
        *self.0.saved.borrow_mut() = saved;
        // Once the window is gone from GPUI's list, switch GPUI to headless:
        // that stops its per-refresh redraw thread and frees the GPU session,
        // so a hidden OxidePanel is idle. (The native window itself is only
        // destroyed a moment later on the main thread; GPUI's check counts
        // its own list, and the window is already off the vsync list.) A
        // failure here only costs the saving.
        if let Err(e) = switch_windowing(WindowingRequest::Headless, cx) {
            log::warn!("switching to headless mode: {e}");
        }
    }
}

/// Switches GPUI's windowing mode. The Windows platform does the work inside
/// the call and hands back a finished task, so this does not wait.
fn switch_windowing(request: WindowingRequest, cx: &mut App) -> anyhow::Result<()> {
    use futures::FutureExt;
    cx.request_windowing(request)
        .now_or_never()
        .unwrap_or_else(|| Err(anyhow::anyhow!("the switch did not finish at once")))
}

/// The real tray icon and hotkey.
#[cfg(windows)]
pub struct SystemBackends;

#[cfg(windows)]
impl Backends for SystemBackends {
    fn tray(
        &self,
        on_event: op_win::tray::OnTrayEvent,
    ) -> Result<Box<dyn op_win::tray::Tray>, op_win::Error> {
        Ok(Box::new(op_win::tray::SystemTray::start(on_event)?))
    }

    fn hotkeys(
        &self,
        on_press: op_win::hotkey::OnPress,
    ) -> Result<std::sync::Arc<dyn op_win::hotkey::Hotkeys>, op_win::Error> {
        Ok(std::sync::Arc::new(op_win::hotkey::SystemHotkeys::start(
            on_press,
        )?))
    }
}

/// There is no tray or global hotkey off Windows.
#[cfg(not(windows))]
pub struct SystemBackends;

#[cfg(not(windows))]
impl Backends for SystemBackends {
    fn tray(
        &self,
        _: op_win::tray::OnTrayEvent,
    ) -> Result<Box<dyn op_win::tray::Tray>, op_win::Error> {
        Err(op_win::Error::new(
            "create the tray icon",
            "not available here",
        ))
    }

    fn hotkeys(
        &self,
        _: op_win::hotkey::OnPress,
    ) -> Result<std::sync::Arc<dyn op_win::hotkey::Hotkeys>, op_win::Error> {
        Err(op_win::Error::new(
            "register a shortcut",
            "not available here",
        ))
    }
}
