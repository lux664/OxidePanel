//! `Shell_NotifyIconW` with a hidden top-level tool window on a thread of its
//! own. (Not a message-only window: those receive no broadcasts, and Explorer
//! announces `TaskbarCreated` by broadcast; and a message-only window cannot
//! be the foreground window the popup menu needs. GPUI builds its own
//! platform window the same way.)
//!
//! The thread owns the window, the icon and the popup menu, and sits blocked
//! in `GetMessageW` (no timers, no polling). It never touches GPUI: clicks
//! become [`TrayEvent`]s handed to the callback, which only forwards them.
//! Explorer restarting is handled by re-adding the icon on `TaskbarCreated`;
//! if that fails the app is told ([`TrayEvent::Lost`]) so it never relies on a
//! tray that is not there. A failed first add makes `start` fail.
//! Dropping the tray removes the icon (a killed process would leave a ghost
//! until the pointer passes over it, so removal is explicit).
//!
//! **Never constructed by tests or by a development session:** an icon in the
//! notification area is live system state. Tests use [`super::FakeTray`].

use super::{
    ItemKind, OnTrayEvent, Tray, TrayEvent, TrayMenu, event_for_command, icon_bgra, layout,
};
use crate::Error;
use std::cell::RefCell;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{CreateBitmap, DeleteObject, HGDIOBJ};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NIM_SETVERSION,
    NIN_SELECT, NOTIFYICON_VERSION_4, NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreateIconIndirect, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyIcon,
    DestroyMenu, DestroyWindow, DispatchMessageW, GetMessageW, GetSystemMetrics, HICON, HMENU,
    ICONINFO, MF_DISABLED, MF_GRAYED, MF_SEPARATOR, MF_STRING, MSG, PostMessageW, PostQuitMessage,
    RegisterClassExW, RegisterWindowMessageW, SM_CXSMICON, SetForegroundWindow, SetMenuDefaultItem,
    TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenuEx, TranslateMessage, WM_APP,
    WM_CLOSE, WM_CONTEXTMENU, WM_DESTROY, WM_NULL, WNDCLASSEXW, WS_EX_TOOLWINDOW, WS_POPUP,
};
use windows::core::{HSTRING, PCWSTR, w};

/// The icon's callback message (`uCallbackMessage`).
const WM_TRAY: u32 = WM_APP + 1;
/// The id of our one icon, with the window handle.
const ICON_ID: u32 = 1;
const READY_TIMEOUT: Duration = Duration::from_secs(5);
/// `NIN_SELECT | NINF_KEY`: the icon was chosen with the keyboard. (The
/// `windows` crate does not export it.)
const NIN_KEYSELECT: u32 = NIN_SELECT | 1;

/// What the window procedure needs; it lives on the tray thread.
struct Ctx {
    hwnd: HWND,
    icon: HICON,
    on_event: OnTrayEvent,
    menu: Arc<Mutex<TrayMenu>>,
    taskbar_created: u32,
}

thread_local! {
    static CTX: RefCell<Option<Ctx>> = const { RefCell::new(None) };
    static LAST_TOGGLE: std::cell::Cell<Option<Instant>> = const { std::cell::Cell::new(None) };
}

/// Two selections closer together than this are one (keyboard activation can
/// deliver `NIN_SELECT` and `NIN_KEYSELECT` together). No timer: a compare.
const TOGGLE_DEBOUNCE: Duration = Duration::from_millis(250);

fn toggle_allowed() -> bool {
    let now = Instant::now();
    LAST_TOGGLE.with(|l| {
        let ok = l
            .get()
            .is_none_or(|t| now.duration_since(t) >= TOGGLE_DEBOUNCE);
        if ok {
            l.set(Some(now));
        }
        ok
    })
}

/// The real tray icon.
pub struct SystemTray {
    hwnd: Arc<AtomicIsize>,
    menu: Arc<Mutex<TrayMenu>>,
    join: Mutex<Option<JoinHandle<()>>>,
}

