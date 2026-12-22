//! The notification-area (tray) icon of background mode.
//!
//! Like [`crate::hotkey`], two halves: pure data (the menu layout, command
//! ids, the icon's pixels) with tests, and the OS side behind the [`Tray`]
//! trait: [`SystemTray`] (Windows only; a message-only window on a thread of
//! its own, blocked in `GetMessageW`) and [`FakeTray`].
//!
//! The menu is data pushed to the tray with [`Tray::set_menu`] whenever it
//! changes; a click never reads anything (no journal, no disk) and the thread
//! never asks the UI for anything. With background mode off nothing here is
//! constructed.

use std::sync::{Arc, Mutex};

#[cfg(windows)]
mod real;

#[cfg(windows)]
pub use real::SystemTray;

/// How many recent pages the menu lists.
pub const MAX_RECENT: usize = 5;

/// The longest menu label, in characters. Longer ones are cut with an
/// ellipsis (undo descriptions can be long).
pub const MAX_LABEL: usize = 56;

/// What the tray menu shows. Pushed with [`Tray::set_menu`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TrayMenu {
    /// Titles of the most recently opened pages, newest first. Only the
    /// first [`MAX_RECENT`] are shown.
    pub recent_pages: Vec<String>,
    /// The description of the last undoable change, if there is one.
    pub undo: Option<String>,
}

/// What the user did in the tray.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrayEvent {
    /// Left click (or Enter on the icon): show the window, or hide it.
    Toggle,
    /// "Open OxidePanel" from the menu.
    Open,
    /// A recent page, by its index in [`TrayMenu::recent_pages`].
    Page(usize),
    /// "Undo last change".
    Undo,
    /// "Quit".
    Quit,
    /// The icon is gone and could not be put back (Explorer restarted and
    /// adding it failed). The app must not rely on the tray.
    Lost,
    /// The icon is back after a [`TrayEvent::Lost`].
    Restored,
}

/// Called on the tray thread for each [`TrayEvent`]. Forward it and return.
pub type OnTrayEvent = Arc<dyn Fn(TrayEvent) + Send + Sync>;

/// The tray icon. Dropping it removes the icon.
pub trait Tray: Send + Sync {
    /// Replaces the menu data. Never blocks on the UI.
    fn set_menu(&self, menu: TrayMenu);
}

// --- Menu layout (pure) ---------------------------------------------------

/// Command id of "Open OxidePanel".
pub const ID_OPEN: u32 = 1;
/// Command id of "Undo last change".
pub const ID_UNDO: u32 = 2;
/// Command id of "Quit".
pub const ID_QUIT: u32 = 3;
/// Command id of the first recent page; page `i` is `ID_PAGE_BASE + i`.
pub const ID_PAGE_BASE: u32 = 100;

/// How a menu row looks and behaves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ItemKind {
    Normal,
    /// The bold row a double click would pick.
    Default,
    /// Greyed out (a heading, or an action with nothing to act on).
    Disabled,
    Separator,
}

/// One row of the popup menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MenuItem {
    pub id: u32,
    pub label: String,
    pub kind: ItemKind,
}

impl MenuItem {
    fn row(id: u32, label: impl Into<String>, kind: ItemKind) -> MenuItem {
        MenuItem {
            id,
            label: label.into(),
            kind,
        }
    }

    fn separator() -> MenuItem {
        MenuItem::row(0, "", ItemKind::Separator)
    }
}

/// A label made safe for a Windows menu: `&` is the accelerator marker, so a
/// page called "Sound & audio" would underline a letter; and long text is cut.
pub fn menu_label(text: &str) -> String {
    let flat: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let flat = flat.trim();
    let cut: String = if flat.chars().count() > MAX_LABEL {
        let mut s: String = flat.chars().take(MAX_LABEL - 1).collect();
        s.push('…');
        s
    } else {
        flat.to_string()
    };
    cut.replace('&', "&&")
}

