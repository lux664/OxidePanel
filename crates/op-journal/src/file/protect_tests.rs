//! Tests for sealed (encrypted) journal values. Temporary directories and
//! invented values only; no system state.

use super::io::generation_path;
use super::*;
use crate::{FakeApplier, FakeProtector, FnProtector, ProtectError, StaleValue};
use op_core::{ChangeOp, Value};
use std::sync::atomic::{AtomicU64, Ordering};

/// A temporary directory removed on drop.
struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> TempDir {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir()
            .join("op-journal-protect-tests")
            .join(format!("{name}-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        TempDir(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[derive(Clone, Default)]
struct TestClock(std::sync::Arc<AtomicU64>);

impl TestClock {
    fn set(&self, ms: u64) {
        self.0.store(ms, Ordering::Relaxed);
    }
}

impl Clock for TestClock {
    fn now(&self) -> Timestamp {
        Timestamp(self.0.load(Ordering::Relaxed))
    }
}

fn int_op(key: &str, before: i64, after: i64) -> ChangeOp {
    ChangeOp {
        area: "test.area".into(),
        key: key.into(),
        scope: Scope::Machine,
        before: Value::Int(before),
        after: Value::Int(after),
    }
}

/// Every file in `dir`, sorted by name, with each journal header's random
/// uid and header checksum zeroed so two runs compare equal.
fn dir_bytes_masked(dir: &Path) -> Vec<(String, Vec<u8>)> {
    let mut out: Vec<(String, Vec<u8>)> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| {
            let e = e.unwrap();
            let name = e.file_name().to_string_lossy().into_owned();
            let mut bytes = std::fs::read(e.path()).unwrap();
            if bytes.starts_with(&format::MAGIC) && bytes.len() >= format::HEADER_LEN {
                bytes[24..32].fill(0);
                bytes[36..40].fill(0);
            }
            (name, bytes)
        })
        .collect();
    out.sort();
    out
}

/// The helper's kind of journal (machine scope, write-ahead, no
/// protector), driven through a fixed script.
fn helper_style_script(dir: &Path) {
    let clock = TestClock::default();
    clock.set(1_000);
    let cfg = JournalConfig {
        compact_slack_bytes: 1024,
        ..JournalConfig::machine()
    };
    let mut j = FileJournal::open_with_clock(dir, cfg.clone(), clock.clone()).unwrap();
    let ops = vec![int_op("x", 1, 2), int_op("y", 3, 4)];
    let mut fake = FakeApplier::default();
    for o in &ops {
        fake.values
            .insert((o.area.clone(), o.key.clone()), o.after.clone());
    }
    let pending = j
        .begin(
            NewChange::reversible("set x and y", ops.clone()),
            RecordOptions {
                ext: Some(b"S-1-5-21-invented|kind|payload-1.bin".to_vec()),
                ..RecordOptions::default()
            },
        )
        .unwrap();
    clock.set(2_000);
    j.commit(pending.id).unwrap();
    let other = j
        .begin(
            NewChange::irreversible("uninstall"),
            RecordOptions {
                area: Some("apps.uninstall".into()),
                ..RecordOptions::default()
            },
        )
        .unwrap();
    j.abort(other.id, "refused").unwrap();
    for i in 0..12 {
        clock.set(3_000 + i);
        j.undo(pending.id, &mut fake).unwrap();
        j.redo(pending.id, &mut fake).unwrap();
    }
    j.record_with(
        NewChange::reversible("text", vec![text_op("t", "invented-plain-a")]),
        RecordOptions::default(),
    )
    .unwrap();
    drop(j);
    let j = FileJournal::open_with_clock(dir, cfg, clock).unwrap();
    drop(j);
}

fn text_op(key: &str, after: &str) -> ChangeOp {
    ChangeOp {
        area: "test.env".into(),
        key: key.into(),
        scope: Scope::User,
        before: Value::Absent,
        after: Value::Text(after.into()),
    }
}

/// The bytes an unprotected (helper-style) journal writes, pinned before
/// sealing existed: protection must not change a single one.
#[test]
fn unprotected_journal_bytes_are_unchanged() {
    let dir = TempDir::new("helper-bytes");
    helper_style_script(dir.path());
    let files = dir_bytes_masked(dir.path());
    let names: Vec<&str> = files.iter().map(|(n, _)| n.as_str()).collect();
    let all: Vec<u8> = files.iter().flat_map(|(_, b)| b.clone()).collect();
    let fingerprint = format!(
        "{names:?} len={} crc={:08x}",
        all.len(),
        format::crc32(&all)
    );
    assert_eq!(
        fingerprint,
        r#"["journal-0000000000000002.oxj", "journal.lock"] len=1185 crc=0105beb0"#
    );
}

// ---------------------------------------------------------------- sealing

/// Invented values. Each is searched for in every file the journal leaves.
const OLD: &str = "invented-old-key-4f1c2a9e";
const NEW: &str = "invented-new-key-8b7d3e60";
const EXT: &[u8] = b"invented-ext-bytes-55aa33";

fn needles() -> Vec<Vec<u8>> {
    let utf16 = |s: &str| s.encode_utf16().flat_map(u16::to_le_bytes).collect();
    vec![
        OLD.as_bytes().to_vec(),
        NEW.as_bytes().to_vec(),
        EXT.to_vec(),
        // Fragments, in case a value were split or re-encoded.
        OLD.as_bytes()[8..20].to_vec(),
        NEW.as_bytes()[8..20].to_vec(),
        utf16(OLD),
        utf16(NEW),
    ]
}

/// Fails if any file in `dir` (whatever its name) holds a value.
fn assert_no_plain_value(dir: &Path, when: &str) {
    let mut files = 0;
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.file_name() == Some(std::ffi::OsStr::new(io::LOCK_FILE)) {
            // Locked while a writer is open; never written to.
            assert_eq!(std::fs::metadata(&path).unwrap().len(), 0);
            continue;
        }
        let bytes = std::fs::read(&path).unwrap();
        files += 1;
        for n in needles() {
            assert!(
                !bytes.windows(n.len()).any(|w| w == n.as_slice()),
                "{when}: a plain value is in {}",
                path.display()
            );
        }
    }
    assert!(files > 0);
}

fn contains_value(dir: &Path) -> bool {
    std::fs::read_dir(dir).unwrap().any(|e| {
        let bytes = std::fs::read(e.unwrap().path()).unwrap_or_default();
        bytes.windows(OLD.len()).any(|w| w == OLD.as_bytes())
    })
}

fn env_op(key: &str, before: Value, after: Value) -> ChangeOp {
    ChangeOp {
        area: "system.env".into(),
        key: key.into(),
        scope: Scope::User,
        before,
        after,
    }
}

fn secret_ops() -> Vec<ChangeOp> {
    vec![
        env_op(
            "user:CONTOSO_API_KEY",
            Value::Text(format!("S:{OLD}")),
            Value::Text(format!("S:{NEW}")),
        ),
        env_op("user:FABRIKAM_COUNT", Value::Absent, Value::Int(42)),
    ]
}

fn fake_after(ops: &[ChangeOp]) -> FakeApplier {
    let mut fake = FakeApplier::default();
    for o in ops {
        fake.values
            .insert((o.area.clone(), o.key.clone()), o.after.clone());
    }
    fake
}

fn value_of(fake: &FakeApplier, key: &str) -> Value {
    fake.values
        .get(&("system.env".to_string(), key.to_string()))
        .cloned()
        .unwrap_or(Value::Absent)
}

fn user_cfg() -> JournalConfig {
    JournalConfig {
        create_dir: true,
        ..JournalConfig::user()
    }
}

fn open_with(dir: &Path, p: &Arc<FakeProtector>) -> FileJournal<TestClock> {
    let p: Arc<dyn Protector> = p.clone();
    FileJournal::open_protected_with_clock(dir, user_cfg(), TestClock::default(), p).unwrap()
}

fn open_plain(dir: &Path) -> FileJournal<TestClock> {
    FileJournal::open_with_clock(dir, user_cfg(), TestClock::default()).unwrap()
}

fn record_secret(j: &mut FileJournal<TestClock>) -> ChangeId {
    j.record_with(
        NewChange::reversible("Changed user variable CONTOSO_API_KEY", secret_ops()),
        RecordOptions {
            ext: Some(EXT.to_vec()),
            ..RecordOptions::default()
        },
    )
    .unwrap()
    .id
}

fn live(j: &FileJournal<TestClock>) -> PathBuf {
    generation_path(j.dir(), j.header.generation)
}

fn frame_kinds(path: &Path) -> Vec<u16> {
    let bytes = std::fs::read(path).unwrap();
    let mut pos = format::HEADER_LEN;
    let mut kinds = Vec::new();
    while pos < bytes.len() {
        let f = format::parse_frame(&bytes, pos).unwrap();
        kinds.push(f.kind);
        pos = f.end;
    }
    kinds
}

#[test]
fn sealed_kinds_are_not_ignorable() {
    // An older build must refuse these rather than read placeholders.
    assert_eq!(format::KIND_SEALED_SNAPSHOT & KIND_IGNORABLE, 0);
    assert_eq!(format::KIND_SEALED_RECORD & KIND_IGNORABLE, 0);
    assert_eq!(FORMAT_VERSION, 1);
}

#[test]
fn sealed_journal_round_trips_and_never_writes_a_value() {
    let dir = TempDir::new("sealed-round-trip");
    let key = Arc::new(FakeProtector::new(1));
    let mut j = open_with(dir.path(), &key);
    let id = record_secret(&mut j);
    let plain = j
        .record_with(
            NewChange::irreversible("Uninstalled Contoso"),
            RecordOptions::default(),
        )
        .unwrap()
        .id;
    assert_no_plain_value(dir.path(), "after record");
    let kinds = frame_kinds(&live(&j));
    assert!(kinds.contains(&format::KIND_SEALED_RECORD), "{kinds:?}");
    assert!(kinds.contains(&KIND_RECORD), "nothing to hide stays plain");

    // Undo and redo use the real values.
    let ops = secret_ops();
    let mut fake = fake_after(&ops);
    j.undo(id, &mut fake).unwrap();
    assert_eq!(
        value_of(&fake, "user:CONTOSO_API_KEY"),
        Value::Text(format!("S:{OLD}"))
    );
    assert_eq!(value_of(&fake, "user:FABRIKAM_COUNT"), Value::Absent);
    j.redo(id, &mut fake).unwrap();
    assert_eq!(
        value_of(&fake, "user:CONTOSO_API_KEY"),
        Value::Text(format!("S:{NEW}"))
    );
    assert_no_plain_value(dir.path(), "after undo and redo");

    // Compaction writes the cached seal again instead of sealing anew.
    let seals = key.seals.load(Ordering::Relaxed);
    let generation = j.header.generation;
    j.compact().unwrap();
    assert_eq!(j.header.generation, generation + 1);
    assert_eq!(key.seals.load(Ordering::Relaxed), seals);
    assert_no_plain_value(dir.path(), "after compaction");
    let kinds = frame_kinds(&live(&j));
    assert!(kinds.contains(&format::KIND_SEALED_SNAPSHOT), "{kinds:?}");
    let before = j.entry(id).unwrap();
    assert_eq!(before.ext.as_deref(), Some(EXT));
    drop(j);

    // Reload: same entries, values and ext back, undo still works.
    let mut j = open_with(dir.path(), &key);
    assert_eq!(j.entry(id).unwrap(), before);
    assert_eq!(j.values_unavailable(id).unwrap(), None);
    assert!(j.entry(plain).is_ok());
    j.undo(id, &mut fake).unwrap();
    assert_eq!(
        value_of(&fake, "user:CONTOSO_API_KEY"),
        Value::Text(format!("S:{OLD}"))
    );
    drop(j);
    assert_no_plain_value(dir.path(), "after reload and undo");

    // A read-only view with the key opens the values too.
    let p: Arc<dyn Protector> = key.clone();
    let ro = FileJournal::open_read_only_protected(dir.path(), p).unwrap();
    assert_eq!(ro.entry(id).unwrap().ops, secret_ops());
}

#[test]
fn version_1_plain_journal_is_rewritten_sealed_with_no_plain_copy_left() {
    let dir = TempDir::new("migrate");
    // A journal from before protection, with leftovers of every kind a
    // store writes: a superseded generation, an unfinished newer one, and
    // a salvage copy.
    let mut j = open_plain(dir.path());
    let id = record_secret(&mut j);
    let mut fake = fake_after(&secret_ops());
    j.undo(id, &mut fake).unwrap();
    let before = j.entry(id).unwrap();
    let gen_before = j.header.generation;
    let path = live(&j);
    drop(j);
    assert!(contains_value(dir.path()), "the fixture holds plain values");
    let old_copy = generation_path(dir.path(), gen_before - 1);
    std::fs::copy(&path, &old_copy).unwrap();
    // A compaction cut short: header and a plain snapshot frame, no seal.
    let bytes = std::fs::read(&path).unwrap();
    let mut unfinished = format::encode_header(Scope::User, gen_before + 5, 1);
    unfinished.extend(format::encode_frame(
        KIND_SNAPSHOT,
        0,
        &format::encode(&DiskEntry::from(&before)),
    ));
    std::fs::write(generation_path(dir.path(), gen_before + 5), &unfinished).unwrap();
    let mut damaged = path.clone().into_os_string();
    damaged.push(".damaged");
    std::fs::copy(&path, &damaged).unwrap();

    let key = Arc::new(FakeProtector::new(1));
    let mut j = open_with(dir.path(), &key);
    assert!(j.header.generation > gen_before);
    assert_eq!(j.entry(id).unwrap(), before, "nothing lost");
    assert_no_plain_value(dir.path(), "after migration");
    assert_eq!(list_generations(dir.path()).unwrap(), [j.header.generation]);
    assert!(with_suffix(&path, ".damaged-sealed").exists());
    assert!(!PathBuf::from(&damaged).exists());
    assert!(
        j.open_report().removed_files.iter().any(|f| f == &path),
        "{:?}",
        j.open_report()
    );
    // Redo after the migration uses the opened values.
    j.redo(id, &mut fake).unwrap();
    assert_eq!(
        value_of(&fake, "user:CONTOSO_API_KEY"),
        Value::Text(format!("S:{NEW}"))
    );
    drop(j);
    assert_no_plain_value(dir.path(), "after redo");
    // And the sealed salvage copy opens to the original file.
    let sealed_copy = std::fs::read(with_suffix(&path, ".damaged-sealed")).unwrap();
    assert_eq!(key.open(&sealed_copy).unwrap(), bytes);
}

#[test]
fn migration_that_cannot_seal_fails_and_leaves_the_files_alone() {
    let dir = TempDir::new("migrate-fail");
    let mut j = open_plain(dir.path());
    record_secret(&mut j);
    drop(j);
    let snapshot = dir_bytes_masked(dir.path());
    let key = Arc::new(FakeProtector::new(1));
    key.fail_seal.store(true, Ordering::Relaxed);
    let p: Arc<dyn Protector> = key.clone();
    let err = FileJournal::open_protected(dir.path(), user_cfg(), p).unwrap_err();
    let text = format!("{err} {err:?}");
    assert!(text.contains("could not be encrypted"), "{text}");
    assert_eq!(dir_bytes_masked(dir.path()), snapshot, "untouched");
}

#[test]
fn a_failed_seal_records_nothing_and_never_writes_plain() {
    let dir = TempDir::new("seal-fail");
    let key = Arc::new(FakeProtector::new(1));
    let mut j = open_with(dir.path(), &key);
    let first = record_secret(&mut j);
    let len = std::fs::metadata(live(&j)).unwrap().len();
    key.fail_seal.store(true, Ordering::Relaxed);
    let err = j
        .record_with(
            NewChange::reversible("Changed user variable X", secret_ops()),
            RecordOptions::default(),
        )
        .unwrap_err();
    assert!(matches!(err, JournalError::Storage(_)), "{err:?}");
    assert_eq!(std::fs::metadata(live(&j)).unwrap().len(), len);
    // A compaction reuses the seals it has, so it needs no new one.
    j.compact().unwrap();
    assert_no_plain_value(dir.path(), "after failed seal");
    key.fail_seal.store(false, Ordering::Relaxed);
    // The id was not used up, and its seal belongs to the new change.
    let other = vec![env_op(
        "user:OTHER",
        Value::Absent,
        Value::Text("S:x".into()),
    )];
    let next = j
        .record_with(
            NewChange::reversible("Added user variable OTHER", other.clone()),
            RecordOptions::default(),
        )
        .unwrap()
        .id;
    assert_eq!(next.0, first.0 + 1);
    drop(j);
    let j = open_with(dir.path(), &key);
    assert_eq!(j.entry(next).unwrap().ops, other);
    assert_eq!(j.entry(first).unwrap().ops, secret_ops());
}

#[test]
fn values_that_cannot_be_opened_stay_listed_and_are_never_applied() {
    let dir = TempDir::new("locked");
    let mine = Arc::new(FakeProtector::new(1));
    let mut j = open_with(dir.path(), &mine);
    let id = record_secret(&mut j);
    let undone = record_secret(&mut j);
    let mut fake = fake_after(&secret_ops());
    j.undo(undone, &mut fake).unwrap();
    let plain = j
        .record_with(
            NewChange::irreversible("Uninstalled Contoso"),
            RecordOptions::default(),
        )
        .unwrap()
        .id;
    let original = j.entry(id).unwrap();
    drop(j);

    // Another account's key (a copied journal): everything is listed, the
    // readable fields intact, but nothing can be undone or redone.
    let other = Arc::new(FakeProtector::new(2));
    let mut j = open_with(dir.path(), &other);
    let page = j.query(&Query::default()).unwrap();
    assert_eq!(page.entries.len(), 3);
    let e = j.entry(id).unwrap();
    assert_eq!(e.description, original.description);
    assert_eq!(e.timestamp, original.timestamp);
    assert_eq!(e.status, original.status);
    assert_eq!(
        e.ops
            .iter()
            .map(|o| (&o.area, &o.key, o.scope))
            .collect::<Vec<_>>(),
        original
            .ops
            .iter()
            .map(|o| (&o.area, &o.key, o.scope))
            .collect::<Vec<_>>()
    );
    assert!(
        e.ops
            .iter()
            .all(|o| o.before == Value::Absent && o.after == Value::Absent)
    );
    assert_eq!(e.ext, None);
    assert!(!e.can_undo() && !e.can_redo());
    assert!(!j.entry(undone).unwrap().can_redo());
    let reason = j.values_unavailable(id).unwrap().unwrap();
    assert!(matches!(reason, ProtectError::CannotOpen(_)));
    assert_eq!(j.values_unavailable(plain).unwrap(), None);

    let len = std::fs::metadata(live(&j)).unwrap().len();
    let mut applier = FakeApplier::default();
    let mut reader = FakeApplier::default();
    let err = j.undo(id, &mut applier).unwrap_err();
    assert!(
        matches!(err, JournalError::ValuesUnavailable { .. }),
        "{err:?}"
    );
    assert!(err.to_string().contains("another account"), "{err}");
    assert!(matches!(
        j.undo_checked(id, &mut applier, &mut reader),
        Err(JournalError::ValuesUnavailable { .. })
    ));
    assert!(matches!(
        j.redo(undone, &mut applier),
        Err(JournalError::ValuesUnavailable { .. })
    ));
    assert!(applier.log.is_empty(), "nothing was applied");
    assert_eq!(
        std::fs::metadata(live(&j)).unwrap().len(),
        len,
        "nor written"
    );

    // New changes still work, and a compaction keeps the locked entries'
    // sealed values exactly.
    let new = record_secret(&mut j);
    j.compact().unwrap();
    assert_no_plain_value(dir.path(), "after compaction with another key");
    drop(j);

    // Back with the right key, nothing was lost.
    let j = open_with(dir.path(), &mine);
    assert_eq!(j.entry(id).unwrap(), original);
    assert!(j.entry(id).unwrap().can_undo());
    assert!(j.entry(undone).unwrap().can_redo());
    assert!(
        j.values_unavailable(new).unwrap().is_some(),
        "sealed by key 2"
    );
}

#[test]
fn damaged_seal_or_failing_key_is_reported_per_entry() {
    let dir = TempDir::new("damaged-blob");
    let key = Arc::new(FakeProtector::new(1));
    let mut j = open_with(dir.path(), &key);
    let id = record_secret(&mut j);
    drop(j);
    key.fail_open.store(true, Ordering::Relaxed);
    let j = open_with(dir.path(), &key);
    assert!(matches!(
        j.values_unavailable(id).unwrap(),
        Some(ProtectError::CannotOpen(_))
    ));
    drop(j);
    key.fail_open.store(false, Ordering::Relaxed);

    // A blob that opens but does not match the change (a bad protector,
    // or tampering that kept the checksum) is refused, not misapplied.
    let lying = FnProtector::new(
        |b: &[u8]| -> Result<Vec<u8>, String> { Ok(b.to_vec()) },
        |_: &[u8]| -> Result<Vec<u8>, String> { Ok(vec![0xFF; 3]) },
    );
    let p: Arc<dyn Protector> = Arc::new(lying);
    let j = FileJournal::open_protected_with_clock(dir.path(), user_cfg(), TestClock::default(), p)
        .unwrap();
    assert!(matches!(
        j.values_unavailable(id).unwrap(),
        Some(ProtectError::CannotOpen(_))
    ));
    drop(j);

    // Without any key.
    let j = open_plain(dir.path());
    assert_eq!(j.values_unavailable(id).unwrap(), Some(ProtectError::NoKey));
    assert!(!j.entry(id).unwrap().can_undo());
}

#[test]
fn salvage_of_a_sealed_journal_keeps_only_a_sealed_copy() {
    let dir = TempDir::new("salvage");
    let key = Arc::new(FakeProtector::new(1));
    let mut j = open_with(dir.path(), &key);
    let a = record_secret(&mut j);
    let b = record_secret(&mut j);
    let c = record_secret(&mut j);
    let path = live(&j);
    drop(j);
    // Damage the middle record's payload.
    let mut bytes = std::fs::read(&path).unwrap();
    let mut pos = format::HEADER_LEN;
    let mut starts = Vec::new();
    while pos < bytes.len() {
        let f = format::parse_frame(&bytes, pos).unwrap();
        starts.push(f.payload_start);
        pos = f.end;
    }
    let target = starts[starts.len() - 2] + 4;
    bytes[target] ^= 0xFF;
    std::fs::write(&path, &bytes).unwrap();
    let p: Arc<dyn Protector> = key.clone();
    let cfg = JournalConfig {
        on_corruption: CorruptionPolicy::Salvage,
        ..user_cfg()
    };
    let j =
        FileJournal::open_protected_with_clock(dir.path(), cfg, TestClock::default(), p).unwrap();
    let salvage = j.open_report().salvage.clone().unwrap();
    assert!(
        salvage
            .damaged_file
            .to_string_lossy()
            .ends_with(".oxj.damaged-sealed")
    );
    assert!(j.entry(a).is_ok() && j.entry(c).is_ok());
    assert!(j.entry(b).is_err());
    assert_eq!(j.entry(a).unwrap().ops, secret_ops());
    drop(j);
    assert_no_plain_value(dir.path(), "after salvage");
}

#[test]
fn lazy_journal_keeps_its_protector_for_writer_reader_and_reset() {
    let dir = TempDir::new("lazy");
    let key = Arc::new(FakeProtector::new(1));
    let p: Arc<dyn Protector> = key.clone();
    let mut a = crate::LazyJournal::new(dir.path(), user_cfg()).with_protector(p.clone());
    let rec = a
        .record_with_options(
            NewChange::reversible("Changed user variable K", secret_ops()),
            RecordOptions::default(),
        )
        .unwrap();
    assert_no_plain_value(dir.path(), "lazy writer");
    // A second window gets a read-only view that still opens the values.
    let mut b = crate::LazyJournal::new(dir.path(), user_cfg()).with_protector(p);
    assert!(b.read_only().unwrap());
    assert_eq!(b.get(rec.id).unwrap().ops, secret_ops());
    assert_eq!(b.values_unavailable(rec.id).unwrap(), None);
    drop(a);
    b.reset(user_cfg());
    assert!(!b.read_only().unwrap());
    assert_eq!(b.get(rec.id).unwrap().ops, secret_ops());
    let dbg = format!("{b:?}");
    assert!(dbg.contains("protected: true"), "{dbg}");
}

#[test]
fn errors_and_debug_output_never_show_a_value() {
    let dir = TempDir::new("debug");
    let key = Arc::new(FakeProtector::new(1));
    let mut j = open_with(dir.path(), &key);
    let id = record_secret(&mut j);
    // A stale value carries both values in memory.
    let mut applier = fake_after(&secret_ops());
    applier.values.insert(
        ("system.env".into(), "user:CONTOSO_API_KEY".into()),
        Value::Text(format!("S:{OLD}-changed")),
    );
    let mut reader = FakeApplier {
        values: applier.values.clone(),
        ..FakeApplier::default()
    };
    let stale = j.undo_checked(id, &mut applier, &mut reader).unwrap_err();
    assert!(matches!(stale, JournalError::StateChanged { .. }));
    let mut texts = vec![
        format!("{stale} {stale:?}"),
        format!("{j:?}"),
        format!("{:?}", j.sealed),
        format!("{:?}", j.open_report()),
        format!(
            "{:?}",
            StaleValue {
                area: "a".into(),
                key: "k".into(),
                expected: Value::Text(OLD.into()),
                actual: Some(Value::Text(NEW.into())),
            }
        ),
    ];
    let sealed = j.sealed.get(&id.0).unwrap().clone();
    let disk = format::DiskSealedEntry {
        entry: clear_part(&j.entry(id).unwrap(), Reversibility::Reversible),
        sealed: sealed.blob.clone(),
    };
    texts.push(format!("{disk:?}"));
    drop(j);
    let other = Arc::new(FakeProtector::new(9));
    let mut j = open_with(dir.path(), &other);
    let locked = j.undo(id, &mut FakeApplier::default()).unwrap_err();
    texts.push(format!("{locked} {locked:?}"));
    texts.push(format!("{:?}", j.values_unavailable(id)));
    texts.push(format!("{:?}", j.sealed));
    for t in &texts {
        for n in [OLD, NEW, "invented-ext"] {
            assert!(!t.contains(n), "a value in: {t}");
        }
        assert!(!t.contains("FAKE"), "a blob in: {t}");
    }
}

#[test]
fn golden_bytes_sealed_entry() {
    // The sealed frame payload is part of the format: pin it.
    let entry = JournalEntry {
        id: ChangeId(7),
        timestamp: Timestamp(1_700_000_000_000),
        description: "Set K".into(),
        reversibility: Reversibility::Reversible,
        ops: vec![env_op("user:K", Value::Text("a".into()), Value::Absent)],
        scope: Scope::User,
        area: None,
        ext: Some(vec![0xAB]),
        status: EntryStatus::Applied,
        in_flight: None,
        history: Vec::new(),
    };
    let p = FakeProtector::new(3);
    let blob = seal_entry(&entry, &p).unwrap();
    // Bound to the entry: magic, id 7, one key ("system.env", "user:K"),
    // then the values as before.
    assert_eq!(
        hex(&p.open(&blob).unwrap()),
        "00ff4f4207010a73797374656d2e656e7606757365723a4b01040161000101ab"
    );
    // The first sealing builds sealed the bare values: still read.
    let legacy_plain = hex_bytes("01040161000101ab");
    let (secret, bound) = read_secret(&legacy_plain, &entry).unwrap();
    assert!(!bound);
    assert_eq!(hex(&format::encode(&secret)), "01040161000101ab");
    let legacy = format::DiskSealedEntry {
        entry: clear_part(&entry, Reversibility::Reversible),
        sealed: p.seal(&legacy_plain).unwrap(),
    };
    let (opened, sealed) = open_sealed(legacy, Some(&p));
    assert_eq!(opened.ops, entry.ops);
    assert_eq!(opened.ext, entry.ext);
    assert!(!sealed.keep(), "an unbound blob is sealed again");
    let payload = format::encode(&format::DiskSealedEntry {
        entry: clear_part(&entry, Reversibility::Reversible),
        sealed: vec![0xEE, 0xFF],
    });
    assert_eq!(
        hex(&payload),
        "0780d095ffbc3105536574204b01000000010a73797374656d2e656e7606757365723a4b00000001000002eeff"
    );
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn hex_bytes(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

#[test]
fn a_blob_moved_to_another_entry_does_not_open_there() {
    let dir = TempDir::new("moved-blob");
    let key = Arc::new(FakeProtector::new(1));
    let mut j = open_with(dir.path(), &key);
    let a = record_secret(&mut j);
    let b = j
        .record_with(
            // The same number of ops as A: only the binding tells them apart.
            NewChange::reversible(
                "Changed user variables OTHER and MORE",
                vec![
                    env_op("user:OTHER", Value::Absent, Value::Text("x".into())),
                    env_op("user:MORE", Value::Absent, Value::Int(1)),
                ],
            ),
            RecordOptions::default(),
        )
        .unwrap()
        .id;
    let ops_b = j.entry(b).unwrap().ops;
    let path = live(&j);
    drop(j);
    // Someone who can write the folder (but not decrypt) gives entry B
    // entry A's blob and fixes the checksums.
    let bytes = std::fs::read(&path).unwrap();
    let mut frames = Vec::new();
    let mut pos = format::HEADER_LEN;
    while pos < bytes.len() {
        let f = format::parse_frame(&bytes, pos).unwrap();
        frames.push((f.kind, f.seq, bytes[f.payload_start..f.end].to_vec()));
        pos = f.end;
    }
    let sealed_of = |f: &(u16, u64, Vec<u8>)| {
        (f.0 == format::KIND_SEALED_RECORD)
            .then(|| format::decode::<format::DiskSealedEntry>(&f.2).unwrap())
    };
    let blob_a = frames
        .iter()
        .filter_map(sealed_of)
        .find(|d| d.entry.id == a.0)
        .unwrap()
        .sealed;
    let mut out = bytes[..format::HEADER_LEN].to_vec();
    for f in &frames {
        let payload = match sealed_of(f) {
            Some(mut d) if d.entry.id == b.0 => {
                d.sealed = blob_a.clone();
                format::encode(&d)
            }
            _ => f.2.clone(),
        };
        out.extend(format::encode_frame(f.0, f.1, &payload));
    }
    std::fs::write(&path, out).unwrap();
    let j = open_with(dir.path(), &key);
    assert_eq!(j.entry(a).unwrap().ops, secret_ops());
    let reason = j.values_unavailable(b).unwrap().expect("B is locked");
    assert_eq!(reason, ProtectError::NotThisChange);
    assert!(
        reason.to_string().contains("do not belong to this change"),
        "{reason}"
    );
    let ops = j.entry(b).unwrap().ops;
    assert!(
        ops.iter()
            .all(|o| o.before == Value::Absent && o.after == Value::Absent)
    );
    assert_ne!(ops, ops_b);
    assert!(!j.entry(b).unwrap().can_undo());
}

#[test]
fn a_blob_from_the_first_sealing_build_opens_and_is_sealed_again_bound() {
    let dir = TempDir::new("legacy-blob");
    let key = Arc::new(FakeProtector::new(1));
    let mut j = open_with(dir.path(), &key);
    let id = record_secret(&mut j);
    let e = j.entry(id).unwrap();
    let path = live(&j);
    drop(j);
    // The file as the first sealing build wrote it: no bound-only marker,
    // and the blob holds the bare values, no binding.
    rewrite_frames(&path, |kind, payload| match kind {
        format::KIND_BOUND_ONLY => None,
        format::KIND_SEALED_RECORD => Some(with_blob(payload, &key, &legacy_plain(&e))),
        _ => Some(payload.to_vec()),
    });
    let p: Arc<dyn Protector> = key.clone();
    let view = FileJournal::open_read_only_protected(dir.path(), p).unwrap();
    assert_eq!(view.entry(id).unwrap().ops, secret_ops());
    drop(view);
    // The writer open migrates: sealed again bound, under the marker.
    let j = open_with(dir.path(), &key);
    assert_eq!(j.entry(id).unwrap().ops, secret_ops());
    assert_ne!(live(&j), path, "rewritten with a bound blob");
    assert_eq!(frame_kinds(&live(&j))[0], format::KIND_BOUND_ONLY);
    let blob = &j.sealed.get(&id.0).unwrap().blob;
    assert!(
        key.open(blob)
            .unwrap()
            .starts_with(&format::BOUND_SECRET_MAGIC)
    );
    let path = live(&j);
    drop(j);
    assert_no_plain_value(dir.path(), "after sealing again bound");
    // From then on the same unbound blob is refused (the rewritten
    // generation holds the entry as a snapshot).
    rewrite_frames(&path, |kind, payload| match kind {
        format::KIND_SEALED_SNAPSHOT => Some(with_blob(payload, &key, &legacy_plain(&e))),
        _ => Some(payload.to_vec()),
    });
    let j = open_with(dir.path(), &key);
    assert_eq!(
        j.values_unavailable(id).unwrap(),
        Some(ProtectError::NotThisChange)
    );
}

/// The values of `e` as the first sealing build sealed them: bare, with
/// no binding to the entry.
fn legacy_plain(e: &JournalEntry) -> Vec<u8> {
    format::encode(&format::DiskSecret {
        ops: e
            .ops
            .iter()
            .map(|o| format::DiskSecretOp {
                before: (&o.before).into(),
                after: (&o.after).into(),
            })
            .collect(),
        ext: e.ext.clone(),
    })
}

/// A sealed-record payload with its blob replaced by `plain`, sealed.
fn with_blob(payload: &[u8], key: &FakeProtector, plain: &[u8]) -> Vec<u8> {
    let mut d = format::decode::<format::DiskSealedEntry>(payload).unwrap();
    d.sealed = key.seal(plain).unwrap();
    format::encode(&d)
}

/// Rewrites a journal file frame by frame, as someone who can write the
/// folder (but not decrypt) could: `edit` gives each frame's new payload,
/// or `None` to drop it. Sequence numbers and checksums are made right.
fn rewrite_frames(path: &Path, mut edit: impl FnMut(u16, &[u8]) -> Option<Vec<u8>>) {
    let bytes = std::fs::read(path).unwrap();
    let mut out = bytes[..format::HEADER_LEN].to_vec();
    let mut pos = format::HEADER_LEN;
    let mut seq = 0;
    while pos < bytes.len() {
        let f = format::parse_frame(&bytes, pos).unwrap();
        if let Some(payload) = edit(f.kind, &bytes[f.payload_start..f.end]) {
            out.extend(format::encode_frame(f.kind, seq, &payload));
            seq += 1;
        }
        pos = f.end;
    }
    std::fs::write(path, out).unwrap();
}

#[test]
fn an_unbound_blob_is_refused_once_the_journal_holds_bound_ones() {
    // The marker as written (listing nothing), and one listing only A.
    for listing_a in [false, true] {
        let dir = TempDir::new("unbound-refused");
        let key = Arc::new(FakeProtector::new(1));
        let mut j = open_with(dir.path(), &key);
        let a = record_secret(&mut j);
        let b = record_secret(&mut j);
        // Same op count as A: only the binding tells them apart.
        let e_a = j.entry(a).unwrap();
        let path = live(&j);
        drop(j);
        // An unbound blob (from a backup of the first build, say) of A's
        // values, given to B, which the marker does not list.
        rewrite_frames(&path, |kind, payload| match kind {
            format::KIND_BOUND_ONLY if listing_a => Some(format::encode_bound_only(&[a.0])),
            format::KIND_SEALED_RECORD
                if format::decode::<format::DiskSealedEntry>(payload)
                    .unwrap()
                    .entry
                    .id
                    == b.0 =>
            {
                Some(with_blob(payload, &key, &legacy_plain(&e_a)))
            }
            _ => Some(payload.to_vec()),
        });
        for _ in 0..2 {
            // Refused at the first open and after its rewrite alike.
            let j = open_with(dir.path(), &key);
            assert_eq!(j.entry(a).unwrap().ops, secret_ops());
            assert_eq!(
                j.values_unavailable(b).unwrap(),
                Some(ProtectError::NotThisChange),
                "listing_a={listing_a}"
            );
            let e = j.entry(b).unwrap();
            assert!(
                e.ops
                    .iter()
                    .all(|o| o.before == Value::Absent && o.after == Value::Absent)
            );
            assert_eq!(e.ext, None);
            assert!(!e.can_undo());
            assert_eq!(frame_kinds(&live(&j))[0], format::KIND_BOUND_ONLY);
        }
    }
}

#[test]
fn scrub_overwrites_before_deleting_and_a_cut_short_scrub_is_finished() {
    let dir = TempDir::new("scrub");
    let file = dir.path().join("journal-0000000000000009.oxj");
    std::fs::write(&file, format!("{OLD}{NEW}")).unwrap();
    io::zero_file(&file).unwrap();
    let bytes = std::fs::read(&file).unwrap();
    assert_eq!(bytes.len(), OLD.len() + NEW.len());
    assert!(bytes.iter().all(|&b| b == 0), "zeroed in place");
    std::fs::write(&file, OLD).unwrap();
    io::scrub_and_remove(&file).unwrap();
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);

    // A journal next to a scrub that was cut short (renamed, zeroed or
    // not, never deleted): the open is not disturbed and finishes it.
    let key = Arc::new(FakeProtector::new(1));
    let mut j = open_with(dir.path(), &key);
    let id = record_secret(&mut j);
    drop(j);
    let leftover = dir.path().join("journal-0000000000000099.oxj.scrub");
    std::fs::write(&leftover, OLD).unwrap();
    let zeroed = dir.path().join("journal-0000000000000098.oxj.scrub");
    std::fs::write(&zeroed, [0u8; 64]).unwrap();
    let j = open_with(dir.path(), &key);
    assert_eq!(j.entry(id).unwrap().ops, secret_ops());
    assert!(!leftover.exists() && !zeroed.exists());
    drop(j);
    assert_no_plain_value(dir.path(), "after finishing scrubs");
}

#[test]
fn salvage_of_a_plain_journal_with_a_key_leaves_nothing_plain() {
    let dir = TempDir::new("salvage-plain");
    let mut j = open_plain(dir.path());
    let a = record_secret(&mut j);
    let b = record_secret(&mut j);
    let c = record_secret(&mut j);
    let path = live(&j);
    drop(j);
    let mut bytes = std::fs::read(&path).unwrap();
    let mut pos = format::HEADER_LEN;
    let mut starts = Vec::new();
    while pos < bytes.len() {
        let f = format::parse_frame(&bytes, pos).unwrap();
        starts.push(f.payload_start);
        pos = f.end;
    }
    bytes[starts[starts.len() - 2] + 4] ^= 0xFF;
    std::fs::write(&path, &bytes).unwrap();
    assert!(contains_value(dir.path()));
    let key = Arc::new(FakeProtector::new(1));
    let p: Arc<dyn Protector> = key.clone();
    let cfg = JournalConfig {
        on_corruption: CorruptionPolicy::Salvage,
        ..user_cfg()
    };
    let j =
        FileJournal::open_protected_with_clock(dir.path(), cfg, TestClock::default(), p).unwrap();
    assert!(j.entry(a).is_ok() && j.entry(c).is_ok() && j.entry(b).is_err());
    assert_eq!(j.entry(c).unwrap().ops, secret_ops());
    let copy = j.open_report().salvage.clone().unwrap().damaged_file;
    drop(j);
    assert_no_plain_value(dir.path(), "after salvaging a plain journal");
    assert_eq!(key.open(&std::fs::read(copy).unwrap()).unwrap(), bytes);
}

// ---------------------------------------------------------------- cleanup
// The review's scenarios: files another program holds open, odd side files,
// a reader during an erase, a torn plain tail.

/// Holds `path` open the way another program might. `share`: the
/// `FILE_SHARE_*` bits it allows (1 read, 2 write, 4 delete): 3 refuses a
/// rename or delete but lets the file be overwritten; 0 refuses everything.
#[cfg(windows)]
fn hold(path: &Path, share: u32) -> std::fs::File {
    use std::os::windows::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .read(true)
        .share_mode(share)
        .open(path)
        .unwrap()
}

fn has_needle(text: &str) -> bool {
    needles()
        .iter()
        .any(|n| text.as_bytes().windows(n.len()).any(|w| w == n.as_slice()))
}

#[cfg(windows)]
#[test]
fn a_refused_rename_leaves_the_file_whole_and_the_next_open_retries() {
    let dir = TempDir::new("refused-rename");
    let key = Arc::new(FakeProtector::new(1));
    let mut j = open_with(dir.path(), &key);
    let id = record_secret(&mut j);
    let generation = j.header.generation;
    drop(j);
    // An unfinished newer generation (header only), held by another
    // program without delete sharing: it can be neither renamed nor
    // deleted.
    let stuck = generation_path(dir.path(), generation + 1);
    let header = format::encode_header(Scope::User, generation + 1, 7);
    std::fs::write(&stuck, &header).unwrap();
    let holder = hold(&stuck, 3);
    let mut j = open_with(dir.path(), &key);
    assert_eq!(j.entry(id).unwrap().ops, secret_ops());
    // Never zeroed under its journal name (which would stop every later
    // open with "not an OxidePanel journal"): left exactly as it was.
    assert_eq!(std::fs::read(&stuck).unwrap(), header);
    let cleanup = &j.open_report().cleanup;
    assert_eq!(cleanup.len(), 1, "{cleanup:?}");
    let name = stuck.file_name().unwrap().to_str().unwrap();
    assert_eq!(cleanup[0].file, name);
    let problem = j.maintenance_problem().unwrap();
    assert!(problem.contains(name), "{problem}");
    assert!(
        !problem.contains(&*dir.path().to_string_lossy()),
        "{problem}"
    );
    // Compaction goes above the stuck file instead of failing on it.
    j.compact().unwrap();
    assert!(j.header.generation > generation + 1);
    drop(j);
    // Reopening while it is still held keeps working.
    let j = open_with(dir.path(), &key);
    assert_eq!(j.entry(id).unwrap().ops, secret_ops());
    drop(j);
    drop(holder);
    // Once released, the next open removes it.
    let j = open_with(dir.path(), &key);
    assert!(j.open_report().cleanup.is_empty());
    assert!(j.maintenance_problem().is_none());
    assert!(!stuck.exists());
    drop(j);
    assert_no_plain_value(dir.path(), "after the retry");

    // The same for the plain generation a migration has to erase.
    let dir = TempDir::new("refused-rename-plain");
    let mut j = open_plain(dir.path());
    let id = record_secret(&mut j);
    let old = live(&j);
    drop(j);
    let before = std::fs::read(&old).unwrap();
    let holder = hold(&old, 3);
    let j = open_with(dir.path(), &key);
    assert_eq!(j.entry(id).unwrap().ops, secret_ops());
    assert_ne!(live(&j), old);
    assert_eq!(std::fs::read(&old).unwrap(), before, "left whole");
    let cleanup = &j.open_report().cleanup;
    assert!(
        cleanup.len() == 1 && cleanup[0].may_hold_values,
        "{cleanup:?}"
    );
    let problem = j.maintenance_problem().unwrap();
    assert!(problem.contains("readable form") && !has_needle(&problem));
    drop(j);
    drop(holder);
    let j = open_with(dir.path(), &key);
    assert!(j.open_report().cleanup.is_empty() && !old.exists());
    drop(j);
    assert_no_plain_value(dir.path(), "after the migration's retry");
}

#[cfg(windows)]
#[test]
fn a_locked_or_strange_side_file_never_blocks_the_open() {
    let dir = TempDir::new("side-files");
    let key = Arc::new(FakeProtector::new(1));
    let mut j = open_with(dir.path(), &key);
    let id = record_secret(&mut j);
    drop(j);
    let plain = format!("{OLD} {NEW}");
    // A plain salvage copy another program holds exclusively (antivirus).
    let locked = dir.path().join("journal-0000000000000001.oxj.damaged");
    std::fs::write(&locked, &plain).unwrap();
    // A folder with a salvage copy's name.
    let folder = dir.path().join("journal-0000000000000002.oxj.damaged");
    std::fs::create_dir(&folder).unwrap();
    // An empty salvage copy: nothing to seal.
    let empty = dir.path().join("journal-0000000000000003.oxj.damaged");
    std::fs::write(&empty, b"").unwrap();
    // An erasure cut short whose file is held: it cannot be zeroed.
    let scrub = dir.path().join("journal-0000000000000004.oxj.scrub");
    std::fs::write(&scrub, &plain).unwrap();
    // A file that only looks like ours.
    let other = dir.path().join("notes-journal-1.oxj.damaged");
    std::fs::write(&other, b"not ours").unwrap();
    let held = (hold(&locked, 0), hold(&scrub, 0));
    let seals = key.seals.load(Ordering::Relaxed);
    let j = open_with(dir.path(), &key);
    assert_eq!(j.entry(id).unwrap().ops, secret_ops());
    assert!(!empty.exists());
    assert_eq!(key.seals.load(Ordering::Relaxed), seals, "nothing sealed");
    assert!(folder.is_dir() && other.exists());
    let files: Vec<&str> = j
        .open_report()
        .cleanup
        .iter()
        .map(|p| p.file.as_str())
        .collect();
    assert!(
        files.contains(&"journal-0000000000000001.oxj.damaged"),
        "{files:?}"
    );
    assert!(
        files.contains(&"journal-0000000000000004.oxj.scrub"),
        "{files:?}"
    );
    assert!(j.open_report().cleanup.iter().all(|p| p.may_hold_values));
    assert!(!has_needle(&j.maintenance_problem().unwrap()));
    drop(j);
    drop(held);
    // Kept, not deleted with its old bytes still on the disk.
    assert_eq!(std::fs::read(&locked).unwrap(), plain.as_bytes());
    assert_eq!(std::fs::read(&scrub).unwrap(), plain.as_bytes());

    // A key that cannot seal: the copy stays, the journal still opens.
    key.fail_seal.store(true, Ordering::Relaxed);
    let j = open_with(dir.path(), &key);
    assert_eq!(j.entry(id).unwrap().ops, secret_ops());
    assert!(locked.exists() && !scrub.exists());
    assert_eq!(j.open_report().cleanup.len(), 1);
    drop(j);
    key.fail_seal.store(false, Ordering::Relaxed);

    // Once nothing is in the way, everything is sealed or erased.
    let j = open_with(dir.path(), &key);
    assert!(j.open_report().cleanup.is_empty());
    assert!(!locked.exists());
    assert!(with_suffix(&locked, "-sealed").exists());
    drop(j);
    std::fs::remove_dir(&folder).unwrap();
    std::fs::remove_file(&other).unwrap();
    assert_no_plain_value(dir.path(), "after tidying the side files");
}

#[cfg(windows)]
#[test]
fn a_reader_never_takes_an_erased_generation_for_the_journal() {
    let dir = TempDir::new("reader-scrub");
    let key = Arc::new(FakeProtector::new(1));
    let mut j = open_with(dir.path(), &key);
    let id = record_secret(&mut j);
    drop(j);
    // The reader has opened the live generation; before it reads, the
    // writer compacts, which renames that file and overwrites it with
    // zeros while the reader's handle still points at it.
    let writer_key = key.clone();
    let writer_dir = dir.path().to_path_buf();
    io::test_hooks::set_after_open(move |_| {
        let mut w = open_with(&writer_dir, &writer_key);
        w.compact().unwrap();
        assert!(w.open_report().cleanup.is_empty());
    });
    let p: Arc<dyn Protector> = key.clone();
    let view = FileJournal::open_read_only_protected(dir.path(), p).unwrap();
    assert_eq!(view.entry(id).unwrap().ops, secret_ops());
    assert_eq!(view.list().unwrap().len(), 1);
}

#[test]
fn a_torn_plain_tail_is_erased_with_its_file_not_cut_off() {
    let dir = TempDir::new("torn-plain");
    let key = Arc::new(FakeProtector::new(1));
    let mut j = open_with(dir.path(), &key);
    let id = record_secret(&mut j);
    drop(j);
    // An older build appended a plain record, and the app stopped while
    // it was being written: the value is in an incomplete last frame.
    let mut j = open_plain(dir.path());
    record_secret(&mut j);
    let path = live(&j);
    drop(j);
    let len = std::fs::metadata(&path).unwrap().len();
    let f = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
    f.set_len(len - 2).unwrap();
    drop(f);
    assert!(contains_value(dir.path()));
    let valid = valid_len(&path);
    let j = open_with(dir.path(), &key);
    assert!(valid < len - 2);
    assert_eq!(j.open_report().torn_tail_bytes, len - 2 - valid);
    assert_eq!(j.entry(id).unwrap().ops, secret_ops());
    // Rewritten, and the old file erased whole (cutting the tail off
    // would leave the value's bytes in free space).
    assert_ne!(live(&j), path);
    assert!(!path.exists());
    assert!(j.open_report().removed_files.contains(&path));
    drop(j);
    assert_no_plain_value(dir.path(), "after a torn plain tail");
}

/// Where the complete frames of `path` end.
fn valid_len(path: &Path) -> u64 {
    let bytes = std::fs::read(path).unwrap_or_default();
    let mut pos = format::HEADER_LEN;
    while let Ok(f) = format::parse_frame(&bytes, pos) {
        pos = f.end;
    }
    pos as u64
}

#[test]
fn side_files_of_another_scope_are_left_alone() {
    let dir = TempDir::new("scope-first");
    let cfg = JournalConfig {
        create_dir: true,
        ..JournalConfig::machine()
    };
    drop(FileJournal::open_with_clock(dir.path(), cfg, TestClock::default()).unwrap());
    let damaged = dir.path().join("journal-0000000000000001.oxj.damaged");
    std::fs::write(&damaged, OLD).unwrap();
    let key: Arc<dyn Protector> = Arc::new(FakeProtector::new(1));
    let err =
        FileJournal::open_protected_with_clock(dir.path(), user_cfg(), TestClock::default(), key)
            .unwrap_err();
    assert!(matches!(err, OpenError::ScopeMismatch { .. }), "{err}");
    assert_eq!(std::fs::read(&damaged).unwrap(), OLD.as_bytes());
    assert!(!with_suffix(&damaged, "-sealed").exists());
}

#[cfg(windows)]
#[test]
fn a_planted_link_is_removed_never_followed() {
    let dir = TempDir::new("links");
    let outside = TempDir::new("links-target");
    let target = outside.path().join("someone-elses-file.txt");
    std::fs::write(&target, b"must stay as it is").unwrap();
    let key = Arc::new(FakeProtector::new(1));
    drop(open_with(dir.path(), &key));
    let link = dir.path().join("journal-0000000000000007.oxj.scrub");
    let sealed_link = dir
        .path()
        .join("journal-0000000000000008.oxj.damaged-sealed");
    if let Err(e) = std::os::windows::fs::symlink_file(&target, &link) {
        // Creating links needs Developer Mode or an administrator.
        eprintln!("skipped: cannot create a symbolic link here ({e})");
        return;
    }
    std::os::windows::fs::symlink_file(&target, &sealed_link).unwrap();
    let damaged = dir.path().join("journal-0000000000000008.oxj.damaged");
    std::fs::write(&damaged, OLD).unwrap();
    let j = open_with(dir.path(), &key);
    assert!(j.open_report().cleanup.is_empty(), "{:?}", j.open_report());
    drop(j);
    assert_eq!(std::fs::read(&target).unwrap(), b"must stay as it is");
    assert!(std::fs::symlink_metadata(&link).is_err(), "link removed");
    let meta = std::fs::symlink_metadata(&sealed_link).unwrap();
    assert!(meta.is_file() && !meta.file_type().is_symlink());
    assert_no_plain_value(dir.path(), "after removing planted links");
}

#[test]
fn a_sealed_entry_counts_its_size_once() {
    let dir = TempDir::new("size");
    let key = Arc::new(FakeProtector::new(1));
    let mut j = open_with(dir.path(), &key);
    let id = record_secret(&mut j);
    let e = j.entry(id).unwrap();
    let s = j.sealed.get(&id.0).unwrap();
    let plain = entry_size(&e, None);
    let sealed = entry_size(&e, Some(s));
    let expected = encode(&clear_part(&e, e.reversibility)).len() + s.blob.len() + FRAME_HEADER_LEN;
    assert_eq!(sealed, expected as u64);
    assert!(sealed < plain + s.blob.len() as u64);
}

// ---------------------------------------------------------------- sealed text

/// An applier whose error message quotes the value it was given: the
/// leak the review warns a future applier could make.
struct LeakyApplier;

impl op_core::ChangeApplier for LeakyApplier {
    fn apply(&mut self, op: &ChangeOp) -> Result<(), op_core::ApplyError> {
        match &op.after {
            Value::Text(t) => Err(op_core::ApplyError::Failed(format!("could not write {t}"))),
            _ => Ok(()),
        }
    }
}

fn last_message<C: Clock>(j: &FileJournal<C>, id: ChangeId) -> String {
    let e = j.entry(id).unwrap();
    let t = e.history.last().unwrap();
    match &t.kind {
        TransitionKind::UndoFailed {
            failure: Failure::Apply { message, .. },
        }
        | TransitionKind::RedoFailed {
            failure: Failure::Apply { message, .. },
        } => message.clone(),
        TransitionKind::Aborted { reason } => reason.clone(),
        other => panic!("no text in {other:?}"),
    }
}

#[test]
fn transition_text_is_sealed_on_disk_and_shown_in_memory() {
    let dir = TempDir::new("sealed-text");
    let key = Arc::new(FakeProtector::new(1));
    let mut j = open_with(dir.path(), &key);
    let id = record_secret(&mut j);
    assert!(j.undo(id, &mut LeakyApplier).is_err());
    let message = last_message(&j, id);
    assert!(has_needle(&message), "the applier did quote a value");
    // An abort reason that quotes a value.
    let pending = j
        .begin(
            NewChange::irreversible("uninstall"),
            RecordOptions::default(),
        )
        .unwrap()
        .id;
    j.abort(pending, format!("refused: {OLD}")).unwrap();
    // A changed-key list (keys are readable by design; sealed anyway).
    let other = record_secret(&mut j);
    // The live values read as missing: every key changed.
    let mut stale = FakeApplier::default();
    let mut reader = FakeApplier::default();
    assert!(j.undo_checked(other, &mut stale, &mut reader).is_err());
    let keys = j.entry(other).unwrap().history.last().unwrap().kind.clone();
    assert!(matches!(
        &keys,
        TransitionKind::UndoFailed { failure: Failure::StateChanged { keys } } if !keys.is_empty()
    ));
    assert_eq!(last_message(&j, id), message, "memory keeps the text");
    assert_no_plain_value(dir.path(), "after transitions with text");
    let kinds = frame_kinds(&live(&j));
    assert_eq!(
        kinds
            .iter()
            .filter(|&&k| k == format::KIND_SEALED_TEXT)
            .count(),
        3
    );
    drop(j);

    // Back after a reopen and in a read-only view, also after compaction.
    for compact in [false, true] {
        let mut j = open_with(dir.path(), &key);
        assert_eq!(last_message(&j, id), message);
        assert_eq!(last_message(&j, pending), format!("refused: {OLD}"));
        assert_eq!(j.entry(other).unwrap().history.last().unwrap().kind, keys);
        if compact {
            j.compact().unwrap();
        }
        drop(j);
        assert_no_plain_value(dir.path(), "after a reopen or compaction");
        let p: Arc<dyn Protector> = key.clone();
        let view = FileJournal::open_read_only_protected(dir.path(), p).unwrap();
        assert_eq!(last_message(&view, id), message);
    }

    // Another key: the placeholder is shown, and the text survives a
    // compaction made with that key.
    let wrong = Arc::new(FakeProtector::new(2));
    let mut j = open_with(dir.path(), &wrong);
    assert_eq!(last_message(&j, pending), format::SEALED_TEXT_PLACEHOLDER);
    j.compact().unwrap();
    drop(j);
    let j = open_with(dir.path(), &key);
    assert_eq!(last_message(&j, id), message);
    assert_eq!(last_message(&j, pending), format!("refused: {OLD}"));
    drop(j);

    // A reader that skips the text frames (no key) sees the placeholder.
    let view = FileJournal::open_read_only(dir.path()).unwrap();
    assert_eq!(
        last_message(&view, pending),
        format::SEALED_TEXT_PLACEHOLDER
    );
}

#[test]
fn text_that_cannot_be_sealed_is_not_saved() {
    let dir = TempDir::new("text-seal-fail");
    let key = Arc::new(FakeProtector::new(1));
    let mut j = open_with(dir.path(), &key);
    let pending = j
        .begin(
            NewChange::irreversible("uninstall"),
            RecordOptions::default(),
        )
        .unwrap()
        .id;
    key.fail_seal.store(true, Ordering::Relaxed);
    j.abort(pending, format!("refused: {OLD}")).unwrap();
    key.fail_seal.store(false, Ordering::Relaxed);
    assert_eq!(last_message(&j, pending), format::UNSAVED_TEXT);
    drop(j);
    assert_no_plain_value(dir.path(), "after a text that could not be sealed");
    let j = open_with(dir.path(), &key);
    assert_eq!(last_message(&j, pending), format::UNSAVED_TEXT);
    assert_eq!(j.entry(pending).unwrap().status, EntryStatus::Aborted);
}

#[test]
fn plain_text_from_an_earlier_build_is_sealed_at_the_next_open() {
    let dir = TempDir::new("text-migrate");
    // Written by a build that sealed values but not text (or by none):
    // no values at all, only a plain abort reason.
    let mut j = open_plain(dir.path());
    let pending = j
        .begin(
            NewChange::irreversible("uninstall"),
            RecordOptions::default(),
        )
        .unwrap()
        .id;
    j.abort(pending, format!("refused: {OLD}")).unwrap();
    let old = live(&j);
    drop(j);
    assert!(contains_value(dir.path()));
    let key = Arc::new(FakeProtector::new(1));
    let j = open_with(dir.path(), &key);
    assert_ne!(live(&j), old, "rewritten");
    assert_eq!(last_message(&j, pending), format!("refused: {OLD}"));
    drop(j);
    assert_no_plain_value(dir.path(), "after sealing old text");
}

#[test]
fn locked_text_keeps_its_place_as_history_is_trimmed() {
    let dir = TempDir::new("text-drain");
    let key = Arc::new(FakeProtector::new(1));
    let mut j = open_with(dir.path(), &key);
    let id = record_secret(&mut j);
    let mut fake = fake_after(&secret_ops());
    j.undo(id, &mut fake).unwrap();
    j.redo(id, &mut fake).unwrap();
    assert!(j.undo(id, &mut LeakyApplier).is_err());
    let message = last_message(&j, id);
    let at = j.entry(id).unwrap().history.len() - 1;
    assert_eq!(at, 5);
    // 28 more transitions: the oldest 2 fall off (the cap is 32).
    for _ in 0..7 {
        j.undo(id, &mut fake).unwrap();
        j.redo(id, &mut fake).unwrap();
    }
    assert_eq!(j.entry(id).unwrap().history.len(), crate::HISTORY_CAP);
    drop(j);
    // With another key the text is locked; its place is tracked through
    // the trimming during replay and kept by a compaction.
    let wrong = Arc::new(FakeProtector::new(2));
    let mut j = open_with(dir.path(), &wrong);
    let failed_at = |j: &FileJournal<TestClock>| {
        j.entry(id)
            .unwrap()
            .history
            .iter()
            .position(|t| matches!(t.kind, TransitionKind::UndoFailed { .. }))
            .unwrap()
    };
    assert_eq!(failed_at(&j), at - 2);
    assert_eq!(
        j.text_blobs[&id.0].keys().copied().collect::<Vec<_>>(),
        [at - 2]
    );
    j.compact().unwrap();
    drop(j);
    let j = open_with(dir.path(), &key);
    assert_eq!(failed_at(&j), at - 2);
    let t = &j.entry(id).unwrap().history[at - 2];
    assert!(matches!(
        &t.kind,
        TransitionKind::UndoFailed { failure: Failure::Apply { message: m, .. } } if *m == message
    ));
    drop(j);
    assert_no_plain_value(dir.path(), "after trimming history");
}

#[test]
fn shifting_text_blobs_drops_what_fell_off() {
    let mut locked = TextBlobs::new();
    locked.insert(1, [(0, vec![1]), (3, vec![2]), (5, vec![3])].into());
    shift_text_blobs(&mut locked, 1, 3);
    assert_eq!(locked[&1], [(0, vec![2]), (2, vec![3])].into());
    shift_text_blobs(&mut locked, 1, 0);
    assert_eq!(locked[&1].len(), 2);
    shift_text_blobs(&mut locked, 1, 9);
    assert!(locked.is_empty());
}

#[test]
fn a_removed_leftover_does_not_change_generation_numbers() {
    // The helper's kind of journal: numbering must be what it always was.
    let dir = TempDir::new("numbering");
    let cfg = JournalConfig {
        create_dir: true,
        ..JournalConfig::machine()
    };
    let mut j =
        FileJournal::open_with_clock(dir.path(), cfg.clone(), TestClock::default()).unwrap();
    j.record(NewChange::irreversible("one")).unwrap();
    let generation = j.header.generation;
    drop(j);
    let leftover = generation_path(dir.path(), generation + 1);
    std::fs::write(
        &leftover,
        format::encode_header(Scope::Machine, generation + 1, 7),
    )
    .unwrap();
    let mut j = FileJournal::open_with_clock(dir.path(), cfg, TestClock::default()).unwrap();
    assert!(!leftover.exists());
    j.compact().unwrap();
    assert_eq!(j.header.generation, generation + 1);
}

#[test]
fn compaction_never_seals_text_again() {
    let dir = TempDir::new("text-no-reseal");
    let key = Arc::new(FakeProtector::new(1));
    let mut j = open_with(dir.path(), &key);
    let pending = j
        .begin(
            NewChange::irreversible("uninstall"),
            RecordOptions::default(),
        )
        .unwrap()
        .id;
    j.abort(pending, format!("refused: {OLD}")).unwrap();
    // Sealing now fails: compaction writes the kept blob back.
    key.fail_seal.store(true, Ordering::Relaxed);
    j.compact().unwrap();
    drop(j);
    // And so does the rewrite after a torn tail.
    let mut j = open_with(dir.path(), &key);
    assert_eq!(last_message(&j, pending), format!("refused: {OLD}"));
    j.compact().unwrap();
    let path = live(&j);
    drop(j);
    let mut bytes = std::fs::read(&path).unwrap();
    bytes.extend([0xA5, 0x4F]);
    std::fs::write(&path, bytes).unwrap();
    let j = open_with(dir.path(), &key);
    assert_ne!(live(&j), path);
    assert_eq!(last_message(&j, pending), format!("refused: {OLD}"));
    drop(j);
    key.fail_seal.store(false, Ordering::Relaxed);
    assert_no_plain_value(dir.path(), "after compactions with a failing key");
}

#[test]
fn a_planted_hard_link_is_never_zeroed() {
    let dir = TempDir::new("hard-link");
    let outside = TempDir::new("hard-link-target");
    let key = Arc::new(FakeProtector::new(1));
    let mut j = open_with(dir.path(), &key);
    let id = record_secret(&mut j);
    drop(j);
    // Another file of the user's, given a second name that looks like a
    // scrub cut short.
    let victim = outside.path().join("notes.txt");
    std::fs::write(&victim, OLD).unwrap();
    let link = dir.path().join("journal-0000000000000099.oxj.scrub");
    if let Err(e) = std::fs::hard_link(&victim, &link) {
        eprintln!("hard links not available here, skipped: {e}");
        return;
    }
    assert!(io::zero_file(&link).is_err());
    let j = open_with(dir.path(), &key);
    assert_eq!(j.entry(id).unwrap().ops, secret_ops());
    assert_eq!(
        std::fs::read(&victim).unwrap(),
        OLD.as_bytes(),
        "not zeroed"
    );
    assert!(!link.exists(), "only the name is removed");
    let problem = j.maintenance_problem().expect("reported");
    assert!(
        problem.contains("journal-0000000000000099.oxj.scrub") && problem.contains("hard links"),
        "{problem}"
    );
    drop(j);
    // Reported once: the next open has nothing to say about it.
    let j = open_with(dir.path(), &key);
    assert_eq!(j.maintenance_problem(), None);
    assert_eq!(std::fs::read(&victim).unwrap(), OLD.as_bytes());
}

/// The entries the live file's bound-only marker lists, or `None` if it
/// has no marker to trust.
fn marker_of(path: &Path) -> Option<Vec<u64>> {
    let bytes = std::fs::read(path).unwrap();
    let f = format::parse_frame(&bytes, format::HEADER_LEN).unwrap();
    assert_eq!(f.kind, format::KIND_BOUND_ONLY, "the marker is first");
    format::decode_bound_only(&bytes[f.payload_start..f.end]).map(|s| s.into_iter().collect())
}

/// The reviewer's scenario: the one-time upgrade runs while the key cannot
/// open anything (early after logon, an offline password change), then
/// the key works again. Every entry must be undoable with its real values.
fn upgrade_while_the_key_fails(start: &str, edit: impl Fn(u64, u16, &[u8]) -> Option<Vec<u8>>) {
    let dir = TempDir::new("upgrade-key-fails");
    let key = Arc::new(FakeProtector::new(1));
    let mut j = open_with(dir.path(), &key);
    let a = record_secret(&mut j);
    let b = record_secret(&mut j);
    let path = live(&j);
    drop(j);
    rewrite_frames(&path, |kind, payload| {
        let id = (kind == format::KIND_SEALED_RECORD).then(|| {
            format::decode::<format::DiskSealedEntry>(payload)
                .unwrap()
                .entry
                .id
        });
        edit(id.unwrap_or(0), kind, payload)
    });

    // The key fails: everything loads locked, and the upgrade still runs,
    // listing the entries it could not read.
    key.fail_open.store(true, Ordering::Relaxed);
    let j = open_with(dir.path(), &key);
    for id in [a, b] {
        assert!(
            matches!(
                j.values_unavailable(id).unwrap(),
                Some(ProtectError::CannotOpen(_))
            ),
            "{start}"
        );
    }
    assert_eq!(marker_of(&live(&j)), Some(vec![a.0, b.0]), "{start}");
    drop(j);
    // Opened again while it still fails: the list is kept.
    let j = open_with(dir.path(), &key);
    assert_eq!(marker_of(&live(&j)), Some(vec![a.0, b.0]), "{start}");
    drop(j);

    // The key works again: the values open, are sealed again bound, and
    // leave the list. Undo applies the real values.
    key.fail_open.store(false, Ordering::Relaxed);
    let mut j = open_with(dir.path(), &key);
    for id in [a, b] {
        assert_eq!(j.values_unavailable(id).unwrap(), None, "{start}");
        assert_eq!(j.entry(id).unwrap().ops, secret_ops(), "{start}");
        let blob = &j.sealed.get(&id.0).unwrap().blob;
        assert!(
            key.open(blob)
                .unwrap()
                .starts_with(&format::BOUND_SECRET_MAGIC)
        );
    }
    assert_eq!(marker_of(&live(&j)), Some(Vec::new()), "{start}");
    let mut fake = fake_after(&secret_ops());
    j.undo(b, &mut fake).unwrap();
    assert_eq!(
        value_of(&fake, "user:CONTOSO_API_KEY"),
        Value::Text(format!("S:{OLD}"))
    );
    drop(j);
    let j = open_with(dir.path(), &key);
    assert_eq!(j.values_unavailable(a).unwrap(), None, "{start}");
    assert!(j.entry(a).unwrap().can_undo(), "{start}");
    drop(j);
    assert_no_plain_value(dir.path(), start);
}

#[test]
fn an_upgrade_while_the_key_fails_locks_nothing_out_from_the_first_sealing_build() {
    // No marker, every blob unbound.
    upgrade_while_the_key_fails("first sealing build", |_, kind, payload| match kind {
        format::KIND_BOUND_ONLY => None,
        format::KIND_SEALED_RECORD => Some(with_blob(
            payload,
            &FakeProtector::new(1),
            &unbound_of(payload),
        )),
        _ => Some(payload.to_vec()),
    });
}

#[test]
fn an_upgrade_while_the_key_fails_locks_nothing_out_from_the_previous_fix_build() {
    // No marker; A bound, B unbound (kept locked by that build).
    upgrade_while_the_key_fails("previous fix build", |id, kind, payload| match kind {
        format::KIND_BOUND_ONLY => None,
        format::KIND_SEALED_RECORD if id == 2 => Some(with_blob(
            payload,
            &FakeProtector::new(1),
            &unbound_of(payload),
        )),
        _ => Some(payload.to_vec()),
    });
}

#[test]
fn a_first_version_marker_is_not_trusted() {
    // The build that wrote the marker as `1` wrote it over blobs it never
    // opened: its unbound blobs are accepted and sealed again bound.
    upgrade_while_the_key_fails("first version marker", |_, kind, payload| match kind {
        format::KIND_BOUND_ONLY => Some(vec![1]),
        format::KIND_SEALED_RECORD => Some(with_blob(
            payload,
            &FakeProtector::new(1),
            &unbound_of(payload),
        )),
        _ => Some(payload.to_vec()),
    });
}

/// The entry of a sealed-record payload, with its values as the first
/// sealing build sealed them (opened with the same key the tests use).
fn unbound_of(payload: &[u8]) -> Vec<u8> {
    let d = format::decode::<format::DiskSealedEntry>(payload).unwrap();
    let key = FakeProtector::new(1);
    let (e, _) = open_sealed(d, Some(&key));
    legacy_plain(&e)
}