impl SystemTray {
    /// Creates the window and the icon on a new thread. `on_event` runs on
    /// that thread for each click or menu choice.
    pub fn start(on_event: OnTrayEvent) -> Result<SystemTray, Error> {
        let menu: Arc<Mutex<TrayMenu>> = Arc::default();
        let hwnd = Arc::new(AtomicIsize::new(0));
        let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<isize, Error>>(1);
        let (m2, h2) = (menu.clone(), hwnd.clone());
        let join = std::thread::Builder::new()
            .name("OxidePanel tray".into())
            .spawn(move || run(on_event, m2, h2, ready_tx))
            .map_err(|e| Error::new("start the tray thread", e.to_string()))?;
        match ready_rx.recv_timeout(READY_TIMEOUT) {
            Ok(Ok(_)) => Ok(SystemTray {
                hwnd,
                menu,
                join: Mutex::new(Some(join)),
            }),
            Ok(Err(e)) => {
                let _ = join.join();
                Err(e)
            }
            Err(e) => Err(Error::new("start the tray thread", e.to_string())),
        }
    }
}

impl Tray for SystemTray {
    fn set_menu(&self, menu: TrayMenu) {
        *self.menu.lock().unwrap_or_else(|e| e.into_inner()) = menu;
    }
}

impl Drop for SystemTray {
    fn drop(&mut self) {
        let h = self.hwnd.load(Ordering::Acquire);
        if h != 0 {
            // SAFETY: posting to a window owned by the tray thread; if it is
            // gone the call just fails.
            let _ =
                unsafe { PostMessageW(Some(HWND(h as *mut _)), WM_CLOSE, WPARAM(0), LPARAM(0)) };
        }
        if let Some(j) = self.join.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = j.join();
        }
    }
}

fn run(
    on_event: OnTrayEvent,
    menu: Arc<Mutex<TrayMenu>>,
    shared_hwnd: Arc<AtomicIsize>,
    ready: mpsc::SyncSender<Result<isize, Error>>,
) {
    let fail = |what: &'static str, e: windows::core::Error| {
        let _ = ready.send(Err(Error::win(what, e)));
    };
    // SAFETY: standard window-class and window creation on this thread; all
    // strings are static and NUL-terminated.
    let hwnd = unsafe {
        let hinstance = match GetModuleHandleW(None) {
            Ok(h) => h,
            Err(e) => return fail("find the module handle", e),
        };
        let class = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wndproc),
            hInstance: hinstance.into(),
            lpszClassName: w!("OxidePanel.Tray"),
            ..Default::default()
        };
        // A second registration (the app restarted its tray) returns 0 with
        // "class already exists", which is fine: the class is the same.
        RegisterClassExW(&class);
        // Top level (no parent), a tool window, never shown.
        match CreateWindowExW(
            WS_EX_TOOLWINDOW,
            w!("OxidePanel.Tray"),
            w!("OxidePanel tray"),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(hinstance.into()),
            None,
        ) {
            Ok(h) => h,
            Err(e) => return fail("create the tray window", e),
        }
    };
    let icon = match make_icon() {
        Ok(i) => i,
        Err(e) => {
            // SAFETY: destroys the window created above on this thread.
            let _ = unsafe { DestroyWindow(hwnd) };
            let _ = ready.send(Err(e));
            return;
        }
    };
    // SAFETY: a registered-message lookup by static name.
    let taskbar_created = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
    CTX.with(|c| {
        *c.borrow_mut() = Some(Ctx {
            hwnd,
            icon,
            on_event,
            menu,
            taskbar_created,
        })
    });
    // A failed add is an error: a tray that is not there must not be taken for
    // a way back to a hidden window. (At sign-in Explorer may not be up yet;
    // the user can switch the mode off and on again.)
    if !add_icon(hwnd, icon) {
        // SAFETY: tears down what this thread created.
        unsafe {
            let _ = DestroyIcon(icon);
            let _ = DestroyWindow(hwnd);
        }
        CTX.with(|c| *c.borrow_mut() = None);
        let _ = ready.send(Err(Error::new(
            "add the tray icon",
            "Explorer did not accept it (is the taskbar running?)",
        )));
        return;
    }
    shared_hwnd.store(hwnd.0 as isize, Ordering::Release);
    if ready.send(Ok(hwnd.0 as isize)).is_err() {
        // SAFETY: tears down what this thread created.
        unsafe {
            remove_icon(hwnd);
            let _ = DestroyIcon(icon);
            let _ = DestroyWindow(hwnd);
        }
        return;
    }
    let mut msg = MSG::default();
    // SAFETY: the standard message loop; `msg` is valid storage.
    unsafe {
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        let _ = DestroyIcon(icon);
    }
    CTX.with(|c| *c.borrow_mut() = None);
}

