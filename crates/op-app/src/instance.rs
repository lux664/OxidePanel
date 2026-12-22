//! One OxidePanel window per settings folder.
//!
//! The undo journal can have one writer. A second copy started on the same
//! settings folder therefore hands over to the first and exits without
//! opening a window. Copies started with a different `--data-dir` (each
//! worker's visual check, tests) are independent, because the names are
//! derived from the folder.
//!
//! **Hand-over.** The first copy creates one auto-reset named event for
//! "come forward" and one per page in its own registry
//! (`<base>.Page.<page id>`). A later copy started with `--page <id>`
//! signals that page's event if it exists, then the plain one always (so
//! the window comes forward even if the page event is not the owner's).
//! Only
//! which event was signalled travels: no text, no other argument, nothing
//! from the second copy's command line. The first copy maps the event back
//! to a page of its own registry, so an id it does not know can only bring
//! the window forward. The events live in this session's `Local\`
//! namespace with the creator's default security (this user, SYSTEM):
//! same user only, no network, nothing listens.
//!
//! **Squatting.** Another process of the same user can create these names
//! first. A page event that already existed when this copy became the
//! first is not waited on (its creator could swallow the signal, or send
//! it): that page then only brings the window forward. Squatting the plain
//! name keeps OxidePanel from starting on that folder; a same-user process
//! can stop it in many other ways, so that is left as it is.
//!
//! **View-only copies** (visual checks) signal nothing: one started on a
//! folder another copy owns just exits.
//!
//! If the events cannot be created at all, the app runs normally; the
//! journal's own file lock is the backstop (the second window then gets a
//! read-only history and says so).

use op_core::PageId;
use std::path::Path;

/// Longest page id a hand-over carries (every registered id is far
/// shorter; an event name is at most `MAX_PATH`).
pub const MAX_PAGE_ID: usize = 64;

/// The most events one copy waits on (`MAXIMUM_WAIT_OBJECTS`): the plain
/// event plus one per page.
pub const MAX_EVENTS: usize = 64;

/// `Local\OxidePanel.Instance.<FNV-1a of the folder, lower case>`. FNV
/// rather than the std hasher so that two different builds agree.
fn event_name(data_dir: &Path) -> String {
    let abs = std::path::absolute(data_dir).unwrap_or_else(|_| data_dir.to_path_buf());
    let text = abs
        .to_string_lossy()
        .trim_end_matches(['\\', '/'])
        .to_lowercase();
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in text.bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!(r"Local\{}.Instance.{h:016x}", op_core::PRODUCT_NAME)
}

/// Whether `id` may go into an event name: a page id's shape (dotted
/// lowercase ASCII letters, digits and `-`), at most [`MAX_PAGE_ID`]
/// bytes. Anything else is not handed over at all.
pub fn plain_page_id(id: &str) -> bool {
    let b = id.as_bytes();
    !b.is_empty()
        && b.len() <= MAX_PAGE_ID
        && b[0] != b'.'
        && b[b.len() - 1] != b'.'
        && !id.contains("..")
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-' || *c == b'.')
}

/// The event for `page` under `base`, or `None` if `page` is not a plain
/// page id.
pub fn page_event_name(base: &str, page: &str) -> Option<String> {
    plain_page_id(page).then(|| format!("{base}.Page.{page}"))
}

/// What a later copy asks of the first.
#[derive(Clone, Copy, Debug, Default)]
pub struct Request<'a> {
    /// `--page`, as given (checked before use).
    pub page: Option<&'a str>,
    /// `--view-only`: ask nothing.
    pub view_only: bool,
}

/// What this process is.
pub enum Instance {
    /// The first copy for this folder. [`Primary::wait`] returns each time
    /// a later copy asks to be shown instead.
    Primary(Primary),
    /// Another copy owns this folder (and, unless view-only, has been asked
    /// to come forward). Exit without opening a window.
    Secondary,
}

/// Why [`Primary::wait`] returned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Woken {
    /// Come forward, and open this page of our own registry if `Some`.
    Show(Option<PageId>),
    /// Nothing to wait on any more.
    Closed,
}

#[cfg(windows)]
pub use imp::{Primary, claim};

#[cfg(windows)]
mod imp {
    use super::{Instance, MAX_EVENTS, Request, Woken, event_name, page_event_name, plain_page_id};
    use op_core::PageId;
    use std::path::Path;
    use windows::Win32::Foundation::{
        CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, WAIT_OBJECT_0,
    };
    use windows::Win32::System::Threading::{
        CreateEventW, EVENT_MODIFY_STATE, INFINITE, OpenEventW, SetEvent, WaitForMultipleObjects,
    };
    use windows::Win32::UI::WindowsAndMessaging::{ASFW_ANY, AllowSetForegroundWindow};
    use windows::core::PCWSTR;

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// An auto-reset, unsignalled event; whether it already existed.
    pub(super) fn create(name: &str) -> Option<(HANDLE, bool)> {
        let w = wide(name);
        // SAFETY: `w` is NUL-terminated and outlives the call.
        let h = unsafe { CreateEventW(None, false, false, PCWSTR(w.as_ptr())) }.ok()?;
        // SAFETY: reads this thread's last-error value, set by CreateEventW.
        let existed = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
        Some((h, existed))
    }