/// The rows of the popup menu for `menu`.
pub fn layout(menu: &TrayMenu) -> Vec<MenuItem> {
    let mut rows = vec![MenuItem::row(
        ID_OPEN,
        format!("Open {}", op_core::PRODUCT_NAME),
        ItemKind::Default,
    )];
    let pages: Vec<&String> = menu.recent_pages.iter().take(MAX_RECENT).collect();
    if !pages.is_empty() {
        rows.push(MenuItem::separator());
        rows.push(MenuItem::row(0, "Recent pages", ItemKind::Disabled));
        for (i, title) in pages.into_iter().enumerate() {
            rows.push(MenuItem::row(
                ID_PAGE_BASE + i as u32,
                menu_label(title),
                ItemKind::Normal,
            ));
        }
    }
    rows.push(MenuItem::separator());
    rows.push(match &menu.undo {
        Some(what) => MenuItem::row(
            ID_UNDO,
            format!("Undo last change: {}", menu_label(what)),
            ItemKind::Normal,
        ),
        None => MenuItem::row(ID_UNDO, "Undo last change", ItemKind::Disabled),
    });
    rows.push(MenuItem::separator());
    rows.push(MenuItem::row(ID_QUIT, "Quit", ItemKind::Normal));
    rows
}

/// The event for a menu command id, or `None` for an id that is not an
/// enabled row of [`layout`]`(menu)`.
pub fn event_for_command(menu: &TrayMenu, id: u32) -> Option<TrayEvent> {
    let enabled = layout(menu)
        .into_iter()
        .any(|r| r.id == id && matches!(r.kind, ItemKind::Normal | ItemKind::Default));
    if !enabled {
        return None;
    }
    Some(match id {
        ID_OPEN => TrayEvent::Open,
        ID_UNDO => TrayEvent::Undo,
        ID_QUIT => TrayEvent::Quit,
        n if n >= ID_PAGE_BASE => TrayEvent::Page((n - ID_PAGE_BASE) as usize),
        _ => return None,
    })
}

mod icon;
pub use icon::icon_bgra;

// --- Fake ------------------------------------------------------------------

/// An in-memory [`Tray`] for tests. Clones share state, so a test keeps a
/// handle after boxing one. Dropping the last handle counts as removing the
/// icon (see [`FakeTray::removed`]).
#[derive(Clone)]
pub struct FakeTray {
    inner: Arc<Mutex<FakeTrayState>>,
    on_event: OnTrayEvent,
    /// Held only so its `Drop` marks the icon removed with the last clone.
    #[allow(dead_code)]
    owner: Arc<FakeOwner>,
}

#[derive(Default)]
struct FakeTrayState {
    menu: TrayMenu,
    menus_set: usize,
    removed: bool,
}

/// Reads whether a [`FakeTray`]'s icon was removed (every handle dropped).
pub struct TrayProbe(Arc<Mutex<FakeTrayState>>);

impl TrayProbe {
    pub fn removed(&self) -> bool {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).removed
    }
}

/// Marks the fake's icon removed when the last clone goes.
struct FakeOwner(Arc<Mutex<FakeTrayState>>);

impl Drop for FakeOwner {
    fn drop(&mut self) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).removed = true;
    }
}