fn notify_data(hwnd: HWND, icon: HICON) -> NOTIFYICONDATAW {
    let mut nid = NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: ICON_ID,
        uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP,
        uCallbackMessage: WM_TRAY,
        hIcon: icon,
        ..Default::default()
    };
    for (slot, unit) in nid
        .szTip
        .iter_mut()
        .zip(op_core::PRODUCT_NAME.encode_utf16().take(127))
    {
        *slot = unit;
    }
    nid
}

fn add_icon(hwnd: HWND, icon: HICON) -> bool {
    let mut nid = notify_data(hwnd, icon);
    // SAFETY: `nid` is fully initialised and outlives the calls.
    unsafe {
        if !Shell_NotifyIconW(NIM_ADD, &nid).as_bool() {
            return false;
        }
        nid.Anonymous.uVersion = NOTIFYICON_VERSION_4;
        let _ = Shell_NotifyIconW(NIM_SETVERSION, &nid);
    }
    true
}

enum Readd {
    /// The icon was gone and is back.
    Added,
    /// `NIM_ADD` failed because the icon still exists (a `TaskbarCreated`
    /// that did not remove it): nothing was lost.
    Present,
    Failed,
}

/// Puts the icon back after `TaskbarCreated`. `NIM_ADD` fails when the icon
/// is still there, which must not be reported as a loss: `NIM_MODIFY` on the
/// same icon tells the two apart.
fn readd_icon(hwnd: HWND, icon: HICON) -> Readd {
    if add_icon(hwnd, icon) {
        return Readd::Added;
    }
    let nid = notify_data(hwnd, icon);
    // SAFETY: `nid` is fully initialised and outlives the call.
    if unsafe { Shell_NotifyIconW(NIM_MODIFY, &nid) }.as_bool() {
        Readd::Present
    } else {
        Readd::Failed
    }
}

/// # Safety
/// Call on the thread that owns `hwnd`.
unsafe fn remove_icon(hwnd: HWND) {
    let nid = NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: ICON_ID,
        ..Default::default()
    };
    // SAFETY: `nid` identifies our icon by window and id.
    let _ = unsafe { Shell_NotifyIconW(NIM_DELETE, &nid) };
}

fn make_icon() -> Result<HICON, Error> {
    // SAFETY: a metrics query.
    let size = unsafe { GetSystemMetrics(SM_CXSMICON) }.max(16) as u32;
    let colour = icon_bgra(size);
    let mask = vec![0u8; (size.div_ceil(16) * 2 * size) as usize];
    // SAFETY: the pixel buffers are valid for the sizes passed; the bitmaps
    // are deleted after `CreateIconIndirect` copies them.
    unsafe {
        let hbm_colour = CreateBitmap(
            size as i32,
            size as i32,
            1,
            32,
            Some(colour.as_ptr().cast()),
        );
        let hbm_mask = CreateBitmap(size as i32, size as i32, 1, 1, Some(mask.as_ptr().cast()));
        let info = ICONINFO {
            fIcon: true.into(),
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: hbm_mask,
            hbmColor: hbm_colour,
        };
        let icon = CreateIconIndirect(&info);
        let _ = DeleteObject(HGDIOBJ(hbm_colour.0));
        let _ = DeleteObject(HGDIOBJ(hbm_mask.0));
        icon.map_err(|e| Error::win("create the tray icon", e))
    }
}