    pub(super) fn close(h: HANDLE) {
        // SAFETY: a handle this process opened, closed once.
        unsafe {
            let _ = CloseHandle(h);
        }
    }

    /// The events a later copy signals. Kept open for the process lifetime:
    /// the plain one first, then one per page.
    pub struct Primary {
        handles: Vec<HANDLE>,
        pages: Vec<Option<PageId>>,
    }

    // SAFETY: event handles are kernel object references, usable from any
    // thread; they are only waited on and closed on drop, when no longer
    // shared.
    unsafe impl Send for Primary {}
    // SAFETY: as above; waiting is thread-safe.
    unsafe impl Sync for Primary {}

    impl Drop for Primary {
        fn drop(&mut self) {
            for h in self.handles.drain(..) {
                close(h);
            }
        }
    }

    impl Primary {
        /// Blocks until a later copy asks this one to come forward. Run it
        /// on a dedicated thread.
        pub fn wait(&self) -> Woken {
            self.wait_ms(INFINITE)
        }

        /// [`Self::wait`] with a time limit (`None`: none came).
        pub fn wait_ms(&self, ms: u32) -> Woken {
            if self.handles.is_empty() {
                return Woken::Closed;
            }
            // SAFETY: valid event handles owned by `self`, at most
            // MAXIMUM_WAIT_OBJECTS of them.
            let r = unsafe { WaitForMultipleObjects(&self.handles, false, ms) };
            let i = r.0.wrapping_sub(WAIT_OBJECT_0.0) as usize;
            match self.pages.get(i) {
                Some(page) => Woken::Show(*page),
                None => Woken::Closed,
            }
        }
    }

