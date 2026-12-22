//! [`LazyJournal`]: a [`FileJournal`] opened on first use.
//!
//! The app installs its journal on the UI thread, which must never wait on
//! disk, while every journal call already runs on the background executor.
//! `LazyJournal::new` touches nothing; the first call opens the directory.

use crate::entry::{JournalEntry, Page, Query, RecordOptions, ValueReader};
use crate::file::{FileJournal, JournalConfig, OpenError};
use crate::protect::{ProtectError, Protector};
use crate::{Journal, JournalError};
use op_core::{ChangeApplier, ChangeId, ChangeRecord, NewChange};
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

/// Opens the journal in `dir` on first use. If another process is already
/// the writer, falls back to a read-only view: history is shown, and
/// recording fails with [`JournalError::ReadOnly`]. If opening fails, every
/// call returns that error (as [`JournalError::Storage`]) until
/// [`LazyJournal::reset`].
pub struct LazyJournal {
    dir: PathBuf,
    config: JournalConfig,
    protector: Option<Arc<dyn Protector>>,
    cell: OnceLock<Result<FileJournal, String>>,
}

impl LazyJournal {
    pub fn new(dir: impl Into<PathBuf>, config: JournalConfig) -> LazyJournal {
        LazyJournal {
            dir: dir.into(),
            config,
            protector: None,
            cell: OnceLock::new(),
        }
    }

    /// Seals values on disk with `protector` (see
    /// [`FileJournal::open_protected`]), for the writer and for the
    /// read-only fallback alike. Kept across [`LazyJournal::reset`]. Still
    /// no I/O: call before the first use.
    pub fn with_protector(mut self, protector: Arc<dyn Protector>) -> LazyJournal {
        self.protector = Some(protector);
        self.cell = OnceLock::new();
        self
    }

    /// Forgets the open journal (or the error) and opens again with
    /// `config` at the next call: for example with
    /// `CorruptionPolicy::Salvage` after the user chose "Repair history".
    pub fn reset(&mut self, config: JournalConfig) {
        self.config = config;
        self.cell = OnceLock::new();
    }

    /// The open journal, opening it if needed.
    pub fn journal(&self) -> Result<&FileJournal, JournalError> {
        self.cell
            .get_or_init(|| open(&self.dir, &self.config, self.protector.clone()))
            .as_ref()
            .map_err(|e| JournalError::Storage(e.clone()))
    }

    /// The open journal, mutably, opening it if needed.
    pub fn journal_mut(&mut self) -> Result<&mut FileJournal, JournalError> {
        self.journal()?;
        match self.cell.get_mut() {
            Some(Ok(j)) => Ok(j),
            Some(Err(e)) => Err(JournalError::Storage(e.clone())),
            None => Err(JournalError::Storage("journal not open".into())),
        }
    }
}

fn open(
    dir: &std::path::Path,
    config: &JournalConfig,
    protector: Option<Arc<dyn Protector>>,
) -> Result<FileJournal, String> {
    let writer = match &protector {
        Some(p) => FileJournal::open_protected(dir, config.clone(), p.clone()),
        None => FileJournal::open(dir, config.clone()),
    };
    match writer {
        Ok(j) => Ok(j),
        Err(OpenError::Locked { .. }) => match protector {
            Some(p) => FileJournal::open_read_only_protected(dir, p),
            None => FileJournal::open_read_only(dir),
        }
        .map_err(|e| e.to_string()),
        Err(e) => Err(e.to_string()),
    }
}

impl std::fmt::Debug for LazyJournal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LazyJournal")
            .field("dir", &self.dir)
            .field("open", &self.cell.get().map(Result::is_ok))
            .field("protected", &self.protector.is_some())
            .finish()
    }
}

impl Journal for LazyJournal {
    fn record(&mut self, change: NewChange) -> Result<ChangeRecord, JournalError> {
        self.journal_mut()?.record(change)
    }

    fn list(&self) -> Result<Vec<ChangeRecord>, JournalError> {
        self.journal()?.list()
    }

    fn get(&self, id: ChangeId) -> Result<ChangeRecord, JournalError> {
        self.journal()?.get(id)
    }

    fn undo(
        &mut self,
        id: ChangeId,
        applier: &mut dyn ChangeApplier,
    ) -> Result<ChangeRecord, JournalError> {
        self.journal_mut()?.undo(id, applier)
    }

    fn entry(&self, id: ChangeId) -> Result<JournalEntry, JournalError> {
        self.journal()?.entry(id)
    }

    fn query(&self, q: &Query) -> Result<Page, JournalError> {
        self.journal()?.query(q)
    }

