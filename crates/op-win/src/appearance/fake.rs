use super::{AppMode, AppearanceRead, AppearanceSnapshot, DEFAULT_ACCENT, Rgb};
use crate::{Error, WatchGuard};
use std::sync::{Arc, Mutex};

type Listeners = Arc<Mutex<Vec<(u64, Arc<dyn Fn() + Send + Sync>)>>>;

/// An in-memory appearance for tests and previews. [`FakeAppearance::set`]
/// changes the snapshot and notifies watchers, like a user changing the
/// accent in Windows Settings.
#[derive(Clone, Default)]
pub struct FakeAppearance {
    state: Arc<Mutex<Option<AppearanceSnapshot>>>,
    fail: Arc<Mutex<bool>>,
    listeners: Listeners,
    next_id: Arc<Mutex<u64>>,
}

impl FakeAppearance {
    /// A fake reporting `snapshot`.
    pub fn new(snapshot: AppearanceSnapshot) -> FakeAppearance {
        let fake = FakeAppearance::default();
        *fake.state.lock().unwrap() = Some(snapshot);
        fake
    }

    /// A light-mode fake with the default accent.
    pub fn light() -> FakeAppearance {
        FakeAppearance::new(AppearanceSnapshot {
            accent: DEFAULT_ACCENT,
            accent_light: [
                Rgb::new(0x00, 0x78, 0xD4),
                Rgb::new(0x4C, 0xC2, 0xFF),
                Rgb::new(0x99, 0xEB, 0xFF),
            ],
            accent_dark: [
                Rgb::new(0x00, 0x5A, 0x9E),
                Rgb::new(0x00, 0x42, 0x75),
                Rgb::new(0x00, 0x26, 0x42),
            ],
            app_mode: AppMode::Light,
        })
    }

    /// Replaces the snapshot and notifies every watcher.
    pub fn set(&self, snapshot: AppearanceSnapshot) {
        *self.state.lock().unwrap() = Some(snapshot);
        let listeners: Vec<_> = self
            .listeners
            .lock()
            .unwrap()
            .iter()
            .map(|(_, f)| f.clone())
            .collect();
        for f in listeners {
            f();
        }
    }

    /// Makes [`AppearanceRead::snapshot`] fail (or succeed again).
    pub fn set_failing(&self, fail: bool) {
        *self.fail.lock().unwrap() = fail;
    }

    /// Number of live watchers.
    pub fn watcher_count(&self) -> usize {
        self.listeners.lock().unwrap().len()
    }
}

impl std::fmt::Debug for FakeAppearance {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FakeAppearance")
            .field("state", &*self.state.lock().unwrap())
            .finish()
    }
}

impl AppearanceRead for FakeAppearance {
    fn snapshot(&self) -> Result<AppearanceSnapshot, Error> {
        if *self.fail.lock().unwrap() {
            return Err(Error::new("read appearance", "fake failure"));
        }
        self.state
            .lock()
            .unwrap()
            .ok_or_else(|| Error::new("read appearance", "fake has no snapshot"))
    }

    fn watch(&self, on_change: Box<dyn Fn() + Send + Sync>) -> Result<WatchGuard, Error> {
        let id = {
            let mut n = self.next_id.lock().unwrap();
            *n += 1;
            *n
        };
        self.listeners
            .lock()
            .unwrap()
            .push((id, Arc::from(on_change)));
        let listeners = self.listeners.clone();
        Ok(WatchGuard::new(move || {
            listeners.lock().unwrap().retain(|(i, _)| *i != id);
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn set_notifies_until_guard_dropped() {
        let fake = FakeAppearance::light();
        let hits = Arc::new(AtomicUsize::new(0));
        let h = hits.clone();
        let guard = fake
            .watch(Box::new(move || {
                h.fetch_add(1, Ordering::SeqCst);
            }))
            .unwrap();
        let mut s = fake.snapshot().unwrap();
        s.app_mode = AppMode::Dark;
        fake.set(s);
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        assert_eq!(fake.snapshot().unwrap().app_mode, AppMode::Dark);
        drop(guard);
        assert_eq!(fake.watcher_count(), 0);
        fake.set(s);
        assert_eq!(hits.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn failure_injection() {
        let fake = FakeAppearance::light();
        fake.set_failing(true);
        assert!(fake.snapshot().is_err());
        fake.set_failing(false);
        assert!(fake.snapshot().is_ok());
    }

    #[test]
    fn rgb_packs() {
        assert_eq!(Rgb::new(0x12, 0x34, 0x56).to_u32(), 0x123456);
    }
}