    /// Claims `data_dir` for this process, or asks its owner to come
    /// forward (on `request.page`, if that is one of its pages).
    /// `pages`: this copy's registry, for the events it answers to.
    pub fn claim(data_dir: &Path, pages: &[PageId], request: Request<'_>) -> Instance {
        let base = event_name(data_dir);
        // The page events first: once the plain event exists, a later copy
        // finds every page event of its owner.
        let mut handles = Vec::new();
        let mut known = Vec::new();
        let mut squatted = Vec::new();
        for &id in pages.iter().take(MAX_EVENTS - 1) {
            if let Some((h, existed)) = page_event_name(&base, id.as_str()).and_then(|n| create(&n))
            {
                if existed {
                    squatted.push(h);
                } else {
                    handles.push(h);
                    known.push(Some(id));
                }
            }
        }
        // Not ours to wait on, whether this copy is the first or not.
        for h in squatted {
            close(h);
        }
        let Some((plain, existed)) = create(&base) else {
            for h in handles {
                close(h);
            }
            log::warn!("single-instance event unavailable; running anyway");
            return Instance::Primary(Primary {
                handles: Vec::new(),
                pages: Vec::new(),
            });
        };
        if !existed {
            // Last: when a later copy sets a page event and then this one,
            // the page wakes first. A window hidden to the tray reopens on
            // that page; a second show while it reopens is dropped.
            handles.push(plain);
            known.push(None);
            return Instance::Primary(Primary {
                handles,
                pages: known,
            });
        }
        for h in handles {
            close(h);
        }
        if !request.view_only {
            // The owner's page event, if it has one by that name; opened
            // for signalling only.
            let target = request
                .page
                .filter(|p| plain_page_id(p))
                .and_then(|p| page_event_name(&base, p))
                .and_then(|n| {
                    let w = wide(&n);
                    // SAFETY: `w` is NUL-terminated and outlives the call.
                    unsafe { OpenEventW(EVENT_MODIFY_STATE, false, PCWSTR(w.as_ptr())) }.ok()
                });
            // SAFETY: plain calls on valid handles; the first copy may then
            // take the foreground, which this (foreground) process grants.
            unsafe {
                let _ = AllowSetForegroundWindow(ASFW_ANY);
                if let Some(t) = target {
                    let _ = SetEvent(t);
                }
                let _ = SetEvent(plain);
            }
            if let Some(t) = target {
                close(t);
            }
        }
        close(plain);
        Instance::Secondary
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn name_depends_on_the_folder_only() {
        let a = event_name(Path::new(r"C:\Users\x\AppData\Roaming\OxidePanel"));
        let b = event_name(Path::new(r"c:\users\x\appdata\roaming\oxidepanel\"));
        let c = event_name(Path::new(r"C:\Temp\scratch"));
        assert_eq!(a, b);
        assert_ne!(a, c);
        assert!(a.starts_with(r"Local\OxidePanel.Instance."));
        assert_eq!(a.len(), r"Local\OxidePanel.Instance.".len() + 16);
    }

    #[test]
    fn only_a_plain_page_id_goes_into_a_name() {
        let base = r"Local\OxidePanel.Instance.0123456789abcdef";
        assert_eq!(
            page_event_name(base, "network.dns").as_deref(),
            Some(r"Local\OxidePanel.Instance.0123456789abcdef.Page.network.dns")
        );
        let long = "a".repeat(MAX_PAGE_ID + 1);
        for bad in [
            "",
            ".",
            "network.",
            ".network",
            "network..dns",
            "Network.DNS",
            r"network\dns",
            "network/dns",
            "network dns",
            "network.dns\0x",
            "network.dns\"",
            "réseau",
            r"..\..\Global\x",
            long.as_str(),
        ] {
            assert!(!plain_page_id(bad), "{bad:?}");
            assert_eq!(page_event_name(base, bad), None, "{bad:?}");
        }
        assert!(plain_page_id(&"a".repeat(MAX_PAGE_ID)));
        // Every registered page fits, and all of them can be waited on.
        let pages: Vec<_> = crate::registry::pages().map(|p| p.id).collect();
        assert!(pages.iter().all(|p| plain_page_id(p.as_str())));
        assert!(pages.len() < MAX_EVENTS, "{} pages", pages.len());
    }

    /// Kernel events in this session only: no window, nothing else.
    #[cfg(windows)]
    #[test]
    fn a_later_copy_hands_over_its_page_or_only_comes_forward() {
        let dir = std::env::temp_dir().join(format!(
            "oxidepanel-instance-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let pages = [PageId::new("network.dns"), PageId::new("app.background")];
        let Instance::Primary(first) = claim(&dir, &pages, Request::default()) else {
            panic!("the first copy owns the folder");
        };
        assert_eq!(first.wait_ms(0), Woken::Closed, "nothing yet");
        let later = |page: Option<&str>, view_only: bool| {
            matches!(
                claim(&dir, &pages, Request { page, view_only }),
                Instance::Secondary
            )
        };
        // The page, then the plain event, in that order.
        let both = |first: &Primary| {
            let woken = [first.wait_ms(1000), first.wait_ms(1000)];
            assert_eq!(first.wait_ms(0), Woken::Closed, "two wakes only");
            woken
        };
        assert!(later(Some("network.dns"), false));
        assert_eq!(
            both(&first),
            [Woken::Show(Some(pages[0])), Woken::Show(None)]
        );
        assert!(later(None, false));
        assert_eq!(first.wait_ms(1000), Woken::Show(None));
        // An id the first copy does not have, or not a page id: forward only.
        for page in ["system.unknown", "Network.DNS", r"..\x", ""] {
            assert!(later(Some(page), false));
            assert_eq!(first.wait_ms(1000), Woken::Show(None), "{page}");
        }
        // View-only: neither comes forward nor navigates.
        assert!(later(Some("network.dns"), true));
        assert!(later(None, true));
        assert_eq!(first.wait_ms(100), Woken::Closed);
        // Another folder: its own first copy.
        let other = dir.join("other");
        assert!(matches!(
            claim(&other, &pages, Request::default()),
            Instance::Primary(_)
        ));
        drop(first);
    }

    /// A page event created by someone else before the first copy: not
    /// waited on. A later copy asking for that page still brings the
    /// window forward; the squatter gets only a signal that carries
    /// nothing.
    #[cfg(windows)]
    #[test]
    fn a_squatted_page_event_only_brings_the_window_forward() {
        use windows::Win32::Foundation::WAIT_OBJECT_0;
        use windows::Win32::System::Threading::WaitForSingleObject;
        let dir = std::env::temp_dir().join(format!(
            "oxidepanel-instance-squat-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let pages = [PageId::new("network.dns"), PageId::new("app.background")];
        let name = page_event_name(&event_name(&dir), "app.background").unwrap();
        let (squatter, existed) = imp::create(&name).unwrap();
        assert!(!existed);
        let Instance::Primary(first) = claim(&dir, &pages, Request::default()) else {
            panic!("the plain name was free");
        };
        let later = |page| {
            claim(
                &dir,
                &pages,
                Request {
                    page,
                    view_only: false,
                },
            )
        };
        assert!(matches!(later(Some("app.background")), Instance::Secondary));
        assert_eq!(first.wait_ms(1000), Woken::Show(None));
        assert_eq!(first.wait_ms(100), Woken::Closed, "never navigated");
        // SAFETY: a valid handle, waited on without blocking.
        assert_eq!(unsafe { WaitForSingleObject(squatter, 0) }, WAIT_OBJECT_0);
        // Pages nobody squatted still hand over.
        assert!(matches!(later(Some("network.dns")), Instance::Secondary));
        let woken = [first.wait_ms(1000), first.wait_ms(1000)];
        assert_eq!(woken, [Woken::Show(Some(pages[0])), Woken::Show(None)]);
        imp::close(squatter);
        drop(first);
    }
}
