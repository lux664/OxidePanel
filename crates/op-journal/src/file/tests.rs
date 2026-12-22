//! FileJournal tests. Temporary directories only; no system state.

use super::format::{self, DiskEntry, crc32};
use super::io::generation_path;
use super::*;
use crate::{FakeApplier, HISTORY_CAP, Journal};
use op_core::{ApplyError, ChangeOp, ChangeState, Value};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

// ---------------------------------------------------------------- helpers

/// A temporary directory removed on drop.
struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> TempDir {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir()
            .join("op-journal-tests")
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

/// A clock tests set by hand.
#[derive(Clone, Default)]
struct TestClock(Arc<AtomicU64>);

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

fn op(key: &str, before: i64, after: i64) -> ChangeOp {
    ChangeOp {
        area: "test.area".into(),
        key: key.into(),
        scope: Scope::User,
        before: Value::Int(before),
        after: Value::Int(after),
    }
}

fn change(desc: &str, ops: Vec<ChangeOp>) -> NewChange {
    NewChange::reversible(desc, ops)
}

fn open(dir: &Path) -> FileJournal<TestClock> {
    FileJournal::open_with_clock(dir, JournalConfig::user(), TestClock::default()).unwrap()
}

fn open_cfg(dir: &Path, config: JournalConfig, clock: &TestClock) -> FileJournal<TestClock> {
    FileJournal::open_with_clock(dir, config, clock.clone()).unwrap()
}

/// A fake whose values match the "after" state of `ops`.
fn fake_after(ops: &[ChangeOp]) -> FakeApplier {
    let mut fake = FakeApplier::default();
    for o in ops {
        fake.values
            .insert((o.area.clone(), o.key.clone()), o.after.clone());
    }
    fake
}

fn value(fake: &FakeApplier, key: &str) -> Value {
    fake.values[&("test.area".to_string(), key.to_string())].clone()
}

fn ids(j: &impl Journal) -> Vec<u64> {
    j.list().unwrap().iter().map(|r| r.id.0).collect()
}

fn all_entries<C: Clock>(j: &FileJournal<C>) -> Vec<JournalEntry> {
    j.entries.values().cloned().collect()
}

fn live_file(j: &FileJournal<impl Clock>) -> PathBuf {
    generation_path(j.dir(), j.header.generation)
}

/// Builds a journal with three records (one undone) and returns the live
/// file's bytes, the generation, and the offset where the last frame starts.
fn fixture(dir: &Path) -> (Vec<u8>, u64, usize, Vec<JournalEntry>) {
    let mut j = open(dir);
    let ops = vec![op("x", 1, 2)];
    let a = j.record(change("a", ops.clone())).unwrap();
    j.record(NewChange::irreversible("b")).unwrap();
    let mut fake = fake_after(&ops);
    j.undo(a.id, &mut fake).unwrap();
    let before_last = all_entries(&j);
    let len_before_last = j.log.as_ref().unwrap().len() as usize;
    j.record(change("c", vec![op("y", 3, 4)])).unwrap();
    let generation = j.header.generation;
    let path = live_file(&j);
    drop(j);
    (
        std::fs::read(path).unwrap(),
        generation,
        len_before_last,
        before_last,
    )
}

fn load_bytes(bytes: &[u8], generation: u64) -> Result<Option<Vec<JournalEntry>>, OpenError> {
    match load_file(bytes, generation, Path::new("mem.oxj"), false, None)? {
        FileOutcome::Sealed(l) => Ok(Some(l.entries.into_values().collect())),
        FileOutcome::Unsealed { .. } => Ok(None),
    }
}

// ---------------------------------------------------------------- basics

#[test]
fn round_trip_and_reopen() {
    let dir = TempDir::new("round-trip");
    let clock = TestClock::default();
    clock.set(1000);
    let ops = vec![op("x", 1, 2), op("y", 3, 4)];
    let (a, b, c);
    {
        let mut j = open_cfg(dir.path(), JournalConfig::user(), &clock);
        a = j.record(change("two ops", ops.clone())).unwrap();
        b = j
            .record_with(
                NewChange::irreversible("uninstall"),
                RecordOptions {
                    area: Some("apps.uninstall".into()),
                    ext: Some(vec![1, 2, 3]),
                    ..RecordOptions::default()
                },
            )
            .unwrap();
        clock.set(2000);
        let mut fake = fake_after(&ops);
        j.undo(a.id, &mut fake).unwrap();
        c = j
            .record(change(
                "text",
                vec![ChangeOp {
                    area: "network.dns".into(),
                    key: "{guid}".into(),
                    scope: Scope::Machine,
                    before: Value::TextList(vec!["1.1.1.1".into()]),
                    after: Value::Absent,
                }],
            ))
            .unwrap();
        assert_eq!(ids(&j), [3, 2, 1]);
    }
    let j = open_cfg(dir.path(), JournalConfig::user(), &clock);
    assert_eq!(j.open_report().torn_tail_bytes, 0);
    assert_eq!(ids(&j), [3, 2, 1]);
    let a2 = j.get(a.id).unwrap();
    assert_eq!(
        a2.state,
        ChangeState::Undone {
            at: Timestamp(2000)
        }
    );
    assert_eq!(a2.ops, ops);
    let b2 = j.entry(b.id).unwrap();
    assert_eq!(b2, b);
    assert!(!b2.can_undo());
    let c2 = j.entry(ChangeId(3)).unwrap();
    assert_eq!(c2.description, "text");
    assert_eq!(c2.ops, c.ops);
    assert_eq!(c2.scope, Scope::Machine);
    let hist: Vec<_> = j
        .entry(a.id)
        .unwrap()
        .history
        .into_iter()
        .map(|t| t.kind)
        .collect();
    assert_eq!(hist, [TransitionKind::UndoStarted, TransitionKind::Undone]);
    // Ids continue after a reopen and are never reused.
    let mut j = j;
    assert_eq!(
        j.record(NewChange::irreversible("d")).unwrap().id,
        ChangeId(4)
    );
}

#[test]
fn file_journal_is_object_safe_and_send() {
    let dir = TempDir::new("object-safe");
    let mut j: Box<dyn Journal + Send> =
        Box::new(FileJournal::open(dir.path(), JournalConfig::user()).unwrap());
    j.record(NewChange::irreversible("x")).unwrap();
    assert_eq!(j.list().unwrap().len(), 1);
}

#[test]
fn missing_directory_is_an_error_unless_asked_to_create() {
    let dir = TempDir::new("missing");
    let inner = dir.path().join("a").join("b");
    assert!(matches!(
        FileJournal::open(&inner, JournalConfig::user()),
        Err(OpenError::Io { .. })
    ));
    let cfg = JournalConfig {
        create_dir: true,
        ..JournalConfig::user()
    };
    assert!(FileJournal::open(&inner, cfg).is_ok());
}

#[test]
fn scope_is_fixed_at_creation() {
    let dir = TempDir::new("scope");
    let mut j = FileJournal::open(dir.path(), JournalConfig::machine()).unwrap();
    let e = j
        .record_with(NewChange::irreversible("x"), RecordOptions::default())
        .unwrap();
    assert_eq!(e.scope, Scope::Machine);
    assert_eq!(j.scope(), Scope::Machine);
    drop(j);
    assert!(matches!(
        FileJournal::open(dir.path(), JournalConfig::user()),
        Err(OpenError::ScopeMismatch {
            found: Scope::Machine,
            ..
        })
    ));
    let ro = FileJournal::open_read_only(dir.path()).unwrap();
    assert_eq!(ro.scope(), Scope::Machine);
}

// ---------------------------------------------------------------- tails

#[test]
fn truncated_tail_at_every_offset_of_the_last_record() {
    let src = TempDir::new("torn-src");
    let (bytes, generation, last_start, before_last) = fixture(src.path());
    assert!(last_start < bytes.len());
    for cut in last_start..bytes.len() {
        let dir = TempDir::new("torn");
        std::fs::write(generation_path(dir.path(), generation), &bytes[..cut]).unwrap();
        let mut j = open(dir.path());
        assert_eq!(all_entries(&j), before_last, "cut at {cut}");
        assert_eq!(j.open_report().torn_tail_bytes, (cut - last_start) as u64);
        // The torn tail was truncated away and appending works again.
        let path = live_file(&j);
        assert_eq!(std::fs::metadata(&path).unwrap().len(), last_start as u64);
        let e = j.record(NewChange::irreversible("after")).unwrap();
        assert_eq!(e.id, ChangeId(3), "the lost record's id is free again");
        drop(j);
        let j = open(dir.path());
        assert_eq!(j.open_report().torn_tail_bytes, 0);
        assert_eq!(all_entries(&j).len(), before_last.len() + 1);
    }
}

#[test]
fn zero_filled_tail_is_torn() {
    let src = TempDir::new("zero-src");
    let (mut bytes, generation, ..) = fixture(src.path());
    let full = load_bytes(&bytes, generation).unwrap().unwrap();
    bytes.extend(std::iter::repeat_n(0u8, 4096));
    assert_eq!(load_bytes(&bytes, generation).unwrap().unwrap(), full);
}

#[test]
fn bit_flips_are_detected_or_drop_only_the_last_record() {
    let src = TempDir::new("flip-src");
    let (bytes, generation, last_start, before_last) = fixture(src.path());
    let full = load_bytes(&bytes, generation).unwrap().unwrap();
    let mut prefix_results = 0;
    for byte in 0..bytes.len() {
        for bit in 0..8 {
            let mut b = bytes.clone();
            b[byte] ^= 1 << bit;
            match load_bytes(&b, generation) {
                Err(_) => {}
                Ok(Some(entries)) => {
                    assert!(
                        byte >= last_start,
                        "flip at {byte}:{bit} before the last record was not reported"
                    );
                    assert_eq!(entries, before_last, "flip at {byte}:{bit}");
                    assert_ne!(entries, full);
                    prefix_results += 1;
                }
                Ok(None) => panic!("flip at {byte}:{bit} made the file look unsealed"),
            }
        }
    }
    assert!(prefix_results > 0);
}

#[test]
fn corruption_in_the_middle_is_refused_or_salvaged() {
    let src = TempDir::new("mid-src");
    let (mut bytes, generation, last_start, _) = fixture(src.path());
    // Damage the second-to-last frame's payload: valid frames follow it.
    bytes[last_start - 3] ^= 0x40;
    let dir = TempDir::new("mid");
    let path = generation_path(dir.path(), generation);
    std::fs::write(&path, &bytes).unwrap();

    let err = FileJournal::open(dir.path(), JournalConfig::user()).unwrap_err();
    assert!(matches!(err, OpenError::Corrupt { .. }), "{err}");
    assert!(matches!(
        FileJournal::open_read_only(dir.path()),
        Err(OpenError::Corrupt { .. })
    ));
    // Refusing changed nothing on disk.
    assert_eq!(std::fs::read(&path).unwrap(), bytes);

    let cfg = JournalConfig {
        on_corruption: CorruptionPolicy::Salvage,
        ..JournalConfig::user()
    };
    let mut j = FileJournal::open_with_clock(dir.path(), cfg, TestClock::default()).unwrap();
    let report = j.open_report().salvage.clone().unwrap();
    assert_eq!(report.skipped.len(), 1);
    assert_eq!(std::fs::read(&report.damaged_file).unwrap(), bytes);
    // The record after the damage survived.
    assert_eq!(j.entry(ChangeId(3)).unwrap().description, "c");
    assert_eq!(
        j.record(NewChange::irreversible("d")).unwrap().id,
        ChangeId(4)
    );
    drop(j);
    let j = open(dir.path());
    assert!(j.open_report().salvage.is_none());
    assert_eq!(j.entry(ChangeId(4)).unwrap().description, "d");
}

#[test]
fn read_only_view_leaves_a_torn_tail_alone() {
    let src = TempDir::new("ro-torn-src");
    let (bytes, generation, last_start, before_last) = fixture(src.path());
    let dir = TempDir::new("ro-torn");
    let path = generation_path(dir.path(), generation);
    std::fs::write(&path, &bytes[..last_start + 5]).unwrap();
    let ro = FileJournal::open_read_only(dir.path()).unwrap();
    assert_eq!(all_entries(&ro), before_last);
    assert_eq!(
        std::fs::metadata(&path).unwrap().len(),
        (last_start + 5) as u64
    );
    assert!(!dir.path().join(io::LOCK_FILE).exists());
}

// ---------------------------------------------------------------- versions

fn rewrite_header(bytes: &mut [u8], version: u16, min_reader: u16) {
    bytes[8..10].copy_from_slice(&version.to_le_bytes());
    bytes[10..12].copy_from_slice(&min_reader.to_le_bytes());
    let crc = crc32(&bytes[..format::HEADER_LEN - 4]);
    bytes[format::HEADER_LEN - 4..format::HEADER_LEN].copy_from_slice(&crc.to_le_bytes());
}

#[test]
fn newer_format_is_refused_clearly() {
    let src = TempDir::new("ver-src");
    let (mut bytes, generation, ..) = fixture(src.path());
    rewrite_header(&mut bytes, 2, 2);
    let dir = TempDir::new("ver");
    std::fs::write(generation_path(dir.path(), generation), &bytes).unwrap();
    let err = FileJournal::open(dir.path(), JournalConfig::user()).unwrap_err();
    assert!(
        matches!(
            err,
            OpenError::UnsupportedVersion {
                version: 2,
                supported: 1,
                ..
            }
        ),
        "{err}"
    );
    assert!(err.to_string().contains("newer OxidePanel"));
    assert!(matches!(
        FileJournal::open_read_only(dir.path()),
        Err(OpenError::UnsupportedVersion { .. })
    ));
}

#[test]
fn newer_but_compatible_format_is_readable_not_writable() {
    let src = TempDir::new("compat-src");
    let (mut bytes, generation, ..) = fixture(src.path());
    let full = load_bytes(&bytes, generation).unwrap().unwrap();
    rewrite_header(&mut bytes, 2, 1);
    // A v2 file may add frames v1 can skip.
    let seq = 6; // the fixture wrote seal, a, b, undo started, undone, c
    bytes.extend(format::encode_frame(
        KIND_IGNORABLE | 9,
        seq,
        b"future data",
    ));
    bytes.extend(format::encode_frame(
        KIND_RECORD,
        seq + 1,
        &format::encode(&DiskEntry {
            id: 4,
            at: 0,
            description: "from v2".into(),
            reversible: false,
            scope: format::DiskScope::User,
            area: None,
            ext: None,
            ops: vec![],
            status: format::DiskStatus::Applied,
            in_flight: None,
            history: vec![],
        }),
    ));
    let dir = TempDir::new("compat");
    std::fs::write(generation_path(dir.path(), generation), &bytes).unwrap();
    let ro = FileJournal::open_read_only(dir.path()).unwrap();
    assert_eq!(all_entries(&ro).len(), full.len() + 1);
    assert!(matches!(
        FileJournal::open(dir.path(), JournalConfig::user()),
        Err(OpenError::UnsupportedVersion { version: 2, .. })
    ));
}

#[test]
fn unknown_record_kind_is_refused() {
    let src = TempDir::new("kind-src");
    let (mut bytes, generation, ..) = fixture(src.path());
    bytes.extend(format::encode_frame(KIND_IGNORABLE | 1, 6, b"!"));
    bytes.extend(format::encode_frame(77, 7, b"?"));
    assert!(matches!(
        load_bytes(&bytes, generation),
        Err(OpenError::UnsupportedRecord { kind: 77, .. })
    ));
}

#[test]
fn not_a_journal() {
    let dir = TempDir::new("garbage");
    std::fs::write(
        generation_path(dir.path(), 1),
        b"hello, world, this is text",
    )
    .unwrap();
    assert!(matches!(
        FileJournal::open(dir.path(), JournalConfig::user()),
        Err(OpenError::NotAJournal { .. })
    ));
}

#[test]
fn golden_bytes_v1() {
    // Changing any of these bytes breaks every journal on disk: add a new
    // format version instead.
    let header = format::encode_header(Scope::Machine, 2, 0x0102_0304_0506_0708);
    assert_eq!(
        hex(&header),
        "4f584a524e4c1a0a01000100280001000200000000000000080706050403020100000000dfab162f"
    );
    let entry = JournalEntry {
        id: ChangeId(7),
        timestamp: Timestamp(1_700_000_000_000),
        description: "Set DNS".into(),
        reversibility: op_core::Reversibility::Reversible,
        ops: vec![ChangeOp {
            area: "net".into(),
            key: "k".into(),
            scope: Scope::User,
            before: Value::Text("a".into()),
            after: Value::Absent,
        }],
        scope: Scope::User,
        area: None,
        ext: Some(vec![0xAB]),
        status: EntryStatus::Undone {
            at: Timestamp(1_700_000_000_500),
        },
        in_flight: None,
        history: vec![Transition {
            at: Timestamp(5),
            kind: TransitionKind::UndoFailed {
                failure: Failure::StateChanged {
                    keys: vec!["k".into()],
                },
            },
        }],
    };
    let payload = format::encode(&DiskEntry::from(&entry));
    assert_eq!(
        hex(&payload),
        "0780d095ffbc310753657420444e530100000101ab01036e6574016b000401610003f4d395ffbc3100010504\
         0001016b"
    );
    let back: DiskEntry = format::decode(&payload).unwrap();
    assert_eq!(JournalEntry::from(back), entry);
    // CRC-32 of 01 02 03 is 0x55bc801d.
    let frame = format::encode_frame(KIND_SNAPSHOT, 3, &[1, 2, 3]);
    assert_eq!(
        hex(&frame),
        "a54f4a5202000000030000000300000000000000820857131d80bc55010203"
    );
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

// ---------------------------------------------------------------- writers

#[test]
fn one_writer_and_any_number_of_readers() {
    let dir = TempDir::new("two-writers");
    let mut a = open(dir.path());
    a.record(NewChange::irreversible("first")).unwrap();

    let err = FileJournal::open(dir.path(), JournalConfig::user()).unwrap_err();
    assert!(matches!(err, OpenError::Locked { .. }), "{err}");

    let mut ro = FileJournal::open_read_only(dir.path()).unwrap();
    assert!(ro.is_read_only());
    assert_eq!(ids(&ro), [1]);
    assert_eq!(
        ro.record(NewChange::irreversible("no")),
        Err(JournalError::ReadOnly)
    );

    a.record(NewChange::irreversible("second")).unwrap();
    assert_eq!(ids(&ro), [1]);
    ro.refresh().unwrap();
    assert_eq!(ids(&ro), [2, 1]);

    // A compaction by the writer is followed by the reader.
    a.compact().unwrap();
    a.record(NewChange::irreversible("third")).unwrap();
    ro.refresh().unwrap();
    assert_eq!(ids(&ro), [3, 2, 1]);
    assert_eq!(ro.open_report().generation, a.header.generation);

    drop(a);
    let b = open(dir.path());
    assert_eq!(ids(&b), [3, 2, 1]);
}

#[test]
fn read_only_view_of_an_empty_directory() {
    let dir = TempDir::new("ro-empty");
    let ro = FileJournal::open_read_only(dir.path()).unwrap();
    assert!(ro.list().unwrap().is_empty());
}

// ---------------------------------------------------------------- retention

#[test]
fn retention_by_count_age_and_size() {
    let dir = TempDir::new("retention");
    let clock = TestClock::default();
    let cfg = JournalConfig {
        retention: Retention {
            max_entries: Some(3),
            max_age_ms: Some(10_000),
            max_bytes: None,
        },
        ..JournalConfig::user()
    };
    let mut j = open_cfg(dir.path(), cfg.clone(), &clock);
    for i in 0..5 {
        clock.set(i * 1000);
        j.record(NewChange::irreversible(format!("c{i}"))).unwrap();
    }
    assert_eq!(ids(&j), [5, 4, 3]);
    assert_eq!(j.take_evicted(), [ChangeId(1), ChangeId(2)]);
    // Irreversible entries stay as history but are never undoable.
    let mut fake = FakeApplier::default();
    assert_eq!(
        j.undo(ChangeId(5), &mut fake),
        Err(JournalError::Irreversible(ChangeId(5)))
    );
    clock.set(13_500);
    j.record(NewChange::irreversible("late")).unwrap();
    assert_eq!(ids(&j), [6, 5]);
    assert_eq!(j.take_evicted(), [ChangeId(3), ChangeId(4)]);
    drop(j);
    // Reopening applies the same policy and keeps the id high-water mark.
    let mut j = open_cfg(dir.path(), cfg, &clock);
    assert_eq!(ids(&j), [6, 5]);
    assert_eq!(
        j.record(NewChange::irreversible("next")).unwrap().id,
        ChangeId(7)
    );

    let dir2 = TempDir::new("retention-bytes");
    let cfg = JournalConfig {
        retention: Retention {
            max_entries: None,
            max_age_ms: None,
            max_bytes: Some(400),
        },
        ..JournalConfig::user()
    };
    let mut j = open_cfg(dir2.path(), cfg, &clock);
    for i in 0..20 {
        j.record(NewChange::irreversible(format!("entry number {i}")))
            .unwrap();
    }
    let kept: u64 = j.entries.values().map(|e| entry_size(e, None)).sum();
    assert!(
        kept <= 400 && j.entries.len() >= 5,
        "{kept} {}",
        j.entries.len()
    );
    assert_eq!(ids(&j)[0], 20);
}

#[test]
fn unsettled_entries_are_never_evicted() {
    let dir = TempDir::new("retention-unsettled");
    let clock = TestClock::default();
    let cfg = JournalConfig {
        retention: Retention {
            max_entries: Some(1),
            max_age_ms: None,
            max_bytes: None,
        },
        ..JournalConfig::machine()
    };
    let mut j = open_cfg(dir.path(), cfg, &clock);
    let p = j
        .begin(NewChange::irreversible("pending"), RecordOptions::default())
        .unwrap();
    j.record(NewChange::irreversible("a")).unwrap();
    j.record(NewChange::irreversible("b")).unwrap();
    assert!(j.entry(p.id).is_ok());
    assert_eq!(ids(&j), [3]);
    assert_eq!(j.take_evicted(), [ChangeId(2)]);
}

#[test]
fn compaction_rewrites_and_bounds_the_log() {
    let dir = TempDir::new("compaction");
    let clock = TestClock::default();
    let cfg = JournalConfig {
        compact_slack_bytes: 2048,
        ..JournalConfig::user()
    };
    let mut j = open_cfg(dir.path(), cfg.clone(), &clock);
    let first_gen = j.header.generation;
    j.record(NewChange::irreversible("kept")).unwrap();
    let ops = vec![op("x", 1, 2)];
    let mut fake = fake_after(&ops);
    let r = j.record(change("toggle", ops)).unwrap();
    let mut appended = 0;
    for _ in 0..150 {
        let start = j.log.as_ref().unwrap().len();
        j.undo(r.id, &mut fake).unwrap();
        j.redo(r.id, &mut fake).unwrap();
        appended += j.log.as_ref().unwrap().len().saturating_sub(start);
    }
    assert!(
        j.header.generation > first_gen + 1,
        "compacted automatically"
    );
    let len = std::fs::metadata(live_file(&j)).unwrap().len();
    assert!(
        appended > 15_000 && len < 4096,
        "log stays bounded: {len} of {appended}"
    );
    let gens = list_generations(dir.path()).unwrap();
    assert_eq!(gens, [j.header.generation], "old generations deleted");
    assert_eq!(j.entry(r.id).unwrap().history.len(), HISTORY_CAP);
    let before = all_entries(&j);
    drop(j);
    let mut j = open_cfg(dir.path(), cfg, &clock);
    assert_eq!(all_entries(&j), before);
    assert_eq!(
        j.record(NewChange::irreversible("next")).unwrap().id,
        ChangeId(3)
    );
}

#[test]
fn damaged_seal_with_nothing_older_is_not_discarded() {
    let dir = TempDir::new("seal-damage");
    let mut j = open(dir.path());
    j.record(NewChange::irreversible("a")).unwrap();
    j.record(NewChange::irreversible("b")).unwrap();
    j.compact().unwrap();
    let path = live_file(&j);
    drop(j);
    // After a compaction the seal is the last frame: damage it.
    let mut bytes = std::fs::read(&path).unwrap();
    let n = bytes.len();
    bytes[n - 1] ^= 1;
    std::fs::write(&path, &bytes).unwrap();
    assert!(matches!(
        FileJournal::open(dir.path(), JournalConfig::user()),
        Err(OpenError::Corrupt { .. })
    ));
    assert_eq!(std::fs::read(&path).unwrap(), bytes, "left untouched");
    let cfg = JournalConfig {
        on_corruption: CorruptionPolicy::Salvage,
        ..JournalConfig::user()
    };
    let mut j = FileJournal::open_with_clock(dir.path(), cfg, TestClock::default()).unwrap();
    assert_eq!(ids(&j), [2, 1]);
    assert_eq!(
        j.record(NewChange::irreversible("c")).unwrap().id,
        ChangeId(3)
    );
}

#[test]
fn unfinished_compaction_is_ignored_and_removed() {
    let dir = TempDir::new("unfinished");
    let mut j = open(dir.path());
    j.record(NewChange::irreversible("kept")).unwrap();
    let generation = j.header.generation;
    drop(j);
    // A newer generation cut short: header and part of a snapshot, no seal.
    let mut partial = format::encode_header(Scope::User, generation + 1, 0);
    partial.extend(&format::encode_frame(KIND_SNAPSHOT, 0, b"xxxx")[..10]);
    std::fs::write(generation_path(dir.path(), generation + 1), &partial).unwrap();
    // And one with only half a header.
    std::fs::write(generation_path(dir.path(), generation + 2), &partial[..6]).unwrap();

    let ro = FileJournal::open_read_only(dir.path()).unwrap();
    assert_eq!(ids(&ro), [1]);
    let j = open(dir.path());
    assert_eq!(ids(&j), [1]);
    assert_eq!(j.open_report().removed_files.len(), 2);
    assert_eq!(list_generations(dir.path()).unwrap(), [generation]);
}

// ---------------------------------------------------------------- undo

#[test]
fn undo_redo_and_failed_undo_survive_a_reopen() {
    let dir = TempDir::new("undo-reopen");
    let ops = vec![op("x", 1, 2), op("y", 3, 4)];
    let mut fake = fake_after(&ops);
    let id;
    {
        let mut j = open(dir.path());
        id = j.record(change("two", ops.clone())).unwrap().id;
        fake.fail_keys.push("x".into());
        let err = j.undo(id, &mut fake).unwrap_err();
        assert!(matches!(
            err,
            JournalError::ApplyFailed {
                rolled_back: true,
                ..
            }
        ));
        assert_eq!(value(&fake, "y"), Value::Int(4));
    }
    {
        let mut j = open(dir.path());
        let e = j.entry(id).unwrap();
        assert_eq!(e.status, EntryStatus::Applied);
        assert!(e.can_undo());
        assert!(matches!(
            e.history.last().unwrap().kind,
            TransitionKind::UndoFailed {
                failure: Failure::Apply {
                    rolled_back: true,
                    ..
                }
            }
        ));
        fake.fail_keys.clear();
        j.undo(id, &mut fake).unwrap();
        assert_eq!(value(&fake, "x"), Value::Int(1));
    }
    {
        let mut j = open(dir.path());
        assert!(matches!(
            j.get(id).unwrap().state,
            ChangeState::Undone { .. }
        ));
        assert_eq!(j.undo(id, &mut fake), Err(JournalError::AlreadyUndone(id)));
        j.redo(id, &mut fake).unwrap();
        assert_eq!(value(&fake, "y"), Value::Int(4));
        assert_eq!(j.redo(id, &mut fake), Err(JournalError::NotUndone(id)));
    }
    let j = open(dir.path());
    let e = j.entry(id).unwrap();
    assert_eq!(e.status, EntryStatus::Applied);
    let kinds: Vec<_> = e.history.iter().map(|t| &t.kind).collect();
    assert!(matches!(
        kinds.as_slice(),
        [
            TransitionKind::UndoStarted,
            TransitionKind::UndoFailed { .. },
            TransitionKind::UndoStarted,
            TransitionKind::Undone,
            TransitionKind::RedoStarted,
            TransitionKind::Redone,
        ]
    ));
}

/// Fails every write after the first `n`.
struct FailAfter {
    inner: FakeApplier,
    n: usize,
}

impl ChangeApplier for FailAfter {
    fn apply(&mut self, op: &ChangeOp) -> Result<(), ApplyError> {
        if self.n == 0 {
            return Err(ApplyError::Failed("device gone".into()));
        }
        self.n -= 1;
        self.inner.apply(op)
    }
}

#[test]
fn partial_undo_becomes_unknown_until_resolved() {
    let dir = TempDir::new("unknown");
    let ops = vec![op("x", 1, 2), op("y", 3, 4)];
    let id;
    {
        let mut j = open(dir.path());
        id = j.record(change("two", ops.clone())).unwrap().id;
        // y is undone, x fails, and the rollback of y fails too.
        let mut fa = FailAfter {
            inner: fake_after(&ops),
            n: 1,
        };
        let err = j.undo(id, &mut fa).unwrap_err();
        assert!(matches!(
            err,
            JournalError::ApplyFailed {
                rolled_back: false,
                ..
            }
        ));
    }
    let mut j = open(dir.path());
    assert_eq!(j.entry(id).unwrap().status, EntryStatus::Unknown);
    assert_eq!(j.get(id), Err(JournalError::Unsettled(id)));
    assert!(ids(&j).is_empty());
    let mut fake = fake_after(&ops);
    assert_eq!(j.undo(id, &mut fake), Err(JournalError::Unsettled(id)));
    assert_eq!(j.unsettled().len(), 1);
    j.resolve(id, Resolution::Applied).unwrap();
    assert!(matches!(
        j.resolve(id, Resolution::Applied),
        Err(JournalError::InvalidTransition { .. })
    ));
    j.undo(id, &mut fake).unwrap();
}

#[test]
fn compare_and_set_conflicts() {
    let dir = TempDir::new("cas");
    let ops = vec![op("x", 1, 2), op("y", 3, 4)];
    let mut j = open(dir.path());
    let id = j.record(change("two", ops.clone())).unwrap().id;
    let mut fake = fake_after(&ops);
    // Someone else changed y since.
    fake.values
        .insert(("test.area".into(), "y".into()), Value::Int(99));

    let err = j
        .undo_checked(id, &mut FakeApplier::default(), &mut fake)
        .unwrap_err();
    match &err {
        JournalError::StateChanged {
            id: eid,
            stale,
            rolled_back,
        } => {
            assert_eq!(*eid, id);
            assert!(rolled_back);
            assert_eq!(stale.len(), 1);
            assert_eq!(stale[0].key, "y");
            assert_eq!(stale[0].expected, Value::Int(4));
            assert_eq!(stale[0].actual, Some(Value::Int(99)));
        }
        e => panic!("{e:?}"),
    }
    assert!(err.to_string().contains("changed since"));
    // Nothing was written; the failure is in the history.
    assert!(fake.log.is_empty());
    let e = j.entry(id).unwrap();
    assert_eq!(e.status, EntryStatus::Applied);
    assert!(matches!(
        &e.history.last().unwrap().kind,
        TransitionKind::UndoFailed { failure: Failure::StateChanged { keys } } if keys == &["y"]
    ));

    // Plain undo keeps its original error, and the applier's own
    // compare-and-set protects y.
    let err = j.undo(id, &mut fake).unwrap_err();
    assert!(matches!(
        err,
        JournalError::ApplyFailed {
            error: ApplyError::Conflict(_),
            rolled_back: true
        }
    ));
    assert_eq!(value(&fake, "y"), Value::Int(99));
    assert_eq!(value(&fake, "x"), Value::Int(2));

    // Redo conflicts are typed.
    fake.values
        .insert(("test.area".into(), "y".into()), Value::Int(4));
    j.undo_checked(id, &mut fake.clone_values(), &mut fake.clone_values())
        .unwrap();
    let mut fake = fake_after(&ops);
    fake.values
        .insert(("test.area".into(), "x".into()), Value::Int(1));
    fake.values
        .insert(("test.area".into(), "y".into()), Value::Int(7));
    assert!(matches!(
        j.redo(id, &mut fake),
        Err(JournalError::StateChanged { .. })
    ));
    assert!(j.entry(id).unwrap().can_redo());
}

trait CloneValues {
    fn clone_values(&self) -> FakeApplier;
}
impl CloneValues for FakeApplier {
    fn clone_values(&self) -> FakeApplier {
        FakeApplier {
            values: self.values.clone(),
            ..FakeApplier::default()
        }
    }
}

#[test]
fn pending_commit_abort_and_reconcile() {
    let dir = TempDir::new("pending");
    let cfg = JournalConfig::machine();
    let (a, b, c);
    {
        let mut j = FileJournal::open(dir.path(), cfg.clone()).unwrap();
        a = j
            .begin(change("a", vec![op("x", 1, 2)]), RecordOptions::default())
            .unwrap()
            .id;
        b = j
            .begin(change("b", vec![op("y", 1, 2)]), RecordOptions::default())
            .unwrap()
            .id;
        c = j
            .begin(change("c", vec![op("z", 1, 2)]), RecordOptions::default())
            .unwrap()
            .id;
        j.commit(a).unwrap();
        j.abort(b, "access denied").unwrap();
        assert!(matches!(
            j.commit(b),
            Err(JournalError::InvalidTransition { .. })
        ));
        // Crash before c's outcome.
    }
    let mut j = FileJournal::open(dir.path(), cfg).unwrap();
    assert_eq!(j.entry(a).unwrap().status, EntryStatus::Applied);
    assert_eq!(j.entry(b).unwrap().status, EntryStatus::Aborted);
    assert_eq!(j.entry(c).unwrap().status, EntryStatus::Pending);
    assert_eq!(
        ids(&j),
        [a.0],
        "list() shows only what ChangeRecord can describe"
    );
    assert_eq!(j.unsettled().iter().map(|e| e.id).collect::<Vec<_>>(), [c]);
    j.resolve(c, Resolution::Applied).unwrap();
    assert!(j.unsettled().is_empty());
    assert_eq!(ids(&j), [c.0, a.0]);
}

#[test]
fn queries_page_and_filter() {
    let dir = TempDir::new("query");
    let mut j = open(dir.path());
    for i in 0..7 {
        let area = if i % 2 == 0 {
            "network.dns"
        } else {
            "power.plan"
        };
        let scope = if i < 3 { Scope::User } else { Scope::Machine };
        j.record(change(
            &format!("c{i}"),
            vec![ChangeOp {
                area: area.into(),
                key: "k".into(),
                scope,
                before: Value::Int(0),
                after: Value::Int(1),
            }],
        ))
        .unwrap();
    }
    j.record_with(
        NewChange::irreversible("forget wifi"),
        RecordOptions {
            area: Some("network.wifi".into()),
            ..RecordOptions::default()
        },
    )
    .unwrap();

    let q = Query {
        limit: 3,
        ..Query::default()
    };
    let p1 = j.query(&q).unwrap();
    assert_eq!(
        p1.entries.iter().map(|e| e.id.0).collect::<Vec<_>>(),
        [8, 7, 6]
    );
    let p2 = j
        .query(&Query {
            before: p1.next,
            ..q.clone()
        })
        .unwrap();
    assert_eq!(
        p2.entries.iter().map(|e| e.id.0).collect::<Vec<_>>(),
        [5, 4, 3]
    );
    let p3 = j
        .query(&Query {
            before: p2.next,
            ..q.clone()
        })
        .unwrap();
    assert_eq!(
        p3.entries.iter().map(|e| e.id.0).collect::<Vec<_>>(),
        [2, 1]
    );
    assert_eq!(p3.next, None);

    let net = j
        .query(&Query {
            area: Some("network".into()),
            ..Query::default()
        })
        .unwrap();
    assert_eq!(
        net.entries.iter().map(|e| e.id.0).collect::<Vec<_>>(),
        [8, 7, 5, 3, 1]
    );
    let not_prefix = j
        .query(&Query {
            area: Some("net".into()),
            ..Query::default()
        })
        .unwrap();
    assert!(not_prefix.entries.is_empty());
    let machine = j
        .query(&Query {
            scope: Some(Scope::Machine),
            ..Query::default()
        })
        .unwrap();
    assert_eq!(
        machine.entries.iter().map(|e| e.id.0).collect::<Vec<_>>(),
        [7, 6, 5, 4]
    );
    assert_eq!(j.entry(ChangeId(8)).unwrap().scope, Scope::User);
    assert_eq!(
        j.entry(ChangeId(99)),
        Err(JournalError::NotFound(ChangeId(99)))
    );
}

// ---------------------------------------------------------------- faults

fn file_len(j: &FileJournal<TestClock>) -> u64 {
    std::fs::metadata(live_file(j)).unwrap().len()
}

#[test]
fn failed_write_or_flush_leaves_no_trace() {
    let dir = TempDir::new("fault-write");
    let mut j = open(dir.path());
    j.record(NewChange::irreversible("one")).unwrap();
    let len = file_len(&j);

    j.faults.fail_next_write = Some(7);
    assert!(matches!(
        j.record(NewChange::irreversible("torn")),
        Err(JournalError::Storage(_))
    ));
    assert_eq!(file_len(&j), len);
    assert_eq!(ids(&j), [1]);

    j.faults.fail_next_flush = true;
    assert!(j.record(NewChange::irreversible("unflushed")).is_err());
    assert_eq!(file_len(&j), len);

    // Still healthy: the id of the failed records is reused (they never
    // existed), and the log reads back cleanly.
    assert_eq!(
        j.record(NewChange::irreversible("two")).unwrap().id,
        ChangeId(2)
    );
    drop(j);
    let j = open(dir.path());
    assert_eq!(j.open_report().torn_tail_bytes, 0);
    assert_eq!(ids(&j), [2, 1]);
}

#[test]
fn failed_rollback_stops_writing_until_reopen() {
    let dir = TempDir::new("fault-poison");
    let mut j = open(dir.path());
    j.record(NewChange::irreversible("one")).unwrap();
    j.faults.fail_next_write = Some(9);
    j.faults.fail_truncate = true;
    assert!(j.record(NewChange::irreversible("torn")).is_err());
    let err = j.record(NewChange::irreversible("refused")).unwrap_err();
    assert!(err.to_string().contains("restart OxidePanel"), "{err}");
    drop(j);
    let mut j = open(dir.path());
    assert_eq!(j.open_report().torn_tail_bytes, 9);
    assert_eq!(ids(&j), [1]);
    j.record(NewChange::irreversible("two")).unwrap();
}

#[test]
fn undo_whose_outcome_was_not_recorded_shows_as_interrupted() {
    let dir = TempDir::new("fault-undo");
    let ops = vec![op("x", 1, 2)];
    let mut fake = fake_after(&ops);
    let id;
    {
        let mut j = open(dir.path());
        id = j.record(change("x", ops.clone())).unwrap().id;
        // UndoStarted lands, the undo applies, then the outcome's append
        // fails and cannot be truncated away (as if the app crashed).
        j.faults.skip_writes = 1;
        j.faults.fail_next_write = Some(3);
        j.faults.fail_truncate = true;
        let err = j.undo(id, &mut fake).unwrap_err();
        assert!(err.to_string().contains("took effect"), "{err}");
        assert_eq!(value(&fake, "x"), Value::Int(1), "the undo did happen");
        // In memory exactly as on disk: interrupted.
        assert_eq!(j.entry(id).unwrap().in_flight, Some(Operation::Undo));
    }
    let mut j = open(dir.path());
    let e = j.entry(id).unwrap();
    assert_eq!(e.status, EntryStatus::Applied);
    assert_eq!(e.in_flight, Some(Operation::Undo));
    assert!(!e.is_settled());
    // A checked retry sees the values already restored and settles it.
    let rec = j
        .undo_checked(id, &mut fake.clone_values(), &mut fake.clone_values())
        .unwrap();
    assert!(matches!(rec.state, ChangeState::Undone { .. }));
    assert!(j.entry(id).unwrap().is_settled());
}

/// Records a change in `dir`, then undoes (or with `redo`, undoes and
/// redoes) it with the outcome's append failing as in a crash. Returns the
/// id and the fake, which holds the effect of every attempt.
fn interrupted(dir: &Path, ops: &[ChangeOp], redo: bool) -> (ChangeId, FakeApplier) {
    let mut fake = fake_after(ops);
    let mut j = open(dir);
    let id = j.record(change("c", ops.to_vec())).unwrap().id;
    if redo {
        j.undo(id, &mut fake).unwrap();
    }
    j.faults.skip_writes = 1;
    j.faults.fail_next_write = Some(3);
    j.faults.fail_truncate = true;
    let result = if redo {
        j.redo(id, &mut fake)
    } else {
        j.undo(id, &mut fake)
    };
    assert!(matches!(result, Err(JournalError::Storage(_))));
    (id, fake)
}

#[test]
fn failed_retry_of_an_interrupted_undo_stays_unsettled() {
    let ops = vec![op("x", 1, 2), op("y", 3, 4)];

    // (a) Plain undo retried after the undo had in fact completed: the
    // applier's compare-and-set refuses, and the entry becomes unknown.
    let dir = TempDir::new("retry-plain");
    let (id, mut fake) = interrupted(dir.path(), &ops, false);
    let mut j = open(dir.path());
    assert!(matches!(
        j.undo(id, &mut fake),
        Err(JournalError::ApplyFailed {
            error: ApplyError::Conflict(_),
            ..
        })
    ));
    drop(j);
    let mut j = open(dir.path());
    assert_eq!(j.entry(id).unwrap().status, EntryStatus::Unknown);
    assert!(!j.entry(id).unwrap().can_undo());
    j.resolve(id, Resolution::Undone).unwrap();
    assert!(j.entry(id).unwrap().can_redo());

    // (b) Checked undo when only part of it had happened.
    let dir = TempDir::new("retry-half");
    let (id, mut fake) = interrupted(dir.path(), &ops, false);
    fake.values
        .insert(("test.area".into(), "x".into()), Value::Int(2));
    let mut j = open(dir.path());
    assert!(matches!(
        j.undo_checked(id, &mut fake.clone_values(), &mut fake.clone_values()),
        Err(JournalError::StateChanged { .. })
    ));
    drop(j);
    let mut j = open(dir.path());
    assert_eq!(j.entry(id).unwrap().status, EntryStatus::Unknown);
    j.resolve(id, Resolution::Applied).unwrap();

    // (c) Redo retried after the redo had completed.
    let dir = TempDir::new("retry-redo");
    let (id, mut fake) = interrupted(dir.path(), &ops, true);
    let mut j = open(dir.path());
    assert_eq!(j.entry(id).unwrap().in_flight, Some(Operation::Redo));
    assert!(j.redo(id, &mut fake).is_err());
    drop(j);
    let mut j = open(dir.path());
    assert_eq!(j.entry(id).unwrap().status, EntryStatus::Unknown);
    j.resolve(id, Resolution::Applied).unwrap();
    assert!(j.entry(id).unwrap().can_undo());
}

#[test]
fn crc32_standard_check_value() {
    assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
}

#[test]
fn failed_compaction_keeps_the_old_generation() {
    let dir = TempDir::new("fault-compact");
    let mut j = open(dir.path());
    j.record(NewChange::irreversible("one")).unwrap();
    let generation = j.header.generation;
    j.faults.fail_next_write = Some(20);
    assert!(j.compact().is_err());
    assert_eq!(list_generations(dir.path()).unwrap(), [generation]);
    j.record(NewChange::irreversible("two")).unwrap();
    j.faults.fail_next_flush = true;
    assert!(j.compact().is_err());
    assert_eq!(list_generations(dir.path()).unwrap(), [generation]);
    j.compact().unwrap();
    assert_eq!(list_generations(dir.path()).unwrap(), [generation + 1]);
    drop(j);
    assert_eq!(ids(&open(dir.path())), [2, 1]);
}
#[test]
fn a_failed_compaction_that_cannot_be_removed_is_emptied() {
    // The flush fails after every byte landed, and a scanner holding the
    // new file refuses its deletion: a complete newer file would win over
    // the live one at the next open, dropping what is recorded after.
    let dir = TempDir::new("fault-compact-stuck");
    let mut j = open(dir.path());
    j.record(NewChange::irreversible("one")).unwrap();
    let generation = j.header.generation;
    j.faults.fail_next_flush = true;
    j.faults.fail_remove = true;
    assert!(j.compact().is_err());
    j.faults.fail_remove = false;
    let stuck = generation_path(dir.path(), generation + 1);
    assert_eq!(std::fs::metadata(&stuck).unwrap().len(), 0, "emptied");
    // Emptied, it can never be taken for the journal: writing goes on.
    j.record(NewChange::irreversible("two")).unwrap();
    drop(j);
    assert_eq!(ids(&open(dir.path())), [2, 1]);
}

#[test]
fn a_failed_compaction_that_cannot_be_emptied_stops_writing() {
    // As above, and emptying fails too: the complete newer file stays.
    let dir = TempDir::new("fault-compact-full");
    let mut j = open(dir.path());
    j.record(NewChange::irreversible("one")).unwrap();
    let generation = j.header.generation;
    j.faults.fail_next_flush = true;
    j.faults.fail_remove = true;
    j.faults.fail_truncate = true;
    assert!(j.compact().is_err());
    let stuck = generation_path(dir.path(), generation + 1);
    assert!(std::fs::metadata(&stuck).unwrap().len() > 0);
    // Nothing is recorded where the next open would not find it.
    assert!(j.record(NewChange::irreversible("two")).is_err());
    drop(j);
    let j = open(dir.path());
    assert_eq!(ids(&j), [1]);
    assert_eq!(j.header.generation, generation + 1);
}