impl FakeTray {
    pub fn new(on_event: OnTrayEvent) -> FakeTray {
        let inner: Arc<Mutex<FakeTrayState>> = Arc::default();
        FakeTray {
            owner: Arc::new(FakeOwner(inner.clone())),
            inner,
            on_event,
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, FakeTrayState> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The menu data last pushed.
    pub fn menu(&self) -> TrayMenu {
        self.state().menu.clone()
    }

    /// How many times the menu was pushed.
    pub fn menus_set(&self) -> usize {
        self.state().menus_set
    }

    /// A view of the icon's removal that outlives every handle, for a test
    /// that drops the (boxed) tray and then checks it.
    pub fn probe(&self) -> TrayProbe {
        TrayProbe(self.inner.clone())
    }

    /// Simulates Explorer restarting and the icon not coming back.
    pub fn lose_icon(&self) {
        (self.on_event)(TrayEvent::Lost);
    }

    /// Simulates the icon being added again after a loss.
    pub fn restore_icon(&self) {
        (self.on_event)(TrayEvent::Restored);
    }

    /// Simulates a left click on the icon.
    pub fn click(&self) {
        (self.on_event)(TrayEvent::Toggle);
    }

    /// Simulates choosing a menu command by id, as the real popup does:
    /// disabled rows and ids not in the current menu do nothing. Returns the
    /// event raised, if any.
    pub fn choose(&self, id: u32) -> Option<TrayEvent> {
        let menu = self.menu();
        let ev = event_for_command(&menu, id)?;
        (self.on_event)(ev);
        Some(ev)
    }
}

impl Tray for FakeTray {
    fn set_menu(&self, menu: TrayMenu) {
        let mut s = self.state();
        s.menu = menu;
        s.menus_set += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn menu(pages: &[&str], undo: Option<&str>) -> TrayMenu {
        TrayMenu {
            recent_pages: pages.iter().map(|s| s.to_string()).collect(),
            undo: undo.map(str::to_string),
        }
    }

    fn labels(m: &TrayMenu) -> Vec<String> {
        layout(m)
            .into_iter()
            .map(|r| match r.kind {
                ItemKind::Separator => "---".to_string(),
                _ => r.label,
            })
            .collect()
    }

    #[test]
    fn an_empty_menu_has_open_undo_and_quit() {
        assert_eq!(
            labels(&TrayMenu::default()),
            vec!["Open OxidePanel", "---", "Undo last change", "---", "Quit"]
        );
        let rows = layout(&TrayMenu::default());
        assert_eq!(rows[0].kind, ItemKind::Default);
        let undo = rows.iter().find(|r| r.id == ID_UNDO).unwrap();
        assert_eq!(undo.kind, ItemKind::Disabled, "nothing to undo");
    }

    #[test]
    fn recent_pages_and_the_undo_label_show() {
        let m = menu(&["Network", "Sound & audio"], Some("Theme set to Graphite"));
        assert_eq!(
            labels(&m),
            vec![
                "Open OxidePanel",
                "---",
                "Recent pages",
                "Network",
                "Sound && audio",
                "---",
                "Undo last change: Theme set to Graphite",
                "---",
                "Quit"
            ]
        );
        let rows = layout(&m);
        let undo = rows.iter().find(|r| r.id == ID_UNDO).unwrap();
        assert_eq!(undo.kind, ItemKind::Normal);
    }

    #[test]
    fn no_two_separators_touch_and_none_end_the_menu() {
        for m in [
            TrayMenu::default(),
            menu(&["A"], None),
            menu(&["A", "B"], Some("x")),
            menu(&[], Some("x")),
        ] {
            let rows = layout(&m);
            assert_ne!(rows.first().unwrap().kind, ItemKind::Separator);
            assert_ne!(rows.last().unwrap().kind, ItemKind::Separator);
            for w in rows.windows(2) {
                assert!(
                    !(w[0].kind == ItemKind::Separator && w[1].kind == ItemKind::Separator),
                    "{rows:?}"
                );
            }
        }
    }

    #[test]
    fn only_the_newest_pages_are_listed() {
        let many: Vec<String> = (0..9).map(|i| format!("Page {i}")).collect();
        let m = TrayMenu {
            recent_pages: many,
            undo: None,
        };
        let pages: Vec<_> = layout(&m)
            .into_iter()
            .filter(|r| r.id >= ID_PAGE_BASE)
            .collect();
        assert_eq!(pages.len(), MAX_RECENT);
        assert_eq!(pages[0].label, "Page 0");
        assert_eq!(pages[0].id, ID_PAGE_BASE);
    }

    #[test]
    fn labels_are_flattened_cut_and_escaped() {
        assert_eq!(menu_label("Sound & audio"), "Sound && audio");
        assert_eq!(menu_label("  two\nlines\t"), "two lines");
        let long = "x".repeat(200);
        let cut = menu_label(&long);
        assert_eq!(cut.chars().count(), MAX_LABEL);
        assert!(cut.ends_with('…'));
        assert_eq!(menu_label("short"), "short");
    }

    #[test]
    fn commands_map_to_events_and_disabled_rows_do_nothing() {
        let m = menu(&["Network", "Sound"], Some("Theme set"));
        assert_eq!(event_for_command(&m, ID_OPEN), Some(TrayEvent::Open));
        assert_eq!(event_for_command(&m, ID_QUIT), Some(TrayEvent::Quit));
        assert_eq!(event_for_command(&m, ID_UNDO), Some(TrayEvent::Undo));
        assert_eq!(
            event_for_command(&m, ID_PAGE_BASE + 1),
            Some(TrayEvent::Page(1))
        );
        // A page that is not in the menu, and an unknown id.
        assert_eq!(event_for_command(&m, ID_PAGE_BASE + 2), None);
        assert_eq!(event_for_command(&m, 77), None);
        // Undo is greyed out with nothing to undo.
        assert_eq!(event_for_command(&TrayMenu::default(), ID_UNDO), None);
    }

    #[test]
    fn the_icon_has_the_right_size_and_shape() {
        for size in [16u32, 20, 24, 32, 48] {
            let px = icon_bgra(size);
            assert_eq!(px.len(), (size * size * 4) as usize);
            let at = |x: u32, y: u32| {
                let i = ((y * size + x) * 4) as usize;
                [px[i], px[i + 1], px[i + 2], px[i + 3]]
            };
            assert_eq!(at(0, 0)[3], 0, "{size}: the corner is transparent");
            assert_eq!(at(size - 1, size - 1)[3], 0);
            // The middle of the left edge is inside the tile and blue.
            let edge = at(1, size / 2);
            assert_eq!(edge[3], 255, "{size}: tile body is opaque");
            assert_eq!(edge[0..3], [0xD4, 0x78, 0x00], "{size}: blue (BGR)");
            // The ring is white; its hole is blue again.
            let ring_x = (size as f32 * 0.5 + size as f32 * 0.24) as u32;
            let ring = at(ring_x, size / 2);
            assert!(
                ring[0] > 0xE0 && ring[1] > 0xE0 && ring[2] > 0xE0,
                "{size}: {ring:?}"
            );
            let hole = at(size / 2, size / 2);
            assert_eq!(hole[0..3], [0xD4, 0x78, 0x00], "{size}: hole is blue");
        }
        assert_eq!(icon_bgra(0).len(), 4, "a zero size still gives a pixel");
    }

    fn fake() -> (FakeTray, Arc<Mutex<Vec<TrayEvent>>>) {
        let events: Arc<Mutex<Vec<TrayEvent>>> = Arc::default();
        let e2 = events.clone();
        let t = FakeTray::new(Arc::new(move |ev| e2.lock().unwrap().push(ev)));
        (t, events)
    }

    #[test]
    fn the_fake_raises_events_and_records_menus() {
        let (t, events) = fake();
        t.click();
        t.set_menu(menu(&["Network"], Some("x")));
        assert_eq!(t.menus_set(), 1);
        assert_eq!(t.choose(ID_PAGE_BASE), Some(TrayEvent::Page(0)));
        assert_eq!(t.choose(ID_PAGE_BASE + 3), None);
        assert_eq!(
            *events.lock().unwrap(),
            vec![TrayEvent::Toggle, TrayEvent::Page(0)]
        );
    }

    #[test]
    fn the_fake_icon_is_removed_when_the_last_handle_drops() {
        let (t, _) = fake();
        let probe = t.probe();
        let clone = t.clone();
        assert!(!probe.removed());
        drop(t);
        assert!(!probe.removed(), "a clone is still alive");
        drop(clone);
        assert!(probe.removed());
    }

    #[test]
    fn counting_events_across_threads() {
        // The callback is `Send + Sync`: the real tray calls it from its own
        // thread.
        let n = Arc::new(AtomicUsize::new(0));
        let n2 = n.clone();
        let t = FakeTray::new(Arc::new(move |_| {
            n2.fetch_add(1, Ordering::SeqCst);
        }));
        let t2 = t.clone();
        std::thread::spawn(move || t2.click()).join().unwrap();
        assert_eq!(n.load(Ordering::SeqCst), 1);
    }
}