    fn undo_checked(
        &mut self,
        id: ChangeId,
        applier: &mut dyn ChangeApplier,
        reader: &mut dyn ValueReader,
    ) -> Result<ChangeRecord, JournalError> {
        self.journal_mut()?.undo_checked(id, applier, reader)
    }

    fn redo(
        &mut self,
        id: ChangeId,
        applier: &mut dyn ChangeApplier,
    ) -> Result<ChangeRecord, JournalError> {
        self.journal_mut()?.redo(id, applier)
    }

    fn record_with_options(
        &mut self,
        change: NewChange,
        opts: RecordOptions,
    ) -> Result<ChangeRecord, JournalError> {
        Journal::record_with_options(self.journal_mut()?, change, opts)
    }

    fn uid(&self) -> Result<u64, JournalError> {
        Ok(self.journal()?.journal_uid())
    }

    fn read_only(&self) -> Result<bool, JournalError> {
        Ok(self.journal()?.is_read_only())
    }

    fn values_unavailable(&self, id: ChangeId) -> Result<Option<ProtectError>, JournalError> {
        self.journal()?.values_unavailable(id)
    }

    /// Never opens the journal (`None` until it is open).
    fn maintenance_problem(&self) -> Option<String> {
        match self.cell.get() {
            Some(Ok(j)) => j.maintenance_problem(),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opens_on_first_use_and_falls_back_to_read_only() {
        let dir = std::env::temp_dir()
            .join("op-journal-tests")
            .join(format!("lazy-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let cfg = JournalConfig {
            create_dir: true,
            ..JournalConfig::user()
        };
        let mut a = LazyJournal::new(&dir, cfg.clone());
        assert!(!dir.exists(), "constructing touches nothing");
        a.record(NewChange::irreversible("one")).unwrap();
        assert!(dir.exists());

        let mut b = LazyJournal::new(&dir, cfg.clone());
        assert_eq!(b.list().unwrap().len(), 1);
        assert!(b.journal().unwrap().is_read_only());
        assert_eq!(
            b.record(NewChange::irreversible("two")),
            Err(JournalError::ReadOnly)
        );
        drop(a);
        b.reset(cfg);
        b.record(NewChange::irreversible("two")).unwrap();
        assert_eq!(b.list().unwrap().len(), 2);
        // The type `Services::journal` holds.
        let boxed: Box<dyn Journal + Send> = Box::new(b);
        assert_eq!(boxed.list().unwrap().len(), 2);
        drop(boxed);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// An error like `op_win::Error`: `Display`, no data.
    #[derive(Debug)]
    struct OsError(&'static str);

    impl std::fmt::Display for OsError {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str(self.0)
        }
    }

    // Same shape as `op_win::protect::{seal_for_user, open_for_user}`.
    fn seal_for_user(plain: &[u8]) -> Result<Vec<u8>, OsError> {
        Ok(plain.iter().map(|b| b ^ 0xA5).collect())
    }

    fn open_for_user(sealed: &[u8]) -> Result<Vec<u8>, OsError> {
        if sealed.is_empty() {
            return Err(OsError("error 0x8007000d"));
        }
        Ok(sealed.iter().map(|b| b ^ 0xA5).collect())
    }

    /// The expression the app's `install_services` uses, with functions of
    /// `op_win::protect`'s shape: it must compile and seal.
    #[test]
    fn app_wiring_shape_compiles_and_seals() {
        use op_core::{ChangeOp, Scope, Value};
        let dir = std::env::temp_dir()
            .join("op-journal-tests")
            .join(format!("lazy-wiring-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let journal: std::sync::Arc<std::sync::Mutex<Box<dyn Journal + Send>>> =
            std::sync::Arc::new(std::sync::Mutex::new(Box::new(
                LazyJournal::new(
                    &dir,
                    JournalConfig {
                        create_dir: true,
                        ..JournalConfig::user()
                    },
                )
                .with_protector(std::sync::Arc::new(crate::FnProtector::new(
                    seal_for_user,
                    open_for_user,
                ))),
            )));
        let op = ChangeOp {
            area: "system.env".into(),
            key: "user:CONTOSO_TOKEN".into(),
            scope: Scope::User,
            before: Value::Absent,
            after: Value::Text("S:invented-wiring-value".into()),
        };
        let rec = journal
            .lock()
            .unwrap()
            .record(NewChange::reversible("Added", vec![op.clone()]))
            .unwrap();
        assert_eq!(journal.lock().unwrap().get(rec.id).unwrap().ops, [op]);
        drop(journal);
        for e in std::fs::read_dir(&dir).unwrap() {
            let bytes = std::fs::read(e.unwrap().path()).unwrap();
            assert!(!bytes.windows(8).any(|w| w == b"invented"));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