/// Shows the popup menu at `at` and returns the chosen command id, if any.
fn popup(ctx: &Ctx, at: POINT) -> Option<u32> {
    let snapshot = ctx.menu.lock().unwrap_or_else(|e| e.into_inner()).clone();
    // SAFETY: the menu is created, used and destroyed here, on the thread
    // that owns `ctx.hwnd`; labels are HSTRINGs alive for each call.
    unsafe {
        let hmenu: HMENU = CreatePopupMenu().ok()?;
        for row in layout(&snapshot) {
            let _ = match row.kind {
                ItemKind::Separator => AppendMenuW(hmenu, MF_SEPARATOR, 0, PCWSTR::null()),
                ItemKind::Disabled => AppendMenuW(
                    hmenu,
                    MF_STRING | MF_DISABLED | MF_GRAYED,
                    row.id as usize,
                    &HSTRING::from(row.label),
                ),
                ItemKind::Normal | ItemKind::Default => {
                    AppendMenuW(hmenu, MF_STRING, row.id as usize, &HSTRING::from(row.label))
                }
            };
        }
        let _ = SetMenuDefaultItem(hmenu, super::ID_OPEN, 0);
        // The menu only closes when clicking elsewhere if the owner window
        // is foreground; the WM_NULL afterwards is the documented fix for a
        // menu that does not dismiss.
        let _ = SetForegroundWindow(ctx.hwnd);
        let cmd = TrackPopupMenuEx(
            hmenu,
            (TPM_RIGHTBUTTON | TPM_RETURNCMD | TPM_NONOTIFY).0,
            at.x,
            at.y,
            ctx.hwnd,
            None,
        );
        let _ = PostMessageW(Some(ctx.hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(hmenu);
        let id = cmd.0 as u32;
        (id != 0).then_some(id)
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // The event is computed inside the borrow and delivered after it ends,
    // so the callback can never re-enter the context.
    let mut deliver: Option<(OnTrayEvent, TrayEvent)> = None;
    let mut handled = false;
    CTX.with(|c| {
        let guard = c.borrow();
        let Some(ctx) = guard.as_ref() else { return };
        if msg == ctx.taskbar_created && msg != 0 {
            // Explorer restarted: the icon is gone; put it back, and say so
            // if that fails so the app does not count on it.
            match readd_icon(ctx.hwnd, ctx.icon) {
                Readd::Added => deliver = Some((ctx.on_event.clone(), TrayEvent::Restored)),
                // The icon never went away: nothing changed, nothing to say.
                Readd::Present => {}
                Readd::Failed => deliver = Some((ctx.on_event.clone(), TrayEvent::Lost)),
            }
            handled = true;
        } else if msg == WM_TRAY {
            handled = true;
            // NOTIFYICON_VERSION_4: the event is the low word of lParam and
            // the anchor point is packed in wParam.
            let event = (lparam.0 & 0xFFFF) as u32;
            match event {
                NIN_SELECT | NIN_KEYSELECT => {
                    // Enter on the icon may send both messages: one toggle.
                    if toggle_allowed() {
                        deliver = Some((ctx.on_event.clone(), TrayEvent::Toggle));
                    }
                }
                WM_CONTEXTMENU => {
                    let at = POINT {
                        x: i32::from((wparam.0 & 0xFFFF) as u16 as i16),
                        y: i32::from(((wparam.0 >> 16) & 0xFFFF) as u16 as i16),
                    };
                    if let Some(id) = popup(ctx, at) {
                        let menu = ctx.menu.lock().unwrap_or_else(|e| e.into_inner()).clone();
                        if let Some(ev) = event_for_command(&menu, id) {
                            deliver = Some((ctx.on_event.clone(), ev));
                        }
                    }
                }
                _ => {}
            }
        }
    });
    if let Some((cb, ev)) = deliver {
        cb(ev);
    }
    if handled {
        return LRESULT(0);
    }
    match msg {
        WM_CLOSE => {
            // SAFETY: destroys this thread's own window.
            let _ = unsafe { DestroyWindow(hwnd) };
            LRESULT(0)
        }
        WM_DESTROY => {
            // SAFETY: we are on the window's thread; removing our own icon
            // and ending the loop.
            unsafe {
                remove_icon(hwnd);
                PostQuitMessage(0);
            }
            LRESULT(0)
        }
        // SAFETY: default handling of a message we do not process.
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}
