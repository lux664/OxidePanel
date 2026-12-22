# Protocol 6: machine environment variables and the Control Panel redirect

> This is a design record written during development. The reviews, research and
> prototypes it cites are not in this repository.

Status: **approved (revision 2, second review "ready to implement"), with the conditions folded in as revision 3: R2-1 and the four suggestions. The helper side is implemented against fakes (revision 4 records where the code differs from this text, section F; revision 5 folds in the helper code review's R1, R2 and can-waits, B.3 and section F); the UI side is not started.**

It adds three things to the helper's closed request set:
- machine-wide environment variables, `PATH` included (part A);
- Switch B of the Control Panel redirect (part B);
- an honest reply for an action Windows has not confirmed (C.4).

Both features are owner decisions recorded in `CLAUDE.md`. Revision 2 answers the review `docs/reviews/protocol-6-design-review.md`; section D says, item by item, where each answer is and which suggestions are declined. Revision 3 answers its second review (section E).

**Read with:**
- `docs/design/elevated-helper.md` sections 3.6, 3.8, 4.1, 7 and 8;
- `docs/research/api-power-system.md` section 7;
- `docs/research/control-panel-redirect.md` sections 2.1 and 7.

**Tags:**
- **[D]** documented; where it is recalled and not re-fetched, it says so;
- **[I]** inferred;
- **[U]** unverified, needs a real run;
- **[C]** read in the code.

---

## Summary

| | Environment variables | Control Panel redirect |
|---|---|---|
| Requests | `SetMachineEnvVar { name, value, expected_current }`, `DeleteMachineEnvVar { name, expected_current }` | `SetControlPanelRedirect { enabled }`, `GetControlPanelRedirect` |
| Fixed target | `HKLM\SYSTEM\CurrentControlSet\Control\Session Manager\Environment` | IFEO `control.exe` key, 64-bit and 32-bit views |
| What the request carries | a validated name, a bounded value, an explicit type | one bool, or nothing |
| What the helper derives | nothing: the key is a constant | the stub path: `oxide-redirect.exe` beside its own executable, in canonical form |
| Undo | possible for an accepted change: inverses restore saved bytes and are exempt from the forward policy (A.6). Except after the digest key is lost or replaced (A.7), when `payload\` fails its check (A.8), or after a later outside change (`Conflict`) | possible, except restoring a redirect to a stub that is missing or no longer protected (B.6), the removal of a stale-ours value (B.3), or after a later outside change (`Conflict`) |
| Journalled by | the helper | the helper |
| Secrecy | values only in `payload\`, whose read access the helper checks; records hold a keyed digest with a key id | nothing secret |
| Enabled by | the owner's action in the UI | the owner's action in the UI, behind a second confirmation; no development switch (B.2) |

---

## Part A. Machine-wide environment variables

### A.1 What the owner decided, and what that overrides

`CLAUDE.md` says: machine-wide environment variables, `PATH` included, are editable through the helper; every change is undoable; deleting a variable asks for confirmation.

This supersedes option A of `elevated-helper.md` 3.8 ("no machine environment writes"). 3.8 calls a free-form variable write "a privilege-escalation primitive in all but name". That risk does not go away. A.3 states it in full so the approval is an informed one.

### A.2 Wire shapes

New `op-proto` types:

```rust
/// A machine variable's name. Validated by `EnvName::check` (A.4).
pub struct EnvName(String);

/// REG_SZ or REG_EXPAND_SZ. Always explicit; the helper never picks or
/// changes it on its own.
pub enum EnvKind { Plain, Expandable }

/// A value's text. Serialised as a plain string.
/// `Debug` prints `EnvText(<redacted>)`; there is no `Display`.
pub struct EnvText(String);

pub struct EnvValue { kind: EnvKind, text: EnvText }

/// What the UI last read, for the conflict guard (3.6 step 3).
/// A plain SHA-256 over the canonical bytes of A.5. It crosses the pipe and
/// is never stored. `Debug` redacts the digest.
pub enum EnvExpect { Absent, Present { kind: EnvKind, sha256: [u8; 32] } }
```

New `Request` variants, appended after `SetSystemTime`:

```rust
SetMachineEnvVar    { name: EnvName, value: EnvValue, expected_current: EnvExpect },
DeleteMachineEnvVar { name: EnvName, expected_current: EnvExpect },
```

A new `Snapshot` variant, appended. Replies reuse `Reply::Applied { journal_id, before, after }` and `Reply::Undone` with it:

```rust
/// A machine variable as the journal and the UI may see it: never its data.
Snapshot::MachineEnv(EnvSnap)
pub enum EnvSnap {
    Absent,
    Present { kind: EnvKind, key_id: [u8; 8], digest: [u8; 32] },  // A.7
}
```

`Conflict { actual }` carries the same value-free snapshot. On `Conflict` the UI reads the variable again itself (HKLM `Environment` is readable by Users).

Two variants rather than `Set { value: Option<_> }`:
- deletion has its own validation (no value) and its own policy row (A.5);
- the UI's confirmation belongs to exactly one wire shape.

### A.3 The closed-set rule, and the risk this exception carries

**An exception, stated as one.** `CLAUDE.md` says no request may carry an arbitrary path, registry key or command line. A `PATH` value is a list of paths, and machine variables select code for privileged processes. This part is therefore an **owner-approved exception** to that rule, not an instance of it. Request to the main session: add the exception next to the rule in `CLAUDE.md`, pointing here.

**What the exception keeps.** The helper is never a confused deputy for these requests:
1. **Fixed location.** The registry location is a compile-time constant: the key above, `KEY_QUERY_VALUE | KEY_SET_VALUE`, 64-bit view. No field selects a hive, key, view or subkey, and the helper never creates or deletes a key.
2. **Opaque data.** The value is stored as given. The helper never splits it on `;`, never expands `%…%`, and never resolves, stats, opens, lists or executes anything named in it. Reads use `RRF_NOEXPAND`.
3. **Shape-only validation.** Length, characters, type and the name policy of A.5 are all that is checked.

**What the exception does not prevent.** Every process started afterwards reads these values, services and elevated programs included. A same-user attacker who injects into the UI (design section 8, row 1) can send any request in the set. Variables that make privileged processes run code of the attacker's choosing:

| Variable or group | Consumer and effect |
|---|---|
| `ComSpec` | what `cmd`/`system()` run, in elevated and SYSTEM processes |
| `windir` | used in scheduled-task actions run as SYSTEM; the per-user copy is a known UAC-bypass family [I] |
| `PSModulePath` | PowerShell, also as SYSTEM, auto-loads modules from it |
| `PATH`, `PATHEXT` | a user-writable directory placed early, or a new extension, picks what elevated programs and scripts run |
| `TEMP`, `TMP` | where SYSTEM-run installers and services unpack and start files; a user-writable directory invites planting [I] |
| `COR_*`, `CORECLR_*`, `DOTNET_STARTUP_HOOKS`, `DOTNET_ADDITIONAL_DEPS`, `DOTNET_SHARED_STORE` | load a DLL into .NET processes |
| `JAVA_TOOL_OPTIONS`, `_JAVA_OPTIONS`, `JDK_JAVA_OPTIONS`, `NODE_OPTIONS`, `NODE_PATH`, `PYTHONSTARTUP`, `PYTHONPATH`, `PYTHONHOME`, `PERL5OPT`, `PERL5LIB`, `RUBYOPT` | runtime start-up options and search paths |
| `__COMPAT_LAYER`, `OPENSSL_CONF`, `OPENSSL_ENGINES`, `QT_PLUGIN_PATH` | compatibility shims, crypto engine and plugin loading in third-party programs |
| `OXIDEPANEL_*` | OxidePanel's own development opt-ins, read from the environment |

**What limits it.** A.6's policy does three things:
1. It refuses Set on every name in that table except `PATH`, `PATHEXT`, `TEMP` and `TMP` (the closed list is in A.6), and both Set and Delete on every name Windows defines itself.
2. The UI asks for an extra confirmation, naming the risk, before changing those four.
3. Everything else is allowed plainly.

Beyond the policy:
- Every change is journalled, with the acting-for SID and PID, and can be undone.
- The helper exists only after a UAC prompt the owner approved for this session.

**What still gets through.**
- **The lists are not a boundary.** No list is complete (3.8), and the UI confirmation is not enforced by the helper: an injected UI skips it. The residual risk, `PATH` above all, is what the owner accepts with this decision.
- **No `PATH` entry check.** Checking `PATH` entries for admin-only-writable directories (3.8 option C) would need the helper to resolve paths, against point 2 above. It is not part of this design.

### A.4 Static validation (`Request::validate`)

**Name (`EnvName::check`), exact rule:**
- 1 to 255 UTF-16 units;
- every character in U+0021..=U+007E (printable ASCII, no space);
- except `=` and `%`.

Windows allows far longer and freer names (registry value names up to 16,383 characters [D, recalled]). This rule is a strict subset of what Windows accepts. Names outside it are shown read-only, with "Edit in Windows' dialog".

**Value (`EnvText`):**
- 1 to **16,383 UTF-16 units**;
- no control characters (`char::is_control`: NUL, CR, LF, TAB and the rest).

**Why 16,383.** Windows allows 32,767 characters per variable [D, `SetEnvironmentVariable` documentation, recalled]. But one request must fit one 64 KiB frame, and an oversize frame is session-fatal (3.4). Postcard sends UTF-8: at most 3 bytes per UTF-16 unit, so 16,383 units take at most 49,149 bytes. The UI checks the same limit before sending (`check_size` [C]).

**Kind:** required, and the enum makes anything else undecodable.

**Value rules that protect later expansion and parsing** (refused, not only warned about):
- An `Expandable` value that names its own variable (`%Path%` inside `Path`, case ignored) is refused. When the session environment is built, the reference stays literal or expands to nothing [U], and for `Path` System32 drops out of every new process.
- In `Path` and `PATHEXT`, `"`, `<`, `>` and `|` are refused. They are illegal in Windows path components, and they are cmd metacharacters for batch files that do `set PATH=%PATH%;…`.
- `&` and `^` are legal in paths and are **not** refused. Batch files that splice `PATH` unquoted can still misparse them; that stays a known limit.

**Error text never contains the value.** `InvalidParameter.reason` names a rule ("longer than 16383 characters"), never the text or a piece of it. Names may appear; values never.

### A.5 The bytes: canonical form, digests, restore

Registry string data is raw bytes. It may lack its terminator, have an odd length, contain an embedded NUL, or hold unpaired surrogates, which a Rust `String` cannot hold. One rule, used by the UI and the helper alike:

1. **Read raw.** Use `RegQueryValueExW` with no expansion; the type and the exact data bytes are what count. No normalisation anywhere.
2. **Editable.** A live value is **editable** only if:
   - its type is REG_SZ or REG_EXPAND_SZ;
   - its data has even length;
   - it has at most one NUL unit, and only as the last unit;
   - the units before it are valid UTF-16;
   - that text passes A.4 (length, characters and the A.4 value rules).

   Any other value is shown read-only, and the helper refuses Set and Delete on it (A.6). This is the "refused up front" rule: a change is accepted only over a value its undo can restore through the same paths.
3. **Digests** (the UI's `EnvExpect` SHA-256 and the record's keyed digest) are taken over `type (u32 LE) || data bytes exactly as stored`. So a value without a terminator and the same text with one are different values. That is correct: they are different bytes.
4. **Writing from a request:** UTF-16LE of the text plus one NUL unit.
5. **Restoring from a payload** (undo, redo): the saved type and data bytes, written back byte for byte. A restore is therefore byte-exact by construction, whatever the bytes were.

### A.6 Live checks, policy and undo (handler, in the 3.6 order)

**Forward `SetMachineEnvVar` / `DeleteMachineEnvVar`:**
0. **Key.** Check `payload\` (A.8), then load the digest key; if **no** key file exists, create it (A.7). This comes first because the conflict check and the reply's snapshots need digests. So a first request that is then refused by conflict or policy may leave a key file behind; it holds no value, so that is harmless.
1. **Resolve.**
   - Find the value whose name equals the request's name ignoring ASCII case. Windows treats environment names case-insensitively, and the registry treats value names that way too [D, recalled].
   - An existing value is written under its **stored** spelling; a new one under the request's spelling.
2. **Editable.**
   - If the live value exists and is not editable (A.5 step 2), answer `PolicyDenied("this variable can only be changed in Windows' own dialog")`.
   - A value of another registry type (REG_MULTI_SZ, REG_DWORD, REG_BINARY) falls under this too.
3. **Conflict.** Compute the live `EnvExpect` (A.5 step 3). If it differs from `expected_current`, answer `Conflict { actual }` with the value-free snapshot.
4. **Name policy (forward only).** Names match ignoring ASCII case. The lists are closed: a name not listed falls in the last row.

   | Names | Set | Delete |
   |---|---|---|
   | `JAVA_TOOL_OPTIONS`, `_JAVA_OPTIONS`, `JDK_JAVA_OPTIONS`, `NODE_OPTIONS`, `NODE_PATH`, `PYTHONSTARTUP`, `PYTHONPATH`, `PYTHONHOME`, `PERL5OPT`, `PERL5LIB`, `RUBYOPT`, `DOTNET_STARTUP_HOOKS`, `DOTNET_ADDITIONAL_DEPS`, `DOTNET_SHARED_STORE`, `__COMPAT_LAYER`, `OPENSSL_CONF`, `OPENSSL_ENGINES`, `QT_PLUGIN_PATH`, and every name starting `COR_`, `CORECLR_` or `OXIDEPANEL_` | **refused** | allowed |
   | `ComSpec`, `windir`, `PSModulePath` | **refused** | **refused** |
   | Names Windows defines itself: `SystemRoot`, `SystemDrive`, `ProgramFiles`, `ProgramFiles(x86)`, `ProgramW6432`, `CommonProgramFiles`, `CommonProgramFiles(x86)`, `CommonProgramW6432`, `ProgramData`, `ALLUSERSPROFILE`, `PUBLIC`; the per-user names `USERPROFILE`, `APPDATA`, `LOCALAPPDATA`, `HOMEDRIVE`, `HOMEPATH`, `HOMESHARE`, `USERNAME`, `USERDOMAIN`, `USERDOMAIN_ROAMINGPROFILE`, `COMPUTERNAME`, `LOGONSERVER`; `OS`, `DriverData`, `NUMBER_OF_PROCESSORS`, and every name starting `PROCESSOR_` | **refused** | **refused** |
   | `Path`, `PATHEXT`, `TEMP`, `TMP` | allowed, after the UI's extra confirmation | **refused** |
   | Every other name that passes A.4 | allowed | allowed, after the UI's delete confirmation |

   - **Set refused (code-loading names):** `PolicyDenied("<name> can make programs run other code, so OxidePanel does not set it for the whole machine; set it for your account only, or in Windows' own dialog")`. The per-user route is written by the UI itself, with no helper.
   - **Set or Delete refused (`ComSpec`, `windir`, `PSModulePath`, the Windows-defined names):** `PolicyDenied("Windows defines <name> and its own programs rely on it; OxidePanel does not change or delete it")`.
   - **Delete refused (`Path`, `PATHEXT`, `TEMP`, `TMP`):** `PolicyDenied("Windows needs <name>; it can be edited but not deleted")`.
5. **Journal, then write** (A.7). Then reply `Applied { before, after }`.

**Inverses (undo and redo) are not forward requests.** The helper builds them itself from the payload. They are:
- **exempt from the name policy** (step 4) and from A.4's text rules;
- checked for integrity instead:
  - the payload's name equals the record's;
  - the payload's `before` bytes give the record's `before` keyed digest (A.7);
  - the type is REG_SZ or REG_EXPAND_SZ.

They restore exactly the bytes the registry held before. They never cross the pipe, so the frame limit does not apply to them. This makes every accepted change undoable:
- **Delete of a code-loading name:** the inverse Set is a payload restore, so it is not refused.
- **Create of a name such as an absent `TEMP`:** the inverse Delete is a payload restore, so it is not refused.
- **No new code-loading values:** the exemption cannot introduce one. A payload holds only bytes the registry held before, and the admin-only payload is checked against the record.

The inverse still gets the generic 7.4 checks:
- the record is committed and not already undone;
- live state equals `record.after` (by keyed digest), otherwise `Conflict`;
- a new record with `undoes = id`.

That new record's payload is the forward payload with before and after swapped.

### A.7 Journal records, payload and the digest key

**Record** (readable by every user; design 7.1):

```rust
Change::MachineEnvVar { name: EnvName, to: EnvSnap }   // appended to `Change`
before: Snapshot::MachineEnv(EnvSnap)                   // value-free
after:  Snapshot::MachineEnv(EnvSnap)
```

**Payload**, one per record, in `payload\<id>.bin`, written durably before the record, as today:

```rust
struct EnvPayload {
    stored_name: String,                  // the spelling in the registry
    before: Option<(u32 /*type*/, Vec<u8> /*data*/)>,
    after:  Option<(u32, Vec<u8>)>,
}
```

Values live here and nowhere else, as raw bytes, including the value a delete removed.

**Keyed digest:**

```
digest = HMAC-SHA256(key, "oxidepanel-env-v1" || 0x00 || UTF-16LE(upper-ASCII(name)) || 0x0000
                          || type (u32 LE) || data bytes)
key_id = first 8 bytes of HMAC-SHA256(key, "oxidepanel-env-key-id")
```

**Why the name is in the input.** Equal values in two variables then give unrelated digests.

**What the log still shows.** A variable that returns to an earlier value shows the same digest again, so a user who reads the log can tell. A per-record nonce would hide that, but then a live digest could no longer be compared with a stored one by plain `Snapshot` equality, which conflict detection, undo, redo and reconciliation all use. The leak is accepted: it reveals that a value repeated, never what it was, and the current value is readable from HKLM by every user anyway.

**The key: one rule for creation, loss and rotation.**
- **Where.** `payload\env-digest.key`: 32 random bytes from `ProcessPrng` (or `BCryptGenRandom`).
- **Created** only by a forward `SetMachineEnvVar`/`DeleteMachineEnvVar` (A.6 step 0), and only when no key file exists:
  - `create_new`, with an explicit protected DACL (owner Administrators; SYSTEM and Administrators full; nothing else), never inherited;
  - after the payload read check of A.8;
  - read back, with its DACL verified, before first use.
- **Only loaded, never created,** by start-up reconciliation, undo and redo.
- **Missing, unreadable, failing its DACL check, or with a `key_id` other than a record's:**
  - undo and redo of that record answer `PolicyDenied("this change can no longer be checked, so it is not undone")`;
  - a pending record reconciles to `Unknown`;
  - a forward request creates a new key only if **no** key file exists. A key file that exists but fails a check is never replaced; the forward request answers `JournalUnavailable` and the owner repairs the installation.
- **Not rotated.** There is no rotation in normal use. Deleting the key file by hand (an administrator's act) is a rotation: the next forward change creates a new key, and older records become un-undoable with the reason above. The `key_id` makes that a clear refusal, never a misleading `Conflict`.

The check order in undo is: `key_id` first, then digests.

**Retention.**
- Payloads are never deleted today, so `payload\` keeps past values indefinitely, readable by admins only. That includes overwritten or deleted secrets, which also persist in backups and Volume Shadow Copies of the volume.
- Current values are already readable by every user from HKLM. Past values are what the journal keeps that the registry forgot.
- Proposal, a **release gate** for protocol 6 rather than an implementation gate:
  - `op-journal`'s retention cap (count and size; oldest records dropped with their payloads) applies to the helper journal;
  - the uninstaller's "remove settings" step deletes `%ProgramData%\OxidePanel\journal\payload\`.
- During development the owner accepts "past values stay under `payload\`", which A.8 makes a checked fact.

### A.8 The read check on `payload\`

The helper's journal check (`check_admin_only_writable` [C]) looks at write and replace rights only. Until now that was enough. With this protocol `payload\` holds secret values in plain text and the digest key. So:

- **At open, and again before creating the key or writing any environment payload,** the helper checks `payload\`:
  - owner Administrators, SYSTEM or TrustedInstaller;
  - not a reparse point;
  - protected DACL;
  - no ACE allowing any read right (`FILE_READ_DATA`, `FILE_READ_EA`, `FILE_READ_ATTRIBUTES`, `READ_CONTROL`, `GENERIC_READ`, `GENERIC_ALL`, `MAXIMUM_ALLOWED`) to any SID other than those three.
- **When it fails:**
  - environment requests, and their undo and redo, answer `JournalUnavailable` (bare: `HelperError` is frozen and carries no reason, so the UI states the cause, "the undo history's private folder can be read by other accounts", section F);
  - every other kind of request keeps working, as today (its payloads are less sensitive and were already stored there);
  - the UI says "Repair the installation".
  - Nothing is written to `payload\` for environment requests while the check fails.
- **The key file** gets the same check each time it is loaded (A.7).

### A.9 Secrecy, end to end

Values appear only in:
- the request on the pipe;
- the registry;
- `payload\` (admins only, checked by A.8).

| Place | How values are kept out |
|---|---|
| `machine.log` records | `EnvSnap` holds a key id and a keyed digest only |
| Replies | `Applied`/`Undone`/`Conflict` carry `Snapshot::MachineEnv` only |
| `HelperError` text | the A.4 rule for `reason` |
| Debug output anywhere | `EnvText` and `EnvExpect` redact in `Debug`; no `Display` |
| Toasts, History notes | composed from the name and the kind of change |
| `oxidepanel.log` | the UI logs the request kind, name and error variant, never `{:?}` of a value-bearing type (redaction is the backstop) |
| The page | values masked by default (`CLAUDE.md`), revealed per variable |

Names may appear in all of these. Crash dumps of the elevated helper may hold values in memory (not assessed; see A.13).

### A.10 The settings-change broadcast

**Who and how.** The UI sends it, on a worker thread, after each `Applied` or `Undone` for an environment change:

```
SendMessageTimeoutW(HWND_BROADCAST, WM_SETTINGCHANGE, 0, "Environment", SMTO_ABORTIFHUNG, 5000)
```

Microsoft's "Environment Variables" page documents this message and parameter [D, recalled]. Replies within 500 ms are coalesced into one broadcast.

**Also once at UI start, or after it reconnects to a helper,** when `machine.log` (readable by Users) shows an environment record committed or reconciled after the last one this UI knows it broadcast for. This covers a UI that died before broadcasting, and a commit found by reconciliation. A broadcast is idempotent.

**Why not the helper:**
- The timeout applies per window, so a slow desktop could hold the single-threaded helper past the UI's 45 s hard timeout.
- The UI is always in the session the change is for.
- Medium integrity reaches Explorer [I].

**A failed broadcast does not fail the change.** The toast says: "Programs started from now on see the change. Programs already running, and services until they restart, keep the old value" [I].

### A.11 Fake backend

Implemented as `MachineEnvBackend` and one `EnvVault` that merges the key store and the folder check (section F):

```rust
trait MachineEnvOs: Send {
    /// The value whose name equals `name` ignoring ASCII case: its stored
    /// name, registry type and raw data bytes (no expansion).
    fn read(&self, name: &str) -> BResult<Option<RawEnv>>;
    fn write(&mut self, stored_name: &str, reg_type: u32, data: &[u8]) -> BResult<()>;
    fn delete(&mut self, stored_name: &str) -> BResult<()>;
}
trait DigestKeyStore: Send {
    fn load(&self) -> BResult<Option<[u8; 32]>>;      // checks DACL (A.8)
    fn create(&mut self) -> BResult<[u8; 32]>;         // create_new, explicit DACL
}
trait PayloadAcl: Send { fn private(&self) -> BResult<bool>; }   // A.8
```

**The fakes:**
- `MachineEnvOs`: a `BTreeMap` keyed by upper-cased name, holding `(stored_name, type, bytes)`. It accepts arbitrary bytes (odd lengths, embedded NULs, lone surrogates) so A.5 can be tested. It supports failure injection on the n-th write and a write counter.
- `DigestKeyStore`: a fixed key, a missing key, a key with another id, or a key that fails its check.
- `PayloadAcl`: true or false.

**The real implementations:** the existing `reg` module on the constant key; `op_proto::win::acl` extended with a read-rights check; `ProcessPrng`.

Tests use invented values only.

### A.12 Tests (all against fakes)

1. **Static validation:**
   - names: empty, 256 units, space, `=`, `%`, U+007F, non-ASCII, `=C:`;
   - values: empty, 16,384 units, CR, LF, TAB, NUL;
   - a self-referencing `Expandable` value;
   - `"<>|` in `Path`/`PATHEXT`;
   - `&` and `^` accepted.

   In every case the invented value does not occur in `reason`.
2. **Frame size.** The largest valid request encodes under `MAX_FRAME_LEN`; also as a property test.
3. **Redaction.** `{:?}` of every new type, request, reply and error, the bytes of a `FileJournal` `machine.log` written by these tests, and op-app's toast and History strings never contain the invented value.
4. **Matrix.** Create, change and delete, each through apply → undo → redo. The fake bytes match exactly after each step.
5. **Canonical bytes (A.5):**
   - live values with an odd length, an embedded NUL or a lone surrogate are refused for Set and Delete, with no write;
   - a value with no terminator can be changed, and undo restores it **without** a terminator, byte for byte;
   - `EnvExpect` over terminated and unterminated forms differs.
6. **Case and type:**
   - `path` writes `Path`;
   - `Plain` over `Expandable`, then undo, restores `Expandable` and the literal `%VAR%` bytes;
   - REG_DWORD and REG_MULTI_SZ values are refused.
7. **Conflict:** a stale `expected_current` gives `Conflict` and no write; undo after an outside change gives `Conflict`.
8. **Policy and undo (A.6):**
   - every row of the policy table, forward, with every listed name and prefix, in other letter cases too (`programfiles(x86)`, `Processor_Level`);
   - delete of `JAVA_TOOL_OPTIONS`, then undo: restored (Set exempt);
   - create of an absent `TEMP`, then undo: deleted (Delete exempt);
   - redo of both;
   - a payload whose bytes do not match `record.before`: refused.
9. **Key:**
   - created once by a forward request; stable across reopen;
   - reconciliation and undo never create one;
   - missing key, other `key_id`, or a key failing its check: undo and redo refused with the "can no longer be checked" reason, never `Conflict`; pending records reconcile to `Unknown`;
   - an existing key failing its check is never replaced.
10. **Payload read check:** with `private() == false`, environment requests and their undo answer `JournalUnavailable` and write nothing; a hibernation change still works.
11. **Crash points:** pending after write; reconciliation by keyed digest.
12. **Broadcast (op-app):**
    - one per applied or undone environment reply, coalesced, never on the UI thread;
    - once at start when the log shows an un-broadcast record;
    - a failing broadcaster leaves the change reported as done.
13. **Confirmations (op-app):**
    - Delete is sent only after the delete confirmation;
    - changes to `Path`, `PATHEXT`, `TEMP` and `TMP` only after the extra confirmation;
    - cancel sends nothing.

### A.13 What only a real run can show [U]

- The elevated write lands, and the stored spelling and type survive. Does `RegSetValueExW` with a differently cased name keep the stored case?
- Explorer picks up the broadcast: a new `cmd.exe` sees the change, an open one does not. How long the broadcast takes.
- A REG_EXPAND_SZ `PATH` round-trips byte for byte.
- `env-digest.key` and `payload\` have the DACLs A.7 and A.8 expect on a real install.
- What Windows Error Reporting keeps in a crash dump of the elevated helper (it may hold values).

All of these run only with the owner, on invented variable names, and are undone in the same session.

---

## Part B. Control Panel redirect, Switch B

### B.1 Wire shapes

New `Request` variants, appended after the environment ones:

```rust
SetControlPanelRedirect { enabled: bool },
GetControlPanelRedirect,
```

New types and replies, appended:

```rust
pub enum DebuggerValue {
    Absent,
    /// REG_SZ equal to `"<canonical stub path>"` (quoted, B.3), ignoring case.
    Ours,
    /// Anything else: another value, another type, or another redirection
    /// form (B.3). SHA-256 of what was read: a path or command, not secret.
    Other { digest: [u8; 32] },
}
pub struct IfeoView { key_present: bool, debugger: DebuggerValue }
pub struct RedirectState { native: IfeoView, wow32: IfeoView }

pub enum StubState { Ready, Missing, NotRegularFile, NotProtected, NotLocalFixedVolume }
pub struct RedirectStatus { state: RedirectState, stub: StubState }

Snapshot::Redirect(RedirectState)
Reply::ControlPanelRedirect(RedirectStatus)   // answer to Get only
```

**No `expected_current`.** The only value ever written or removed is `Ours`, and `Other` in a view the request would write is refused (B.4). There is nothing of anyone else's to overwrite.

**No-ops.** These answer `Reply::Done` and write no record:
- enable when both views are already `Ours`;
- disable when neither view is `Ours` and neither holds a stale-ours value (B.3).

### B.2 Who can turn it on: no development switch

Revision 1 proposed a runtime gate, `OXIDEPANEL_ENABLE_UNVERIFIED`, and called it owner-only. That was false: the helper's environment comes from the elevated token's environment block, which a same-user process (or `SetMachineEnvVar` itself) can influence [I]. Revision 2 has **no development switch for Switch B.** It is turned on by:

1. **The owner's action** in the UI, behind a second confirmation that states the warnings of research section 7.
2. **The helper's own checks** (B.4): stub present, a regular file, canonical, on a local fixed volume, admin-only-writable; no foreign value in a view it would write.

**What keeps the real backend unreachable during development** is the existing helper opt-in: a debug build starts no helper unless `OXIDEPANEL_ALLOW_ELEVATED_HELPER=1`, which only the owner sets. Tests use the fake.

**Why that environment variable is acceptable when revision 1's was not.** Revision 1's switch was read by the *elevated helper* and decided what the helper may *do*; anyone who can shape the environment would hold that decision. `OXIDEPANEL_ALLOW_ELEVATED_HELPER` is read by the *unelevated debug UI*, before it asks for elevation, and decides only whether a development build may *ask*. Whoever can set it in the UI's environment can already run code as the owner, and the owner must still approve the UAC prompt. It is a guard against accidents in development, not a security boundary, and a release build does not read it.

`OXIDEPANEL_*` is on the Set-refused list (A.6), so `SetMachineEnvVar` cannot set any OxidePanel opt-in.

**What an injected UI can do with this request:** point `control.exe` at OxidePanel's own protected stub. That is bounded, journalled, and undone by a disable. It is the same exposure as every other request in the set.

**Release gate (not a switch).** The UI does not show Switch B in a release until the live tests of research section 8, the antivirus check included, have passed. That is a decision on the release, recorded in the release checklist, and it is not a runtime setting.

### B.3 Canonical stub path, and what counts as `Ours` and `Other`

**The stub path.**
1. Open `oxide-redirect.exe` in the directory of `GetModuleFileNameW(NULL)` with `FILE_FLAG_OPEN_REPARSE_POINT`.
2. Require a regular file (not a directory, not a reparse point).
3. Take `GetFinalPathNameByHandleW(FILE_NAME_NORMALIZED | VOLUME_NAME_DOS)` and strip the `\\?\` prefix.
4. Require a local fixed volume (`GetDriveTypeW == DRIVE_FIXED`, no UNC, no `subst` or mapped drive). IFEO runs the stub for every account, SYSTEM included, which cannot see mapped drives.
5. Require `check_admin_only_writable` (6.2) on that path.

Writing, comparing and the uninstaller all use this canonical form. A short (8.3) or differently spelled launch path therefore does not turn our own value into `Other` [I: whether `GetModuleFileNameW` returns short names after `ShellExecuteEx` is unverified]. With the stub missing, the path compared against is built from the helper's own folder made canonical the same way (the final path of the helper's own file, which always exists), never from `GetModuleFileNameW` as returned (revision 5, review R2).

**`Ours`:** the view's root `Debugger` value is REG_SZ and equals `"<canonical stub path>"` (quoted), compared ignoring case.

**`Other`** covers any of these in a view:
- a root `Debugger` of any other value or type;
- `UseFilter` set to a non-zero value;
- a subkey holding `FilterFullPath` together with `Debugger` (the path-filtered form, which may take precedence over the root value [U]);
- a `MonitorProcess` value.

An `Other` value that is **ours by shape** and names another directory (an older or removed install) is **stale ours**. Disable may remove it, and only disable (open question 2). Revision 5 (review R1 and C1):
- **Ours by shape**, decided on the text alone: REG_SZ, exactly `"<path>"` with nothing before the opening quote or after the closing one, and `<path>` is `X:\...\oxide-redirect.exe`: a drive letter, `:\`, at least one folder, non-empty components, none `.` or `..`, no `/`, no `\\?\`, UNC or device form, no character a file name cannot hold (so no `:` stream either). No key that is `foreign` (filter, `UseFilter`, `MonitorProcess`) is ever stale ours.
- **Only then is the disk asked**, about the value's folder: first `GetDriveTypeW` of its root (a drive that is not fixed, a mapped share included, is plain `Other` and never opened); then each folder from the root down, without following it: the first missing one makes it missing, and a link (junction, symbolic link) or file on the way makes the value plain `Other`. Only a path of plain folders gets 6.2's check. A registry-supplied UNC or network path, or a link that could lead to one, is therefore never opened.
- It is stale ours if the folder is **missing** (the install was removed: left alone, `control.exe` would fail for every account and the folder could be recreated by whoever can write its nearest parent), or is a plain folder that is **admin-only-writable** by 6.2. A folder others can change, a link, or one that cannot be checked is plain `Other`.
- The record of that removal **cannot be undone** (`stale_removed`, B.6): restoring a path whose folder is gone or may no longer be protected would recreate the privilege-escalation hole.
- An enable refused because of stale ours alone says so in its own sentence (B.4).

Otherwise it is plain `Other`.

### B.4 Live checks and order

**Enable:**
1. **Stub.** B.3 steps 1–5, else `PolicyDenied`:
   - "OxidePanel's redirect program is missing; reinstall OxidePanel";
   - "OxidePanel's folder can be changed without administrator rights, so it cannot redirect Control Panel";
   - "OxidePanel must be installed on a local drive to redirect Control Panel".
2. **Read both views.** `Other` in either view answers `PolicyDenied("another program already redirects Control Panel; OxidePanel leaves it alone")`; when every `Other` view is stale ours, `PolicyDenied("an older OxidePanel left a redirect to Control Panel; switch the redirect off first")` (revision 5, review C2).
3. Both views `Ours`: `Done`.
4. **Journal `Pending`.** `before` is the observed state; `after` has both views `{ key_present: true, debugger: Ours }`.
5. **Write each view that is not yet `Ours`,** the 64-bit view first:
   - `RegCreateKeyExW` on the constant path (the record's `created_key` comes from the read in step 2: the views whose key was absent, section F);
   - then `RegSetValueExW("Debugger", REG_SZ, "\"<canonical stub>\"")`.

   A shared key makes the second write a same-value write.
6. **Read back.**
   - Both views `Ours`: `Committed`.
   - Otherwise roll back (B.5) and answer `Os`, `Aborted` or `Unknown`.

**Disable** (a forward request, not an undo):
1. No stub check: turning it off must work without the stub.
2. **Read both views.** Neither `Ours` and no stale ours: `Done`. An `Other` view that is not stale ours is left untouched.
3. **Journal `Pending`.**
4. **For each `Ours` (or stale-ours) view:**
   - delete the root `Debugger` value; `ERROR_FILE_NOT_FOUND` counts as success (shared view);
   - **never** delete the `control.exe` key: a forward disable cannot know who created it. Key deletion happens only on undo of an enable (B.6).
5. **Read back,** then `Committed`, or roll back.

**With an unavailable journal** (`JournalUnavailable`), both are refused, like every machine change: the journal-first rule holds. The recovery path for a broken install is then the manual step (B.8) or the uninstaller.

**Get:**
- Reads both views and the stub state.
- **Never the reason the helper starts.** The UI's start-up health check reads both views itself, unelevated (HKLM is readable by Users).
- The UI also reads a `Pending` or `Unknown` `ControlPanelRedirect` record in `machine.log` (readable by Users). It then shows "active, from an interrupted change" rather than a plain "active", until a helper settles it.

### B.5 Partial failure and rollback

- The order is 64-bit view, then 32-bit view.
- If the second write fails, the first view goes back to its `before`:
  - delete `Debugger` if it was `Absent`;
  - delete the key only if this request created it (it was absent in the read before the write, section F) and it is empty;
  - a view that cannot go back (a disable's rollback with the stub gone, or a stale value) makes the answer `Os { ROLLBACK_FAILED }` with an `Unknown` record.
- **Outcome:** `Os { code, record: Aborted }`, or `Unknown` if the rollback fails.
- Disable rolls back symmetrically.
- **A half state is harmless while the stub exists.** One view redirects and the other does not; the health check shows "partly on".

### B.6 Who journals it, records, undo

**The helper journals,** like every other machine change. Four reasons:
1. **Crash recovery exists only in the helper's journal** (7.3): a crash between write and reply leaves a `Pending` record. A UI-written record after the reply would leave, after the same crash, a machine-wide hook on every `control.exe` launch with no record anywhere.
2. **The prior state is observed** by the process that writes, right before it writes.
3. **One undo path:** `UndoMachineChange` and `RedoMachineChange`.
4. **The research's reason does not apply:** it wanted no HKCU writes from the helper, and this touches only the helper's own machine journal.

**Record:**

```rust
pub struct ViewFlags { native: bool, wow32: bool }
Change::ControlPanelRedirect {                 // appended to `Change`
    enabled: bool,
    changed: ViewFlags,      // the views this change wrote or removed `Ours` in
    created_key: ViewFlags,  // enable: where the key was absent before it (so it creates it)
    stale_removed: ViewFlags // disable: where it removed a stale-ours value
}
before: Snapshot::Redirect(observed)
after:  Snapshot::Redirect(written)
```

`created_key` is set per view where the read before the enable found no key, so the enable creates it; for an undo of an enable it names the keys that undo deletes (empty but for our value). It is decided at planning, like the record's `after`, which the read-back compares exactly (section F). There is no payload: the prior state is all undo needs. With shared views (one key, B.11) a write to the 64-bit view shows in both, and both are marked changed.

**`Other` in records.** Revision 1 said "`Other` never reaches a record". That was wrong: a disable's `before` holds an untouched `Other` view. Undo handles that view as below.

**Reconciliation** (as on `main` [C]):
- `live == after` → `Reconciled(Committed)`;
- otherwise `Unknown`.

Only a committed record can be undone. An `Unknown` redirect record cannot; a fresh disable clears the hook.

**Undo of an enable** (a disable):
- Removes `Ours` from the views the enable changed.
- Deletes the key only where `created_key` is set, and only if it is empty; `ERROR_FILE_NOT_FOUND` counts as success.
- In every other case the key stays:
  - a fresh disable;
  - an enable record that is `Unknown`;
  - an enable record that retention has dropped.

**Undo of a disable** (an enable):
- Restores `Ours` **only in the views that disable changed**. A view the disable left untouched, `Other` included, is ignored: it is not this change's business.
- The stub check (B.3) still applies. This is the one documented exception to "undoable": restoring a redirect to a stub that is now missing, unprotected or not local would break `control.exe` or hand it to a replaceable binary. Undo then answers `PolicyDenied` with the B.4 sentence.
- **A disable that removed stale ours** (B.3) is never restored in that view. Undo restores `Ours` in the views where the disable removed `Ours` (`changed` without `stale_removed`) and leaves the stale view absent; with none, undo answers `PolicyDenied("this change cannot be undone")`. Restoring the first view only is consistent with restoring `Ours`, never another path.

### B.7 Refusal codes

| Situation | Answer |
|---|---|
| Stub missing, not regular, not local, or folder not protected (enable, undo of disable) | `PolicyDenied` (B.4 sentences) |
| `Other` in a view the request would write (enable) | `PolicyDenied`; its own sentence when every `Other` is stale ours (B.4) |
| Already in the requested state | `Done`, no record |
| Journal location fails its check | `JournalUnavailable`, nothing written |
| Registry write or delete fails | `Os { code, record }` (B.5) |
| Undo when live state is not `record.after` | `Conflict { actual: Snapshot::Redirect(…) }` |
| Undo of a disable that removed only stale ours | `PolicyDenied("this change cannot be undone")`; a mixed one restores `Ours` only (B.6) |

### B.8 Uninstall and recovery (requests to the installer)

- The Inno Setup uninstaller (elevated) removes `Debugger` from both views **only if it is `Ours`** in the canonical form of B.3. It deletes the key only if it is empty.
- The settings page and the uninstaller show the manual recovery step (`reg delete … /v Debugger`).

### B.9 Fake backend

```rust
enum IfeoBitness { Native, Wow32 }
trait IfeoOs: Send {
    fn read(&self, view: IfeoBitness) -> BResult<IfeoView>;           // classifies per B.3
    fn create_key(&mut self, view: IfeoBitness) -> BResult<bool>;     // true = created now
    fn set_debugger(&mut self, view: IfeoBitness, stub: &StubPath) -> BResult<()>;
    fn delete_debugger(&mut self, view: IfeoBitness) -> BResult<()>;  // NotFound is Ok
    fn delete_key_if_empty(&mut self, view: IfeoBitness) -> BResult<bool>;  // NotFound is Ok
    fn stub(&self) -> BResult<(StubPath, StubState)>;
}
```

- **`StubPath`** has no public constructor from a string. The real one comes from B.3.
- **The fake** holds two keys, each `{ present, values, subkeys }`, with a `shared` switch for the mirrored case. It also supports:
  - failure injection per operation and per view;
  - a stub state.

### B.10 Tests (all against fakes)

1. **Enable from clean:**
   - both keys are created, `Ours` is written and nothing else;
   - undo deletes both keys;
   - with separate and with shared views.
2. **Enable with a key holding other IFEO values:**
   - undo removes only `Debugger`;
   - a fresh disable never deletes a key.
3. **`Other` forms:**
   - a root value, `UseFilter`, a filter subkey with `Debugger`, `MonitorProcess`: enable refused, no write;
   - a disable leaves an `Other` view untouched;
   - **undo of that disable restores `Ours` in the changed view and ignores the `Other` one.**
4. **Stale ours:**
   - removed by disable only when under an admin-only directory;
   - its undo is refused;
   - a mixed disable (`Ours` in one view, stale ours in the other): undo restores `Ours` in the first view only.
5. **Canonical path:** a short-name and a long-name spelling of the same stub are both `Ours`.
6. **Stub:** missing, directory, reparse point, unprotected, not local:
   - enable refused;
   - undo of a disable refused with the same sentence;
   - disable works in every stub state.
7. **Idempotence:** enable twice and disable twice give `Done` with no record the second time.
8. **Partial failure:**
   - second view fails → first rolled back, `Aborted`;
   - rollback also fails → `Unknown`;
   - the same for disable.
9. **Matrix:**
   - apply → undo → redo for enable and disable;
   - undo after an outside change → `Conflict`;
   - an `Unknown` record cannot be undone.
10. **Crash points:** reconciliation gives `Committed` or `Unknown`. The UI shows "active, from an interrupted change" for a `Pending` or `Unknown` record (op-app).
11. **Get and the health check never start the helper** (op-app).
12. **Closed set:** neither variant carries a path; golden bytes.

### B.11 What only a real run can show [U]

VM only, or with the owner at the PC, as `CLAUDE.md` decides. No session switches it on.

- Whether the 64-bit and 32-bit IFEO keys are one key, and whether `KEY_WOW64_32KEY` addresses `WOW6432Node`.
- Whether a `UseFilter` filter subkey takes precedence over a root `Debugger`.
- What `GetModuleFileNameW` returns after `ShellExecuteEx`, and that the canonical form matches the uninstaller's. (The helper no longer depends on the first: its folder is taken from its own file's final path.)
- The first real redirect test: if its folder is removed while `Debugger` still names it, disable must remove the dangling value (B.3); the run plan ends with a disable, checked before teardown.
- That `control.exe` (both bitnesses) starts the stub, and how the routes of research 1.2 behave.
- **The antivirus reaction** on a test PC: warn, block, quarantine, or a silent revert. A silent revert must show as "inactive" in the health check.
- That the uninstaller removes exactly our values, and that disable with the stub deleted restores a working `control.exe`.

---

## Part C. Shared

### C.1 Protocol version

- `PROTOCOL_VERSION` goes from 5 to 6.
- The handshake stays **exact match with no negotiation** (3.3). In both directions the helper answers `VersionMismatch` and exits, and the UI latches it and asks for a restart [C].
- No request needs a fallback.

### C.2 Enum layout

- Every new variant is **appended**: `Request`, `Reply` (C.4), `Snapshot`, and the journal's `Change`. Existing variants keep their postcard bytes; `SetSystemTime` is the last `Request` today [C].
- The golden-bytes test gains the new variants and asserts version 6.
- `HelperError` is unchanged.

### C.3 The journal across versions

**Fixed before protocol 6, in its own commits** (`eba5714`, `6c7f75e`), with no protocol change. The helper's `machine.log` now follows `op-journal`'s rules (documented on `op_helper::journal::LOG_MAGIC`):
- a file header with a format version, a minimum reader version and a CRC;
- each frame: a frame magic, its length, a CRC of those, a CRC of the body;
- a frame failing any check is a torn tail only if no valid frame starts anywhere after it; a torn tail is cut off durably at open, before anything is appended;
- with a valid frame after it, it is damage: unavailable, nothing cut. This covers a length field damaged in the middle of the file;
- a frame that passes every check but does not decode is refused as "written by a newer OxidePanel", never cut;
- a payload file left by a `begin` whose record was torn is kept, and its id is never handed out again.

So a protocol 5 helper that meets a protocol 6 journal:
- refuses the first `MachineEnvVar` or `ControlPanelRedirect` record (a new `Change` variant) as newer;
- answers `JournalUnavailable`;
- never cuts it or reuses an id.

**Header-less logs** (written by builds up to `89a50bd`; none exists outside tests) still open and keep their format, with weaker rules because they have no checksums:
- a last frame that is incomplete or does not decode is a torn tail and is cut;
- damage with decodable records after it is refused;
- a log the old defect already hit opens as damaged (unavailable), not readable.

**Revision 3: converted once, at open** (commit `f15c090`). A header-less log, which a first elevated test run with a build up to `89a50bd` could leave on a test PC, no longer keeps its format:
- if it reads cleanly to its end, the helper rewrites it in the version 1 format at open, through `machine.log.convert.tmp` and `machine.log.convert`, so a crash at any point leaves either the old file or the whole new one. Revision 5 (journal review, second section): the move to `.convert` is write-through, so it is on disk before `machine.log` is touched; an open that finds `.convert` skips the copy when `machine.log` already starts with its content, so records appended before a lost removal are kept; a `.convert.tmp` beside a log that was already touched is treated as `.convert`;
- if it does not read cleanly (a torn or undecodable end, or damage), it is refused as unavailable and nothing is cut. The owner moves it aside by hand, guided by the error.

So after the first open by a protocol 6 helper, every `machine.log` is version 1, and the "newer record refused, never cut" guarantee holds for it. The weaker header-less rules above apply only to the moment of conversion, and they now refuse rather than cut.

**Rule for later formats.** New record kinds need no format bump. A change in the meaning of an existing field needs the format and minimum-reader versions raised. Fields are never added to existing journal structs, because postcard ignores unused trailing bytes.

### C.4 A reply for "asked, not confirmed"

New `Reply` variant, appended:

```rust
/// An action that is not journalled was handed to Windows, and Windows has
/// not confirmed it within the helper's bound; it may still finish.
/// Nothing to undo. Not an error.
Reply::Requested
```

**Used by:** `SyncTimeNow` when `w32tm /resync` has not exited within its 15 s bound.

**UI:**
- a toast, "Asked Windows to sync the clock; it has not confirmed it yet";
- a History note with the same text;
- no failure state on the page, which re-reads the clock.

**Why a new variant.** Protocol 5 has no honest shape for this:
- `Done` claims success;
- `TimedOut` and `Os` with no record make the UI say nothing changed;
- `Os { UNCONFIRMED }` requires an `Unknown` record, by the helper's own invariant [C].

So protocol 5 answers with a `PolicyDenied` whose sentence says what is true (commit `89a50bd`). Protocol 6 replaces that with `Requested`.

### C.5 The helper's one child process

`SyncTimeNow` starts `w32tm.exe /resync` from the system directory (commit `89a50bd`), instead of calling the undocumented `W32TimeSyncNow` export. `elevated-helper.md` 4.1 allows exactly that one program, on its stated conditions; the review of the helper's functions accepted it ("safe to merge"). Its follow-ups are in commit `94b35e9`: an explicit environment built from the Windows and system folders only, a kill-on-close job object, and the reviewer's 4.1 wording. That environment sets `TEMP` and `TMP` to `<Windows>\Temp`, which users can write to (they can create files there, not read or replace other accounts' files); it is not an admin-only folder, and nothing here calls it one. It is acceptable because `w32tm /resync` is not known to use a temporary file and nothing it runs or loads is looked up in `TEMP` (revision 5, review H8; the reasons are in the code).

### C.6 Changes this needs in shared files (requests to the main session)

- **`op-proto`:**
  - the new types and variants;
  - `PROTOCOL_VERSION = 6`;
  - golden bytes;
  - `EnvName::check`, the 16,383-unit constant and the A.5 helpers (canonical bytes, digest input), shared by the UI and the helper;
  - `op_proto::win::acl`: a read-rights check for A.8.
- **`CLAUDE.md`:** the A.3 exception, next to the "no arbitrary path" rule.
- **`elevated-helper.md`:**
  - 3.8: the owner's decision, pointing here;
  - 7.1: payloads hold variable values and the key; the A.8 check;
  - 7.4: retention as a protocol 6 release gate;
  - section 8: update the row "through a setting that selects code", with the A.3 table.
- **Installer:** B.8; `payload\` created with the protected DACL before first use; removal of `payload\` on "remove settings".
- **Release checklist:** Switch B hidden until the research section 8 tests pass (B.2).

---

## D. Answers to the review

**Must change:**

| # | Item | Where answered |
|---|---|---|
| 1 | Undo blocked by the forward policy; refuse un-undoable changes up front; redirect with a foreign view | A.5 step 2 (only editable live values are accepted), A.6 (inverses exempt, integrity-checked), B.6 (undo of disable ignores untouched views; the stub check is the one documented exception) |
| 2 | Journal fix incomplete | C.3; done in its own commits before protocol 6, no protocol change |
| 3 | Key id, name in the HMAC, one key rule | A.7 |
| 4 | Exact bytes hashed, stored, restored | A.5 |
| 5 | The env-var gate was not owner-only; the risk statement left out `ComSpec`, `windir`, `PSModulePath` | B.2 (no development switch), A.3 table, A.6 policy table (refused, confirmed, allowed) |
| 6 | Read check on `payload\` and the key file | A.8, A.7 |

**Should change:**

| Item | Answer |
|---|---|
| Exception wording in `CLAUDE.md` | Accepted (A.3, C.6). |
| Canonical stub path, local fixed volume | Accepted (B.3). |
| Other IFEO forms as `Other` | Accepted (B.3). |
| Key deletion rules | Accepted: only undo of an enable deletes, per `created_key` (B.6). |
| Reconciliation wording | Accepted (B.6). |
| Pending redirect visible to the UI | Accepted (B.4 Get). |
| Disable with a broken journal | Accepted (B.4). |
| Broadcast at start; services keep the old value | Accepted (A.10). |
| Values that break later expansion | Accepted (A.4). |
| Bounds: cite or tag | Accepted: tagged as recalled documentation (A.4); not re-fetched. |
| Retention in backups and shadow copies | Accepted (A.7). |
| Per-record nonce | **Declined** (A.7): it would split the single `Snapshot`-equality path that conflict detection, undo, redo and reconciliation share. The leak it would close (a variable returning to an earlier value) reveals no value. |
| Compile-time cargo feature for Switch B | **Not adopted in that form**, following the main session's direction. There is no switch at all (B.2). In development, the existing helper opt-in keeps the real backend unreachable. In a release, a release-checklist gate keeps Switch B hidden. |

---

## The review's answers to the earlier open questions

The review answered all five; this revision adopts each answer:

1. **Policy lists:** adopted, with the additions (A.6). The lists are now closed and match ignoring ASCII case.
2. **Stale ours:** disable may remove it, as a record that cannot be undone (B.3).
3. **Frame size:** keep the 64 KiB frame and 16,383-unit values (A.4).
4. **Retention:** a release gate, not an implementation gate (A.7).
5. **Authenticode on the stub:** later. If it is ever added, it uses cache-only, no-revocation flags because of the "no network" rule.

What is left for the approver is approval of this revision as a whole.

---

## E. Answers to the second review (revision 3)

| Item | Answer |
|---|---|
| R2-1 (must): Windows-defined names, and the `OS`/`PROCESSOR_*` row | A.6: one row refuses Set and Delete on `ComSpec`, `windir`, `PSModulePath`; another on every Windows-defined name, the per-user ones, `OS`, `DriverData`, `NUMBER_OF_PROCESSORS` and `PROCESSOR_*`. The Set refusal for runtime options names the per-user route. A.12 test 8 covers every name. |
| `w32tm` environment | C.5; commit `94b35e9`. |
| Header-less `machine.log` on a test PC | C.3: converted once at open, or refused without cutting (commit `f15c090`). |
| Mixed stale-ours disable | B.1 and B.4 no-op rule; B.6 undo restores `Ours` only where it removed `Ours`; record gains `changed` and `stale_removed` (B.6); B.10 test 4. |
| Summary wording on undo | Summary table names the exceptions. |

---

## F. Implementation notes (revision 4, helper side)

Where the code (commits after `9c6421c`) differs from the text above, and why. None changes a wire shape, a refusal sentence of A.6 or B.4, or a test of A.12 or B.10.

| Item | In the code |
|---|---|
| A.8 `JournalUnavailable` "with the reason" | Sent bare. `HelperError::JournalUnavailable` carries only its record and is frozen; the UI words the cause. |
| A.11 traits | `MachineEnvBackend` (read, write, delete) and `EnvVault` (`private`, `load_key` answering key, missing or bad, `create_key`). The real ones are logic over thin OS traits (`EnvOs`, `VaultOs`), tested over fakes. |
| A.6 forward path | Planned outside the generic `plan`, from one raw read: the UI's plain digest, the keyed snapshot and the payload's `before` come from the same bytes. The new value travels only in the payload bytes, never in `Change`. Inverses go through `plan`, checked against the record (name, keyed digests, string type) instead of the forward policy. |
| A.7 undo order | `payload\` check, key load (never create), `key_id` of the record, all before the generic live-versus-`after` comparison, so a lost or replaced key is "can no longer be checked", never `Conflict`. |
| A.5 a name the registry matches only by Unicode case folding | Refused as not editable: a write would land on a value the read did not see. |
| B.6 `created_key` | Derived from the read before the enable (key absent), not from the `RegCreateKeyExW` disposition, so the record and the exact `after` are known before the write. B.5's rollback deletes only keys this request created. |
| B.9 `read` | Returns the wire view plus two facts only the helper needs: stale ours, and "the key holds only `Debugger`" (so undo of an enable knows whether the key goes, and its `after` is exact). One classifier serves the fake and the real backend. `stub()` answers the path or the refusal state; `StubPath` has no constructor from text. |
| B.3 stub gone | The value beside the helper still classifies as `Ours`, so disable removes it without the stub. |
| B.6 unknown records | Undo and redo refuse a redirect record that is `Pending` or `Unknown`, or whose undo is: "this redirect change did not finish cleanly, so it is not undone; switch the redirect on or off instead". Unlike other records, it is not settled from live state first. |
| C.4 `Requested` | `TimeBackend::sync_now` answers `Done` or `Requested`; `w32tm` still running after its bound is `Requested`. The UI today answers every success with "Asked Windows to sync the clock", which is true for both. |
| Version | Protocol 5 and 6 peers refuse each other at the hello, both ways (tests in `op-proto` session and `op-helper` channel). |

**Revision 5** (after the helper code review, `docs/reviews/protocol-6-helper-code-review.md` in the shared notes):

| Item | In the code |
|---|---|
| R1 dangling value | `classify` takes an `OldFolder` answer (`Missing`, `AdminOnly`, `Other`) instead of a yes/no; `Missing` and `AdminOnly` both make ours-by-shape stale ours (B.3). Disable removes it; undo of that disable is refused. Tests: a dangling value in both views is removed, enable before that is refused with the stale sentence, enable after it works; a UNC value of our shape is left alone. |
| C1 registry-supplied path | `classify` checks the text first (`local_drive_path`) and calls the folder check only for ours by shape; the real folder check asks `GetDriveTypeW` of the root before opening anything. A test panics if the folder check is called for a UNC, `\\?\`, device, relative, dotted, `/`, stream or argument form. |
| R2 short launch path | `IfeoRaw::module_dir` opens the helper's own file and takes its final path. A live, read-only test compares it with the canonical path of the test binary's folder, and opens a `GetShortPathNameW` spelling of the test binary to check that the final path is the long one (vacuous on a volume without 8.3 names). |
| C2 | The stale sentence (B.4). |
| C5 secrecy | The environment secrecy test also searches every reply, error, `Debug` and record for the digest key (as numbers and hex), and `machine.log` and the payloads for its bytes; `Debug` of `Plan` and `EnvPayload` is tested. The helper writes no log file. |
| C8 | A listed filter subkey that cannot be opened by its name counts as a filter (`foreign`). |
| C9 | `create_reporting` asks only for query and set access. |
| Journal conversion | Write-through move, and the copy skipped when the log already holds `.convert` (C.3). The `FileJournal` doc no longer says nothing is renamed or deleted. |
| H8 `w32tm` `TEMP` | Stays `<Windows>\Temp`, which is **not** admin-only; the code says why that is acceptable and why not `SystemTemp` (C.5). |

Still open from that review: C3 (the digest key is created before the policy checks), C4 (the wording for undo of an aborted record with a lost key), C6 (the delete confirmation should say the old value stays in the undo store), C7 (never run a build up to `89a50bd` after a protocol 6 helper), R3 (whether the two views are one key).

