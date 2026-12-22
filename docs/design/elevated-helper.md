# OxidePanel elevated helper and UI–helper channel

> This is a design record written during development. The reviews, research and
> prototypes it cites are not in this repository.

Status: design for implementation. The channel mechanics were checked with the unelevated prototype in
`research-probes/pipe-prototype/` (46 checks passing in two consecutive runs, results in [Appendix A](#appendix-a-prototype-results)).
Nothing in this work elevated, changed system state or showed a UAC prompt.

Evidence tags used throughout:

| Tag | Meaning |
|---|---|
| **[D]** | Stated in Microsoft documentation; link given at first use and in [References](#references). |
| **[P]** | Demonstrated by the prototype on a test PC (Windows 11 build 26300, unelevated). |
| **[I]** | Inference from documented behaviour or Win32 constants; not checked directly. |
| **[U]** | Unverified. Must be checked before relying on it; listed again in [section 10](#10-open-questions). |

## Summary

1. The UI stays unelevated. The first admin-requiring change starts `op-helper.exe` once, with `ShellExecuteExW` and the `runas` verb, from a worker thread. If the user declines, the call fails with `ERROR_CANCELLED`, nothing changes and nothing retries on its own.
2. **The helper creates the named pipe; the UI connects to it.** The privileged side owns the descriptor, and only the server can read the peer's token through impersonation. That token is what proves which user the helper is acting for.
3. The pipe name carries 128 random bits. The pipe is created with `FILE_FLAG_FIRST_PIPE_INSTANCE`, `PIPE_REJECT_REMOTE_CLIENTS` and one instance only. Its descriptor is `D:P(D;;GA;;;NU)(A;;0x12019b;;;<UI user SID>)S:(ML;;NW;;;ME)`: one non-inheritable instance the UI user may read and write, with no right to add instances or change the DACL.
4. The UI checks that the server PID equals the process it launched. The helper checks the client PID, image path and session, then the client's token (Identification level, expected SID, Medium integrity, not elevated), then a 256-bit session nonce, and only then reveals its protocol version.
5. Wire format: a `u32` length prefix and a postcard body, capped at 64 KiB. A fixed-layout version handshake requires an exact version match. Requests have strictly increasing `u64` ids and run one at a time. Per-request errors are typed. Any framing or protocol fault closes the session and the helper exits.
6. Requests form a closed, typed set, and no field is a path, registry key or command line. Machine `PATH` and free-form machine environment variables would break that rule, so they are left to the owner (3.8). Every parameter is checked statically, then against live state, then against the UI's `expected_current`, before the helper journals and applies the change.
7. The helper exits when the pipe closes or the UI process exits; the prototype saw this within 30 ms. It has no idle timeout. A crash on either side leaves the system in a known state, recovered through the journal; restarting a crashed helper costs a new prompt.
8. Per-user state (HKCU, user environment, per-user startup, the `.cpl` verb) is written only by the UI. Under over-the-shoulder elevation or Administrator Protection the helper runs as a different account, so it must never touch a user profile.
9. The helper is only ever launched from an install directory that only admins can write. Portable builds run without the helper. Machine changes are journalled under `%ProgramData%\OxidePanel\journal`, which only the helper writes. Undo sends a journal id, never values.
10. Code running as the same user can still drive the helper by injecting into the UI. UAC is not a security boundary, and the real limit on what an attacker gains is how narrow the request set is. Some settings are themselves code-execution levers (environment variables, `PATH` order, enabling a service or startup entry whose binary is user-writable); section 8 lists them.

---

## 1. Launch

### 1.1 When

The helper starts only as the direct result of a user action whose change needs admin, such as setting a static DNS server. It never starts at UI launch, in the background, or on a timer. While it runs, every later admin change goes to the same helper, so a session costs one prompt.

### 1.2 How

```text
thread: a worker, never the UI thread (ShellExecuteExW waits while the prompt is up)
SHELLEXECUTEINFOW {
  cbSize, fMask   = SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
  hwnd            = main window (parents the consent UI),
  lpVerb          = "runas",
  lpFile          = <directory of op-app.exe>\op-helper.exe   (absolute; never a PATH search),
  lpParameters    = see 1.3,
  lpDirectory     = %SystemRoot%\System32                      (the helper's CWD is never user-writable),
  nShow           = SW_HIDE,
}
```

* `SEE_MASK_NOCLOSEPROCESS` returns the helper's process handle in `hProcess` [D] ([SHELLEXECUTEINFOW](https://learn.microsoft.com/en-us/windows/win32/api/shellapi/ns-shellapi-shellexecuteinfow)). The UI keeps that handle until the session ends. While it is open, the PID cannot be reused [D] ([Raymond Chen, *When does a process ID become available for reuse?*](https://devblogs.microsoft.com/oldnewthing/20110107-00/?p=11803)), and waiting on it is the UI's second "helper gone" signal. Which access rights the handle carries for an elevated child is undocumented **[U]**; the design needs only `SYNCHRONIZE` and `PROCESS_QUERY_LIMITED_INFORMATION` (for `GetProcessId`).
* Whether `SEE_MASK_FLAG_NO_UI` affects the consent prompt is undocumented **[U]**. It is meant only to suppress shell error boxes. If a test shows it suppresses consent, drop it.
* The helper's manifest declares `requestedExecutionLevel level="requireAdministrator" uiAccess="false"`. A plain `CreateProcess` of it then fails with `ERROR_ELEVATION_REQUIRED` instead of running unelevated by accident [I]. The helper also checks `TokenElevation` at start and exits if it is not elevated.
* The helper is a GUI-subsystem binary with no window, so no console flashes.
* Before launching, the UI checks the install-directory rule ([section 6](#6-install-location-and-portable-mode)) and, once builds are signed, the helper's signature ([2.6](#26-code-signature-once-builds-are-signed)).

### 1.3 Command line

```text
op-helper.exe --pipe \\.\pipe\OxidePanel.Helper.<32 hex> --ui-pid <u32> --ui-sid <S-1-...> --nonce <64 hex>
```

Nothing on it is secret. Any process of the same user can read a process command line, and the consent UI's details view shows it [I]. The helper treats every argument as an untrusted claim:

* `--pipe` must match `^\\\\\.\\pipe\\OxidePanel\.Helper\.[0-9a-f]{32}$` exactly [P].
* `--ui-sid` is parsed into a SID and re-serialised, and only account SIDs (`S-1-5-21-…`, Entra ID `S-1-12-1-…`) are accepted [P]. The descriptor is built only from the re-serialised form, never from the raw text. A raw string such as `S-1-5-21-1)(A;;GA;;;WD` would otherwise inject an ACE into the SDDL. Building the ACL with `SetEntriesInAclW` instead of SDDL text is equally acceptable.
* `--ui-pid` is opened right away (see [5.3](#53-what-is-verified-and-how)).
* `--nonce` is exactly 64 hex characters [P].
* Unknown arguments make the helper exit with a "bad arguments" code [P].

### 1.4 What the prompt shows

With classic UAC, the consent prompt names the program and its publisher. The publisher comes from the Authenticode signature; an unsigned binary shows as "Unknown" with a warning style [I]. A standard user sees a credential prompt for an administrator account instead (over-the-shoulder). With Administrator Protection, the user authorises through Windows Hello [D] ([Administrator protection](https://learn.microsoft.com/en-us/windows/security/application-security/application-control/administrator-protection/)). The exact fields (where the program name comes from, whether the command line appears under "details") are **[U]** and should be recorded during the first manual elevated test the owner approves.

To keep the prompt legible: give the helper the version-resource `FileDescription` "OxidePanel helper" and `ProductName` "OxidePanel" (from `op_core::PRODUCT_NAME`), and keep the command line short.

### 1.5 When the user declines, or the launch fails

| Outcome | Detection | UI behaviour |
|---|---|---|
| Declined | `ShellExecuteExW` returns `FALSE`, `GetLastError() == ERROR_CANCELLED` (1223) [D] ([ShellExecuteExW](https://learn.microsoft.com/en-us/windows/win32/api/shellapi/nf-shellapi-shellexecuteexw)) | Change not applied, nothing journalled. Show inline "Administrator permission was declined" next to the control, with **Try again**. No automatic retry, no re-prompt loop. The next admin action the user starts may prompt again. Declines do not use up the session's "one prompt". |
| Helper missing or not runnable | other `ShellExecuteExW` errors | "OxidePanel's helper could not start (error N). Reinstall or repair." |
| Started but never connects | no connection within 10 s | Treat as failed. The helper gives up on its own after its 10 s accept timeout [P]. |
| Handshake fails | see [3.3](#33-handshake) | "OxidePanel was updated while running; restart it" for a version mismatch. Any other failure is reported as an internal error. |

---

## 2. Channel

### 2.1 Which side creates the pipe: the helper

Both directions were weighed:

* **UI as server, helper as client.** The DACL could allow only `BUILTIN\Administrators`, so no unelevated process could connect, which is attractive. But the elevated side then becomes the client of an object owned by a Medium process. And because only a pipe *server* can impersonate its peer [D] ([ImpersonateNamedPipeClient](https://learn.microsoft.com/en-us/windows/win32/api/namedpipeapi/nf-namedpipeapi-impersonatenamedpipeclient)), the helper could not read the UI's token. It would have to open the UI process by PID, and that is exactly what may fail across accounts ([section 5](#5-different-account-elevation)).
* **Helper as server, UI as client (chosen).** The privileged side creates and owns the descriptor, and it learns the UI's identity from the kernel through Identification-level impersonation [P]. The cost is that the DACL must allow the UI's user, so any process of that user could try to connect. It is stopped by the PID, image, token and nonce checks, and a failed attempt makes the helper exit, which is denial of service at worst [P]. A process of that user can already inject into the UI ([section 8](#8-threat-model)), so allowing the user's SID gives away nothing new.

A bonus of this direction: the production descriptor can be exercised **unelevated**, exactly as it ships, apart from the owner, so the prototype tests the real thing [P].

### 2.2 Name

`\\.\pipe\OxidePanel.Helper.<32 lowercase hex>`: 128 bits from `BCryptGenRandom(BCRYPT_USE_SYSTEM_PREFERRED_RNG)`, generated by the UI. The pipe namespace is machine-wide and enumerable, so the name is not a secret. It only needs to be unguessable before creation, so a squatter cannot create it in advance. If a name is taken anyway, the creation fails (2.4) and the UI's server-PID check fails (2.5) [P].

### 2.3 Security descriptor

```text
D:P(D;;GA;;;NU)(A;;0x0012019b;;;<UI user SID>)S:(ML;;NW;;;ME)
```

| Part | Why |
|---|---|
| `D:P` | Protected DACL: nothing is inherited. Without an explicit descriptor, a pipe gets full control for LocalSystem, administrators and the creator owner, and **read for Everyone and Anonymous** [D] ([Named pipe security and access rights](https://learn.microsoft.com/en-us/windows/win32/ipc/named-pipe-security-and-access-rights)). |
| `(D;;GA;;;NU)` | Deny the NETWORK logon SID. Defence in depth only: the prototype shows **it does not stop an SMB-loopback client** (`\\localhost\pipe\…`). That client keeps the caller's own interactive token: same logon session, INTERACTIVE and LOCAL, no NETWORK SID [P]. `PIPE_REJECT_REMOTE_CLIENTS` is what actually blocks it (2.4). The ACE still helps against a genuine network logon if the flag were ever lost [I]. |
| `(A;;0x12019b;;;SID)` | `FILE_GENERIC_READ` (0x120089), `FILE_WRITE_DATA`, `FILE_WRITE_EA` and `FILE_WRITE_ATTRIBUTES`, for the UI's user only. Deliberately **not** `GENERIC_WRITE`: `FILE_GENERIC_WRITE` includes `FILE_APPEND_DATA` (0x4), which on a pipe is `FILE_CREATE_PIPE_INSTANCE` [I, from winnt.h values], and creating an instance requires that right [D] ([CreateNamedPipeW remarks](https://learn.microsoft.com/en-us/windows/win32/api/namedpipeapi/nf-namedpipeapi-createnamedpipew)). A same-user attempt to add an instance got `ERROR_ACCESS_DENIED` [P]. The client therefore opens with `GENERIC_READ \| FILE_WRITE_DATA`. No `WRITE_DAC` or `WRITE_OWNER` is granted. |
| No ACE for the helper | It already holds the server handle. No ACE for Administrators or SYSTEM either: nobody else needs to open this pipe. |
| `S:(ML;;NW;;;ME)` | Explicit Medium no-write-up label. Objects a process creates get its integrity level [D] ([Mandatory Integrity Control](https://learn.microsoft.com/en-us/windows/win32/secauthz/mandatory-integrity-control)), so an elevated (High) creator would otherwise yield a High label that blocks the Medium UI from writing **[U: confirm with one elevated run]**. Stating Medium explicitly keeps Low-IL processes out: a Low-IL process of the same user got `ERROR_ACCESS_DENIED` [P], and low-integrity principals cannot write medium objects [D]. AppContainer processes are refused because no ACE names `ALL APPLICATION PACKAGES` [I]. |
| Owner | Left to the token default. For an elevated admin token this is normally `BUILTIN\Administrators` **[U]**. The owner gets no extra rights the DACL does not already give, beyond the implicit `READ_CONTROL`/`WRITE_DAC`, and the owner is the helper's account, not the UI's. |

The readback in the prototype, created unelevated, so the owner is the user:
`O:<user>D:P(D;;FA;;;NU)(A;;0x12019b;;;<user>)S:AI(ML;;NW;;;ME)` [P]. `GA` is mapped to `FA` at creation. `AI` appears on the SACL; it is harmless, since nothing below a pipe inherits.

### 2.4 Creation flags

```text
CreateNamedPipeW(name,
  PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED | FILE_FLAG_FIRST_PIPE_INSTANCE,
  PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
  nMaxInstances = 1, out = 64 KiB, in = 64 KiB, timeout = 0,
  &SECURITY_ATTRIBUTES{ descriptor above, bInheritHandle = FALSE })
```

* `FILE_FLAG_FIRST_PIPE_INSTANCE` is **the only thing that stops the helper from silently becoming a second instance of an attacker's pipe** [P]. The prototype's squatter held the name with unlimited instances and the default descriptor (creator owner full control); results:

  | Second creator | Result |
  |---|---|
  | same parameters, no flag (control) | **created**: it joins the squatter's pipe, so the attack is real |
  | same parameters + flag | `ERROR_ACCESS_DENIED` |
  | production parameters (`nMaxInstances = 1`) without the flag | **created**. The docs say instances with a different instance count are refused with `ERROR_ACCESS_DENIED` [D]; on build 26300 the second instance's count was not enforced [P]. |
  | production parameters with the flag | `ERROR_ACCESS_DENIED` |

  A squatter that copies `nMaxInstances = 1` makes the name busy instead (`ERROR_PIPE_BUSY`, 231) [P]. Treat any creation failure as "name taken": exit, and never retry without the flag. In production the creator is an administrator, and the default descriptor grants administrators full control [D], so the same join would succeed for the real helper if the flag were dropped [I].
* `PIPE_REJECT_REMOTE_CLIENTS`: "connections from remote clients are automatically rejected" [D]. Over SMB loopback this flag alone refused the client with `ERROR_ACCESS_DENIED`, while an unprotected control pipe was reachable [P].
* `nMaxInstances = 1`: once the UI is connected, nobody else can connect [P].
* Byte mode plus an explicit length prefix, so the same framing code runs over an in-memory transport in tests [P].
* Overlapped I/O on both ends, so every wait is bounded and can also wait on the peer's process handle [P].
* The UI's client handle is non-inheritable as well. A child the UI starts (`ms-settings:`, `control.exe` pass-through) must never keep the pipe open after the UI exits.

### 2.5 Client open (UI)

```text
CreateFileW(name, GENERIC_READ | FILE_WRITE_DATA, 0, NULL, OPEN_EXISTING,
            FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION, NULL)
```

The client retries `ERROR_FILE_NOT_FOUND` every 20 ms and waits on `ERROR_PIPE_BUSY` with `WaitNamedPipeW`, all within the 10 s budget [P]. `SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION` limits the helper to Identification: it can read the UI's identity and privileges but not act as the UI [D] ([Impersonation levels](https://learn.microsoft.com/en-us/windows/win32/secauthz/impersonation-levels), [CreateFileW](https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-createfilew)). Named-pipe clients default to `SecurityImpersonation` [D]. The helper refuses any client whose token arrives above Identification. That check ensures the UI really asked for the narrower level, and the prototype rejected a plain open [P].

### 2.6 Mutual verification, and what each check proves

**UI verifying the helper** (after `CreateFileW`, before sending anything):

| Check | Proves | Does not prove |
|---|---|---|
| `GetNamedPipeServerProcessId == GetProcessId(hProcess)` [P] ([GetNamedPipeServerProcessId](https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-getnamedpipeserverprocessid)) | The pipe instance was created by the process the shell started for our `runas` request. The PID cannot have been reused because the UI holds `hProcess`. This caught the squatter [P]. | That the process runs our binary unmodified (that rests on the install-directory rule and the signature check), or that it is elevated (not needed: an unelevated impostor gains nothing from the UI). |
| `GetNamedPipeServerSessionId == own session` [P] | The server is in our terminal-services session. | Anything beyond the PID check; cheap consistency only. |
| Helper reply in the handshake | It knows the protocol and echoes its PID. | Nothing cryptographic. |

**Helper verifying the UI** (in this order; any failure means exit with no reply):

| Step | Check | Proves | Does not prove |
|---|---|---|---|
| 0 | At start, `OpenProcess(SYNCHRONIZE \| PROCESS_QUERY_LIMITED_INFORMATION, --ui-pid)` | The claimed UI exists. Holding the handle pins its PID and gives the second "UI gone" signal. | Cross-account success **[U]**, see [5.4](#54-if-the-helper-cannot-open-the-ui-process). |
| 1 | `GetNamedPipeClientProcessId == --ui-pid` [P] ([GetNamedPipeClientProcessId](https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-getnamedpipeclientprocessid)) | The connection was opened by that process. A same-user process that connected first with the right nonce was rejected [P]. A loopback-SMB client reported PID **65279**, a placeholder, and would be rejected here too [P]. | That the bytes come from code the UI author wrote: a handle can be duplicated to another process after opening, and any same-user process can inject into the UI [I]. |
| 2 | `QueryFullProcessImageNameW(ui handle)` equals `<helper's own directory>\op-app.exe`, case-insensitively [P] | The UI is our binary from the same protected directory. Combined with section 6, nobody but an admin could have planted it. | That its memory is unmodified (see step 1). If the handle cannot be opened (5.4), the fallback is the process *name* from `WTSEnumerateProcessesExW`, and **a name proves nothing**: anyone can call a binary `op-app.exe`. In that case only steps 1, 3, 4 and 5 stand. |
| 3 | `GetNamedPipeClientSessionId == helper's session` [P] | Same interactive session. | — |
| 4 | Read the hello frame, then `ImpersonateNamedPipeClient`, `OpenThreadToken(OpenAsSelf = TRUE)`, `RevertToSelf` (abort the process if `RevertToSelf` fails), then query the token [P] | Kernel-sourced facts about the client: impersonation level ≤ Identification, `TokenUser == --ui-sid`, integrity level == Medium (`0x2000`), not elevated, plus the logon-session LUID and session id [P]. Impersonation uses "the security context of the last message read" [D], so it must come **after** the first read. `OpenAsSelf` is required at Identification level [D] ([OpenThreadToken](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-openthreadtoken)). | Which process inside that user's logon session is talking: every process of the user shares the token (an SMB-loopback client showed the *same* logon LUID) [P]. That is why step 1 exists. |
| 5 | Constant-time compare of the hello's 32-byte nonce with `--nonce` [P] | The client saw this launch's command line: no cross-wiring with a stale helper or another OxidePanel instance. | Secrecy against the same user, who can read both command lines. It is a binding, not an authenticator. |
| 6 | Version (3.3) | Both builds speak the same protocol. | — |

**Code signature once builds are signed.** Before launch, the UI verifies the helper with `WinVerifyTrust(WINTRUST_ACTION_GENERIC_VERIFY_V2)` [D] ([WinVerifyTrust](https://learn.microsoft.com/en-us/windows/win32/api/wintrust/nf-wintrust-winverifytrust)). It then checks that the leaf certificate's subject matches the OxidePanel publisher compiled into the UI. Pin the subject plus the issuing CA; pinning a thumbprint would break on certificate renewal. At start, the helper applies the same check to `op-app.exe`. This proves the file on disk was signed by us *at check time*. It does not prove the running image is that file: the file could be replaced between the check and use. Only the install-directory rule closes that gap, because only admins can replace files there. Until builds are signed the check is skipped and the prompt shows an unknown publisher; record this as a known gap.

---

## 3. Protocol

### 3.1 Framing

* `u32` little-endian body length, then the body. Zero length is invalid. Bodies over 64 KiB are rejected before allocation, without reading further [P]. This matches `op_proto::MAX_FRAME_LEN` on the foundation branch.
* Once a length has arrived, the body must arrive within 5 s; otherwise it is a protocol violation [P]. This stops a peer from parking the helper mid-frame.
* Bodies after the handshake are postcard-encoded `serde` types from `op-proto` [P].
* Large lists (journal pages, service lists) are never sent by the helper. The UI reads those directly (Win32 queries are unelevated), so 64 KiB is ample for any request or response.

### 3.2 Messages

```rust
struct RequestFrame  { id: u64, request: Request }
struct ResponseFrame { id: u64, result: Result<Reply, HelperError> }
```

* `id` starts at 1 and must strictly increase. A repeated or decreasing id is a protocol violation.
* Strictly one request in flight. The UI queues; the helper is single-threaded. This keeps the elevated code free of concurrency and makes journal ordering trivial.
* The response echoes the id, and the UI treats a mismatch as fatal [P].

### 3.3 Handshake

The first frame each way has a **fixed binary layout** that does not depend on the postcard enum layout. That way two builds whose `Request` enums differ can still say "wrong version" to each other instead of failing to decode [P]:

```text
ClientHello (UI → helper), 40 bytes:  "OXPH" | protocol_version: u32 LE | nonce: [u8; 32]
ServerHello (helper → UI), 13 bytes:  "OXPH" | protocol_version: u32 LE | status: u8 (0 accepted, 1 version mismatch) | helper_pid: u32 LE
```

* The helper checks the nonce **before** the version. A wrong nonce gets no reply at all, so an unauthenticated peer learns nothing, not even the version [P].
* Version rule: **exact match** of `PROTOCOL_VERSION`. Both binaries always ship together in one directory, so a mismatch means the files were updated under a running UI. On a mismatch the helper replies `status = 1` with its own version and exits [P], and the UI asks the user to restart OxidePanel. No negotiation and no compatibility shims.
* `PROTOCOL_VERSION` is bumped by any change to the request or response types. A golden-bytes test on the foundation branch catches unbumped changes.
* **Delta from the foundation branch:** today `op-proto` has `Request::Hello { protocol_version }` as a postcard variant. Either adopt the fixed layout above, or freeze `Hello` as variant 0 forever with fields `protocol_version: u32, nonce: [u8; 32]` and never reorder it. The fixed layout is recommended. Either way the nonce must be added. See [Appendix B](#appendix-b-changes-requested-in-shared-files).

### 3.4 Error model

Two classes:

1. **Per-request errors**, returned in `ResponseFrame.result`. The session continues:

```rust
enum HelperError {
    InvalidParameter { field: String, reason: String }, // static validation failed; `field` names it
    NotFound { what: String },        // target does not exist now
    Conflict { actual: Snapshot },    // live state != expected_current; nothing changed
    PolicyDenied { reason: String },  // valid but refused (protected service, denylisted variable, unprotected install dir, ...)
    Os { code: u32 },                 // Win32/HRESULT from the backend; change aborted and journalled as such
    TimedOut { last_seen: Snapshot }, // bounded wait inside the helper expired (service stop)
    Unsupported,                      // feature not available on this build/OS
    JournalUnavailable,               // journal location failed its integrity check (section 7); no machine change is made
}
```

2. **Session-fatal faults.** The helper sends no reply, closes and exits: oversize, empty or truncated frames; undecodable bodies or unknown variants; out-of-order ids; any handshake failure; any failure to write a response. The prototype exits with distinct codes and was checked for oversize, truncated and unknown-variant frames [P]. Rationale: an elevated process never tries to resynchronise a stream it no longer understands.

### 3.5 Timeouts

| Where | Value | On expiry |
|---|---|---|
| UI: pipe appears after `ShellExecuteExW` returns | 10 s | launch failed |
| Helper: client connects | 10 s | helper exits [P] |
| Both: hello / hello reply | 5 s | session fatal [P] |
| Both: frame body after its length | 5 s | session fatal [P] |
| Helper: idle between requests | none | the helper stays until the UI goes ([section 4](#4-lifetime)) |
| Helper: bounded OS waits inside a request (service stop/start) | 30 s | `TimedOut { last_seen }`; the journal records the live state |
| UI: per request, soft | 2 s | show progress on the control |
| UI: per request, hard | 45 s (just above the helper's largest bounded wait) | treat the helper as hung: close the pipe and handle it as a crash (4.3) |

### 3.6 The closed-set rule

* Every request is an enum variant with typed fields. **No field may carry a filesystem path, registry key or value name chosen freely, command line, executable name, URL, or script.** Targets are identified by ids that the helper resolves against live state: adapter LUID, service name that exists in the SCM, startup entry `(location enum, value name)` that exists, power setting GUID from a compiled-in allowlist. Any path the helper uses it derives itself: install directory, known folders, fixed registry roots.
* `CLAUDE.md` makes this a hard rule. Two proposed areas cannot meet it as written: machine `PATH` (its entries are paths) and machine environment variables in general (a free-form name and free text). Both are **owner decisions**, set out in [3.8](#38-owner-decisions-machine-path-and-machine-environment-variables). Until the owner decides, they are not part of the request set.
* Settings that decide **which binary runs** get a binary-location policy, even when the request carries only an id. Enabling or starting a service, and enabling a machine startup entry, are refused (`PolicyDenied`) if the executable they would run cannot be resolved, or is not admin-only-writable by the 6.2 rule. Otherwise an injected UI could make SYSTEM, or every user who signs in, run a binary that the same user can replace.
* Validation order inside every mutating handler [P in the prototype handler]:
  1. static validation of every field (shape, length, charset, ranges, denylists);
  2. resolve the target against live state (`NotFound`);
  3. compare live state with `expected_current` (`Conflict`), the optimistic-concurrency guard that also makes undo safe;
  4. policy checks that need live data (protected service, dependants running, directory ACL);
  5. journal `Pending { before, after }`, apply, journal `Committed` or `Aborted`.
* Strings are bounded (names ≤ 256 UTF-16 units unless stated) and rejected if they contain NUL or control characters.

### 3.7 Proposed initial variants for `op-proto`

Proposed for the main session to merge. Per-user operations are deliberately absent: the UI performs them itself ([section 5](#5-different-account-elevation)).

```rust
// ---------------------------------------------------------------- session
Request::Ping                                   -> Reply::Pong
Request::Shutdown                               -> Reply::ShuttingDown   // helper exits after replying

// ---------------------------------------------------------------- network (machine-wide)
Request::SetDnsServers {
    adapter: AdapterLuid(u64),                  // must exist now
    family: IpFamily,                           // V4 | V6
    servers: Vec<IpAddr>,                       // 0..=4, unicast, family-matching, no duplicates; empty = DHCP-assigned
    expected_current: DnsConfig,
}
Request::SetIpv4Config {
    adapter: AdapterLuid,
    config: Ipv4Config,                         // Dhcp | Static { address: Ipv4Addr, prefix_len: u8 /*1..=32*/, gateway: Option<Ipv4Addr> }
    expected_current: Ipv4Config,               // static checks: address/gateway unicast, gateway inside the prefix
}
Request::SetAdapterEnabled { adapter: AdapterLuid, enabled: bool, expected_current: bool }
Request::SetNetworkCategory {
    network: NetworkId(Guid),                   // INetworkListManager network id; must exist
    category: NetworkCategory,                  // Public | Private (DomainAuthenticated is never settable)
    expected_current: NetworkCategory,
}
Request::DeleteWlanProfile {                    // irreversible from the user's view: UI confirms first
    interface: Guid,                            // must exist
    profile: WlanProfileName(String),           // <= 256 chars, must exist as an all-user profile
    expected_profile_digest: [u8; 32],          // SHA-256 of the profile XML the UI listed
}

// ---------------------------------------------------------------- services
Request::SetServiceStartType {
    service: ServiceName(String),               // <= 256, [A-Za-z0-9_.-]+, must exist, Win32 own/share-process service only
    start_type: StartType,                      // Automatic | AutomaticDelayed | Manual | Disabled
    expected_current: StartType,
}
Request::ControlService {
    service: ServiceName,
    action: ServiceAction,                      // Start | Stop | Restart
    expected_state: ServiceState,
}
// Policy for both: refuse drivers; refuse launch-protected (SERVICE_CONFIG_LAUNCH_PROTECTED != NONE);
// refuse a compiled-in denylist (RpcSs, DcomLaunch, RpcEptMapper, LSM, SamSs, EventLog, Power,
// BFE, mpssvc, WinDefend, wscsvc, SecurityHealthService, CryptSvc, ProfSvc, Schedule, ...);
// Stop refuses while dependants are running (UI offers to stop them explicitly first).
// Start, Restart, and any start type other than Disabled refuse unless the service's ImagePath binary
// (and for svchost services, its ServiceDll) resolves and passes the admin-only-writable check (6.2).
// Never: change binary path, account, failure actions, create or delete services.

// ---------------------------------------------------------------- startup entries (machine-wide only)
Request::SetMachineStartupEnabled {
    entry: MachineStartupId,                    // { location: MachineStartupLocation, name: String }
    enabled: bool,                              // writes HKLM ...\Explorer\StartupApproved\{Run,Run32,StartupFolder}
    expected_current: bool,
}
Request::DeleteMachineStartupEntry {            // irreversible from the user's view: UI confirms first
    entry: MachineStartupId,
    expected_data_digest: [u8; 32],             // SHA-256 of the current value data / .lnk bytes
}
// MachineStartupLocation = HklmRun | HklmRun32 (WOW6432Node) | CommonStartupFolder
// `name` is a value name that exists now, or a bare file name (no separators, no "..", no ':')
// that exists now in FOLDERID_CommonStartup, resolved by the helper.
// There is no "create entry" request: that would carry a command line.
// enabled = true is refused unless the entry's executable resolves and passes the admin-only-writable
// check (6.2); otherwise a user-writable binary would run at every user's sign-in. Disabling is always allowed.

// ---------------------------------------------------------------- power (machine-wide)
Request::SetHibernation   { enabled: bool, expected_current: bool }
Request::SetFastStartup   { enabled: bool, expected_current: bool }   // HiberbootEnabled
Request::SetPowerSetting {                      // only for settings whose unelevated write fails with ACCESS_DENIED
    scheme: Guid,                               // must exist
    setting: PowerSettingId,                    // compiled-in allowlist of (subgroup, setting) GUIDs the UI exposes
    source: PowerSource,                        // Ac | Dc
    value: u32,                                 // checked against the live PowerReadValueMin/Max/increment
    expected_current: u32,
}

// ---------------------------------------------------------------- environment variables (machine-wide)
// NOT IN THE INITIAL SET: owner decision required, see 3.8. Until then the UI shows machine variables
// read-only, and "Edit" opens Windows' own dialog (SystemPropertiesAdvanced.exe), which elevates itself.

// ---------------------------------------------------------------- Control Panel redirect
// FEATURE-GATED. Do NOT implement until docs/research/control-panel-redirect.md (branch
// claude/redirect-research-d64409) is merged and its live tests, including the antivirus test, pass.
Request::SetControlPanelRedirect {
    enabled: bool,                              // writes/deletes the IFEO `Debugger` value for control.exe in both
                                                // registry views; the value is "<install dir>\op-redirect.exe",
                                                // derived by the helper, never received
    expected_current: RedirectState,            // Off | On | Foreign(digest) -- refuse to overwrite a Debugger value
                                                // that is not ours
}
// PolicyDenied unless the install directory passes section 6. The per-user .cpl verb override is
// written by the UI, not here.

// ---------------------------------------------------------------- journal
Request::UndoMachineChange { journal_id: u64 } // section 7; carries no values

// ---------------------------------------------------------------- replies
Reply::Pong
Reply::ShuttingDown
Reply::Applied { journal_id: u64, before: Snapshot, after: Snapshot }
Reply::Undone  { journal_id: u64, undoes: u64, before: Snapshot, after: Snapshot }
// Snapshot = one enum with a typed variant per area (DnsConfig, Ipv4Config, bool, StartType,
// ServiceState, EnvValue option, Vec<PathEntry>, RedirectState, ...), so the UI can update its view
// without re-reading.
```

Deliberately **not** in the helper:

* `FlushDnsCache` and `SetActivePowerScheme`: believed to work unelevated **[U]**, so the UI calls them directly. Add a helper variant only if a probe shows `ACCESS_DENIED`.
* WinHTTP machine proxy, firewall rules, scheduled tasks, Winsock/TCP reset and power-scheme create/delete: later phases.
* Anything per-user ([5.2](#52-what-must-stay-in-the-ui-process)).

### 3.8 Owner decisions: machine PATH and machine environment variables

Machine environment variables are read by every process that starts afterwards, services included. Several of them are code-execution levers, so whoever can set them can get code into elevated or SYSTEM processes:

* .NET Framework profilers: `COR_ENABLE_PROFILING` + `COR_PROFILER` + `COR_PROFILER_PATH` load a DLL into every .NET Framework process [I, widely documented as MITRE ATT&CK T1574.012]. There is a .NET Core equivalent (`CORECLR_*`) and startup hooks (`DOTNET_STARTUP_HOOKS`).
* Runtime option variables: `JAVA_TOOL_OPTIONS`, `_JAVA_OPTIONS`, `NODE_OPTIONS`, `PYTHONSTARTUP`/`PYTHONPATH`, `PERL5OPT`, `RUBYOPT`, `PSModulePath` [I].
* `PATH` itself: a new entry, or **moving an existing user-writable entry earlier** (many installers add such entries), lets a same-user process plant `cmd.exe`, `powershell.exe` or a DLL name that elevated processes resolve first [I].

A name denylist cannot enumerate these, and the injected-UI attacker of section 8 can send any request in the set. So free-form `SetMachineEnvVar` amounts to "same-user code can become SYSTEM after one approved prompt". That contradicts the rule in `CLAUDE.md` and the closed-set idea. The options, for the owner:

| Option | What ships | Cost |
|---|---|---|
| **A (recommended for phase 1)** | No machine environment writes in the helper. Machine variables and `PATH` are shown read-only; "Edit" opens Windows' own dialog. | The native page cannot edit machine variables. |
| B | An **allowlist** of named variables with typed values, none of them code levers, each added only after review. Few variables people actually edit qualify, which is why A is recommended. | Small benefit for real work. |
| C | `SetMachinePath { entries, expected_current }` only, with policy: **every entry in the result that is not admin-only-writable (6.2) must keep its old position or move later; every new entry must be an existing, admin-only-writable, absolute local directory; removals are always allowed.** No other variables. | Paths cross the boundary as data. The ACL check is a point-in-time check (only admins can change those ACLs afterwards). Directory-ACL inspection code runs elevated on attacker-chosen strings, so it must be bounded and reject UNC, device and `\\?\` forms. |
| D | Free-form `SetMachineEnvVar` with a denylist | **Not recommended**: it is a privilege-escalation primitive in all but name. |

`DeleteMachineEnvVar` is lower risk, since it cannot introduce a lever, but it could remove a setting that hardens something. It belongs to the same decision.

---

## 4. Lifetime

### 4.1 Normal

* The helper serves until one of: a `Shutdown` request [P]; end of file or a broken pipe on the read [P]; the UI process handle becoming signalled [P]. It waits on the overlapped read event and the UI process handle together, so either signal wakes it.
* The UI sends `Shutdown` while closing and waits up to 2 s for the helper's process handle. In the prototype the shutdown round trip plus exit took 2–8 ms [P]. If the helper is in the middle of a request, that request finishes within its own bound, is journalled, and only then does the helper exit.
* **No idle timeout.** The owner decided the helper stays until the app closes. An idle exit would mean a second prompt later, which breaks "one prompt per session". The helper costs one idle process and one pipe.
* The helper opens no windows. It starts exactly one kind of child process: `<GetSystemDirectoryW>\w32tm.exe /resync`, for `SyncTimeNow` only.
  * It is named by full path, with no search.
  * Its command line is fixed and carries nothing from the request.
  * Its environment is explicit: `PATH`, `SystemDrive`, `SystemRoot`, `TEMP`, `TMP` and `windir`, built from `GetSystemWindowsDirectoryW` and `GetSystemDirectoryW`. It never comes from the helper's own environment.
  * It inherits no handles and shows no window. Its current folder is the system folder.
  * At most one runs at a time. It ends with the helper: it runs in a job object that kills it on close, and it is started suspended until it is in that job.
  * It is waited on for at most 15 s. A run still going after 120 s is ended when the next sync is asked for.
  * Any other child process needs a design change.

  One child of this kind is acceptable: the alternative was the undocumented `W32TimeSyncNow` export, which the main session declined (`docs/design/protocol-6.md`, C.5).

### 4.2 The UI disappears (crash, kill, logoff)

The kernel closes the UI's handles, the helper's read fails with a broken pipe and it exits. The prototype measured 4–28 ms from telling the UI to die to the helper exiting, UI teardown included [P]. If a request was mid-flight, the helper completes or aborts it within its bounds and journals the result before exiting. The next UI start shows the outcome from the journal.

### 4.3 The helper disappears (crash, killed by an admin tool)

The UI's pending or next read returns `Closed`. The prototype measured 2–11 ms [P], and the process handle is signalled. The UI then:

1. marks admin features as "needs permission again" and answers any in-flight request as "outcome unknown";
2. re-reads the live state of whatever that request touched and shows it;
3. on the next admin action, launches a new helper, **which costs a new prompt**. "One prompt per session" cannot survive a helper crash honestly; the UI says why it is asking again.

The new helper runs the journal's pending-entry reconciliation (section 7) before serving.

### 4.4 Other cases

* Sleep and hibernate: nothing special; the handles survive.
* Fast user switching: both processes stay in their session.
* A second OxidePanel instance: the UI is single-instance per session (not specified here). If two UIs ever ran, each would have its own helper with its own random pipe and nonce, and they cannot cross-wire [P, via the nonce and PID checks].
* No job objects: the UI cannot place an elevated process in its own job **[U]**, and the two "gone" signals already cover it.

---

## 5. Different-account elevation

### 5.1 The three cases

| Case | Helper's account | Helper's profile / HKCU |
|---|---|---|
| Administrator using classic UAC (split token) | same user SID, full token | the user's own |
| Standard user, over-the-shoulder credentials | **the other administrator's** account | that administrator's |
| Administrator Protection (on by default via security baselines from the October 2026 update [D]) | a **hidden, system-generated, profile-separated** account with an isolated admin token [D] ([Administrator protection](https://learn.microsoft.com/en-us/windows/security/application-security/application-control/administrator-protection/)) | that hidden account's |

So the helper must never assume that "my HKCU, my `%APPDATA%`, my environment, my mapped drives" belong to the person using OxidePanel.

### 5.2 What must stay in the UI process

Everything per-user, as `CLAUDE.md` already requires:

* anything under HKCU (`HKCU\Software\Classes` overrides including the `.cpl` verb, WinINet proxy, `Environment`, `...\Run`, `...\RunOnce`, `StartupApproved` for user entries);
* user environment variables and the `WM_SETTINGCHANGE` broadcast that follows any environment change, machine-wide ones included (no admin needed);
* the per-user startup folder;
* app settings, theme files and the per-user journal (`%LOCALAPPDATA%\OxidePanel\`).

The helper has a matching negative rule: it never reads or writes HKCU, `HKU\<sid>`, any user profile directory, `%TEMP%`, any user known folder, or mapped drives, and it loads no configuration at all. Its inputs are its command line, the pipe, its own directory (for `op-app.exe` and `op-redirect.exe` paths) and `%ProgramData%\OxidePanel` (validated, section 7).

### 5.3 What is verified and how

The helper learns who it acts for as described in 2.6:

* `--ui-sid` on the command line is a **claim**. It is placed in the pipe DACL, so only that user's processes can even open the pipe.
* After the first read, the helper impersonates at Identification level and checks that `TokenUser` equals the claim, that the token is not elevated, and that it is Medium integrity. It records the token's logon-session LUID and session id [P, same-account only].
* The acting-for SID and logon LUID go into every machine journal record ([section 7](#7-undo-journal-for-machine-wide-changes)).

This is kernel-sourced and does not depend on opening the UI process, which is why the helper is the server.

What the helper uses that identity for:

* the pipe DACL;
* journal attribution;
* the `SetMachinePath` policy check, if option C of 3.8 is chosen (the acting-for user must not be able to write a new PATH directory).

It is **never** used to act as the user. The helper cannot impersonate beyond Identification anyway: the UI asks for no more [D] [P].

### 5.4 If the helper cannot open the UI process

Under over-the-shoulder elevation or Administrator Protection, the UI process belongs to a different SID than the helper. Whether the helper's `OpenProcess(SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION)` succeeds then is **[U]**: it depends on the default process DACL and on whether the admin token's `SeDebugPrivilege` is needed. If it fails:

* Lifetime still works: the pipe break fired first in every prototype run [P], so the process handle is only a second signal.
* The image-path check (2.6, step 2) is unavailable. `WTSEnumerateProcessesExW` gives the process's name and user SID [D] ([WTS_PROCESS_INFO_EXW](https://learn.microsoft.com/en-us/windows/win32/api/wtsapi32/ns-wtsapi32-wts_process_info_exw)) but not its full path. Fall back to checking the name `op-app.exe` plus the token checks, and log that the weaker check was used.
* Do **not** enable `SeDebugPrivilege` to get around this: it would make the helper able to open every process on the machine.

This is the first thing to test on a machine with Administrator Protection enabled.

---

## 6. Install location and portable mode

### 6.1 Rule

The helper binary, every DLL it loads and the directory they sit in must be writable only by administrators, SYSTEM or TrustedInstaller. Default install: `%ProgramFiles%\OxidePanel\` (per-machine, written by the installer).

Why: if a standard-user process can modify `op-helper.exe`, a DLL next to it, or the directory, it gets code run as admin the next time the user approves what looks like OxidePanel's prompt. A replaced binary loses the signature, but users approve unknown-publisher prompts. Windows searches the application's own directory first when loading DLLs, and Microsoft calls out DLL preloading in elevated applications as a privilege-elevation route [D] ([DLL security](https://learn.microsoft.com/en-us/windows/win32/dlls/dynamic-link-library-security)). Program Files grants write only to administrators and TrustedInstaller [I, standard ACL; not re-checked here].

Additional hardening in the helper:

* first statement of `main`: `SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32)` [P, called in the prototype] ([SetDefaultDllDirectories](https://learn.microsoft.com/en-us/windows/win32/api/libloaderapi/nf-libloaderapi-setdefaultdlldirectories));
* link with `/DEPENDENTLOADFLAG:0x800` so static imports also skip the application directory **[U: verify with the Rust toolchain]**;
* ship as a single static binary with no bundled DLLs;
* `lpDirectory = System32` at launch (1.2).

### 6.2 The check, done twice

`is_admin_only_writable(path)` passes if the file and every directory up to the volume root:

* have an owner in {Administrators, SYSTEM, TrustedInstaller};
* have no ACE granting `FILE_WRITE_DATA`, `FILE_APPEND_DATA`, `DELETE`, `WRITE_DAC`, `WRITE_OWNER`, `FILE_DELETE_CHILD` or `GENERIC_WRITE`/`GENERIC_ALL` to any SID other than those three;
* are not reparse points.

The UI runs the check before `ShellExecuteExW` and refuses to launch the helper if it fails. The helper runs it again on itself and on `op-app.exe` at start: a copy launched by someone else must refuse too.

### 6.3 Portable mode

A portable build (run from Downloads, a USB stick or an unzip folder) fails the rule by definition.

| Can offer | Cannot safely offer |
|---|---|
| All read-only views and search | **The elevated helper, in any form.** Elevating a binary from a user-writable folder hands admin to whatever replaced it. |
| All per-user changes (HKCU, user env, per-user startup, the `.cpl` verb override, opening Windows pages) | Machine-wide changes, so the machine journal is not used either |
| The per-user undo journal | The Control Panel IFEO redirect, which would point every `control.exe` launch at a user-writable binary. The redirect research reaches the same conclusion. |

Admin-only controls show a short note in portable mode: "Machine-wide settings need OxidePanel installed for all users", with a link to the installer. Do not offer "copy the helper somewhere safe and run it": doing that safely *is* an installer.

---

## 7. Undo journal for machine-wide changes

### 7.1 Where, and who can write

```text
%ProgramData%\OxidePanel\                     D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FR;;;BU)
%ProgramData%\OxidePanel\journal\machine.*    records: helper writes, Users read (to show history unelevated)
%ProgramData%\OxidePanel\journal\payload\     D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)   no Users access
```

* The **installer** (elevated) creates these directories with protected DACLs. `%ProgramData%` lets ordinary users create subfolders by default [I, widely relied on; no Microsoft page found], so a user could pre-create `OxidePanel` with an ACL of their own choosing.
* At start, the helper verifies owner and DACL with the 6.2 rules, and that no component is a reparse point. Open with `FILE_FLAG_OPEN_REPARSE_POINT` and reject reparse points. If verification fails, every machine change returns `JournalUnavailable`. The helper never repairs the location silently, because the directory may be an attacker's junction. The UI suggests "Repair installation".
* Records hold no secrets, so Users may read them. Restore payloads that may be sensitive go under `payload\`: a deleted Wi-Fi profile's XML, which contains its key in encrypted form [I], or a deleted startup entry's command line. Only admins can read them.
* Only the helper writes the machine journal. The UI writes its own per-user journal in `%LOCALAPPDATA%\OxidePanel\journal\` and merges both into one history view by timestamp.

### 7.2 Record

```text
id: u64 (monotonic) | time (UTC) | acting_for: SID | logon: LUID | ui_pid
kind: request discriminant | target: typed id | before: Snapshot | after: Snapshot
state: Pending | Committed | Aborted{os_code} | Reconciled{Committed|Aborted|Unknown}
undoes: Option<u64> | payload: Option<file name under payload\>
```

The serialisation and file format belong to `op-journal`. The design only needs append-only writes with `FlushFileBuffers` after `Pending` and after the terminal record.

### 7.3 Write protocol and crash recovery

1. Append `Pending` and flush, **then** apply, then append the terminal state and flush.
2. At start, before serving, the helper reconciles every `Pending` without a terminal record. If live state equals `after`, the record becomes `Reconciled(Committed)`. If it equals `before`, it becomes `Reconciled(Aborted)`. Otherwise it becomes `Reconciled(Unknown)`: the UI shows it, and nothing is undone automatically.

### 7.4 Undo flow

```text
UI history → user picks a machine entry → Request::UndoMachineChange { journal_id }
helper:
  read the record from its own journal            (values never come from the UI)
  require state Committed (or Reconciled(Committed)) and not already undone
  read live state; require it == record.after      else Conflict { actual }
  build the inverse request from record.before (+ payload for deletions)
  run it through the SAME handler path as a forward request: same validation and policy
  journal a new record with undoes = journal_id   → Reply::Undone
```

* An undo is a normal journalled change, so undoing an undo is redo by the same mechanism.
* Undoing a deletion (a startup entry, a Wi-Fi profile) restores the exact bytes the helper itself saved in `payload\`. This is why it is safe for these restores to carry a command line or key material: the UI never supplied them, and only admins can write that directory.
* Retention: cap by count and size (for example 1,000 records or 8 MiB), and drop the oldest records with their payloads. The cap lives in `op-journal`.

---

## 8. Threat model

Microsoft does not service UAC as a security boundary: its *Security Servicing Criteria for Windows* lists UAC as a security feature with "no" for servicing and bounty [D] ([criteria](https://www.microsoft.com/en-us/msrc/windows-security-servicing-criteria)). The boundaries it does service include the user boundary and the session boundary [D]. The table is honest about that.

**Attacker: code running as the same user at Medium integrity, unelevated, unless stated.**

| Goal | Achievable? | Why / mitigation |
|---|---|---|
| Inject into `op-app.exe` and drive the helper | **Yes.** | Same user, same integrity: it can open and write to the UI process [I]. It can then issue any request in the closed set. **What limits the damage is how narrow the set is:** no arbitrary paths, commands or keys; denylisted services; binary-location policy on enabling services and startup entries; no service creation; no machine environment writes unless the owner chooses otherwise (3.8). What remains is real: redirect DNS, change IP settings, stop or disable unprotected services, disable or delete machine startup entries, toggle hibernation or the network category, delete Wi-Fi profiles. Each change is journalled with the acting-for SID and PID. |
| Trigger a genuine OxidePanel prompt (launch `op-app.exe`, inject, ask for admin) | **Yes, with the user's approval.** | It looks like OxidePanel asking. Mitigation: elevation happens only on an explicit UI action, with the change visible in the window. The resulting helper is still limited to the closed set. |
| Connect to the helper's pipe without injecting | Only as a race, and it is rejected. | The PID check (2.6, step 1) rejects it even with the right nonce, and the helper exits [P]. Denial of service only. |
| Add a second server instance or replace the pipe | No. | Max one instance, and the DACL omits `FILE_CREATE_PIPE_INSTANCE`: `ERROR_ACCESS_DENIED` [P]. |
| Squat the pipe name before the helper creates it | Denial of service only, **because of `FILE_FLAG_FIRST_PIPE_INSTANCE`**. | Without the flag the helper would silently join an unlimited-instance squatter's pipe; the instance count is not enforced [P]. With it, creation fails (`ERROR_ACCESS_DENIED`, or `ERROR_PIPE_BUSY` against a max-1 squatter) and the UI's server-PID check rejects the squatter [P]. The random name prevents doing it in advance. |
| Read the pipe name or nonce | Yes. | Both are in command lines. They are bindings, not secrets (2.6). |
| Make the helper act as the user, or read the user's files through it | No. | Identification-level only [D][P]. The helper has no request that reads files or user state. |
| Get code run elevated **through a request parameter** (a path, command or key) | No by construction. | No such parameter exists. Residual risk is bugs in validation or in postcard decoding of untrusted bytes in an elevated process, bounded by the 64 KiB frame cap. Fuzz the decoder (section 9). |
| Get code run elevated **through a setting that selects code** | **Yes if such settings are in the set; that is why they are not.** | Machine environment variables (profiler and runtime-option variables, `PATH` order) are code-execution levers: excluded pending the owner's decision (3.8). Enabling or starting a service, or enabling a startup entry, whose binary is user-writable would run it as SYSTEM or as every user: refused by the binary-location policy (3.6). The IFEO redirect points only at a helper-derived path in the protected install directory. Any new variant must be reviewed against this row. |
| Replace `op-helper.exe` or plant a DLL | No for a protected install [I]; yes for portable. | Section 6: the helper is unavailable in portable mode, and both binaries check the directory. |
| Keep the helper alive after the UI exits | No. | It exits on pipe close or UI process exit [P]. |
| Tamper with the machine journal or pre-create its directory | No / detected. | DACL plus the start-up integrity check (7.1). Users can read records by design. |
| Tamper with the running helper | No [I]. | It is High integrity. Under Administrator Protection it is in a separate, isolated account [D]. |
| **Low-integrity or AppContainer process of the same user** (browser sandbox) opens the pipe | No. | The Medium no-write-up label gave Low IL `ERROR_ACCESS_DENIED` [P]. There is no AppContainer ACE [I]. |
| **Remote client** over SMB | No. | `PIPE_REJECT_REMOTE_CLIENTS` [D][P]. The deny-NETWORK ACE alone does **not** stop loopback [P]. |
| **Another local user** (fast user switching, RDP) | No. | Not in the DACL [I], and cannot inject into our UI (user boundary [D]). |
| **An administrator** | Out of scope. | Already has every capability the helper has. |

## 9. Testing without elevation

Structure the helper so that everything except the OS calls runs in-process, unelevated, against fakes. The prototype's `handler.rs` is a working miniature of this [P].

```text
op-helper (binary)            thin: args, elevation check, DLL hardening, pipe server, peer verification,
                              read loop. No decisions about request meaning.
  └─ op_helper::Handler<B: Backends, J: Journal, C: Clock>   all request semantics
        Backends = { net: NetBackend, svc: ServiceBackend, startup: StartupBackend,
                     power: PowerBackend, env: EnvBackend, redirect: RedirectBackend,
                     acl: AclInspector /* for the PATH and install-dir policy */ }
op-win  real backends (reviewed; not run without the owner's OK)  +  Fake* backends (in-memory state machines)
```

Test layers, all unelevated and all safe on a test PC:

1. **Validation tables** per variant: every field limit, denylist entry and malformed value returns `InvalidParameter`/`PolicyDenied`, with **zero** backend writes and **zero** journal records [P, prototype pattern].
2. **Concurrency:** a stale `expected_current` returns `Conflict` and changes nothing [P].
3. **Journal:** pending → committed/aborted, plus crash recovery tested by truncating a fake journal at every write point and checking reconciliation; undo and redo; undo refused after drift (`Conflict`).
4. **Wire:** golden bytes (the foundation branch has them), unknown variants, the oversize/empty/truncated framing cases over the in-memory transport [P].
5. **Channel integration test:** port `probe-ui`'s scenario runner into `op-helper` tests. Because the helper is the server, the **production descriptor and flags run unelevated**, unchanged apart from the owner [P]. Spawn with `CreateProcessW` (cannot elevate), with `CREATE_NO_WINDOW`. Keep the SMB-loopback scenario: it is read-only, and it is the only evidence for the remote-rejection claim.
6. **Fuzzing:** `cargo fuzz` on `postcard::from_bytes::<RequestFrame>` and on the hello parser (optional, recommended before release).
7. **Elevated-only behaviour** goes on a manual checklist, run only with the owner's explicit OK. It includes the open questions marked **[U]** in section 10.

The real backends in `op-win` are written and reviewed but not executed by tests, per `CLAUDE.md`.

---

## 10. Open questions

1. **[U] Cross-account process access.** Can the elevated helper `OpenProcess(SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION)` the UI process under over-the-shoulder elevation and under Administrator Protection? This decides whether the image-path check is available there (5.4).
2. **[U] Label of a pipe created by a High-integrity process** with an explicit `S:(ML;;NW;;;ME)`, and its default owner. Needs one elevated run of the prototype's helper. The code is ready, but the run needs the owner's OK.
3. **[U] Rights of `hProcess` from `ShellExecuteExW("runas")`.** Is `SYNCHRONIZE`/`PROCESS_QUERY_LIMITED_INFORMATION` enough for `GetProcessId` and waiting, and can the UI terminate the helper? Undocumented; the prototype used `CreateProcessW`.
4. **[U] UAC prompt contents.** Where the displayed name comes from, whether "details" shows the command line, and whether `SEE_MASK_FLAG_NO_UI` affects consent.
5. **[U] Which power operations need admin.** `PowerSetActiveScheme`, plan-setting writes, `powercfg /h` equivalents. The power-devices probe session may already have data.
6. **[U] Network API choices.** `SetInterfaceDnsSettings` availability and behaviour on 26300; deleting a Wi-Fi profile and restoring it from saved XML with an encrypted key.
7. **Control Panel redirect.** Waits on merging the research branch and its live tests, including the antivirus test. Also: whether a debugger value inside an IFEO `UseFilter` subkey is honoured.
8. **Signing.** No signed builds yet: no publisher pinning, and the prompt shows "Unknown". Choose pin material (subject + issuer vs. thumbprint) and a rotation story.
9. **UX: prompt after a helper crash.** The design re-prompts (4.3). Confirm the owner accepts that "one prompt per session" means "per helper lifetime".
10. **Handshake form in `op-proto`.** Fixed layout (recommended) or `Hello` frozen as postcard variant 0; add the nonce either way.
11. **[U] `/DEPENDENTLOADFLAG` with the Rust MSVC linker,** and whether the helper can be fully DLL-free beyond system DLLs.
12. **[U] `%ProgramData%` default ACL.** Treated as user-creatable (safe assumption); no Microsoft page was found that states it.
13. **Owner decision: machine `PATH` and machine environment variables** (3.8: A, B, C or D). Option A is recommended for phase 1.
14. **Docs vs observed: pipe instance count.** `CreateNamedPipeW` says instances must agree on the instance count; on 26300 a max-1 creator joined a max-255 pipe [P]. The design relies only on `FILE_FLAG_FIRST_PIPE_INSTANCE`, which behaved as documented, so this changes nothing in the design. It is worth knowing for any other pipe code in the project.
15. **Binary-location policy UX.** Refusing to enable services or startup entries whose binary cannot be resolved or is user-writable will refuse some legitimate third-party entries. Decide whether the UI then offers "open in Windows" (Task Manager, Services) instead.

---

## Appendix A: prototype results

`research-probes/pipe-prototype/` is a standalone Cargo package with its own `[workspace]`. `probe-helper` plays the helper (pipe server) and `probe-ui` plays the UI and runs the scenarios. Both embed an `asInvoker` manifest, refuse to run elevated, and start each other only through `CreateProcessW`/`CreateProcessAsUserW`, neither of which can elevate. Run, from that directory, at below-normal priority:

```powershell
(Get-Process -Id $PID).PriorityClass = 'BelowNormal'; cargo build; .\target\debug\probe-ui.exe
```

Result on build 26300, unelevated: **46 checks, 0 failed, in two consecutive runs**; 13 unit tests pass; `cargo clippy --all-targets -- -D warnings` is clean.

| Scenario | Observed |
|---|---|
| Production descriptor, read back from the client handle | `O:<user>D:P(D;;FA;;;NU)(A;;0x12019b;;;<user>)S:AI(ML;;NW;;;ME)` |
| UI checks server PID and session | match |
| Helper checks client PID, image, session, token | Identification, user SID, IL 0x2000, not elevated, INTERACTIVE+LOCAL |
| Requests over the wire (fake backend) | Pong; applied; Conflict on stale expectation; InvalidParameter; NotFound |
| Clean shutdown | reply plus exit in 2–8 ms |
| Client without SQOS (Impersonation level) | helper refuses (exit 32) |
| Version mismatch | helper replies `VersionMismatch{1}` and exits |
| Wrong nonce | no reply; helper exits |
| Oversize, truncated, unknown-variant frame | helper exits with protocol violation |
| Another same-user process connects first with the right nonce | rejected on PID (exit 30) |
| UI image not the expected sibling | rejected (exit 31) |
| Same user at Low IL opens the pipe | `ERROR_ACCESS_DENIED`; the real UI still connects afterwards |
| Same user adds a second server instance to the helper's pipe | `ERROR_ACCESS_DENIED`, both with matching (max 1) and mismatching (max 255) parameters. With max 1 a capacity refusal would be `ERROR_PIPE_BUSY`, so the DACL (no `FILE_CREATE_PIPE_INSTANCE`) is what refuses it |
| Squatter holds the name first (unlimited instances) | control without the flag **joins** the squatter's pipe; with the flag `ERROR_ACCESS_DENIED`; production count without the flag also **joins** (docs say it should be refused); the real helper exits; the UI rejects the squatter on server PID |
| Squatter holds the name first (max 1) | `ERROR_PIPE_BUSY` for any second creator; the real helper exits; the UI rejects the squatter on server PID |
| `\\localhost\pipe\…` (SMB loopback) | refused by production and by reject-flag-only; **connected** with deny-NU-only and with the unprotected control. The loopback client carried the caller's own token (same logon LUID, INTERACTIVE, no NETWORK) and reported client PID 65279 |
| UI killed | helper exits (broken pipe) 4–28 ms after the UI is told to die |
| Helper killed | UI read returns `Closed` 2–11 ms later |
| Nobody connects | helper exits after its 10 s timeout |

Not covered by the prototype: elevation and `ShellExecuteExW("runas")`, the consent prompt, cross-account behaviour, Administrator Protection, signatures, the label and owner produced by a High-integrity creator, and any real backend.

## Appendix B: changes requested in shared files

For the main session; this branch does not edit them.

* **`op-proto`:** the request and response variants in [3.7](#37-proposed-initial-variants-for-op-proto); `HelperError` as in [3.4](#34-error-model); the handshake as a fixed layout with the nonce ([3.3](#33-handshake)), or `Hello` frozen as variant 0 with a `nonce: [u8; 32]` field; a strictly increasing request id; `MAX_FRAME_LEN = 64 KiB` already matches.
* **`op-proto`, owner decision first:** no machine environment or `PATH` variants until the owner picks an option in 3.8.
* **New binary for the redirect:** the IFEO value points at `op-redirect.exe` in the install directory. That is a new small binary (crate or `[[bin]]`) owned by the main session, and only after the redirect research is merged.
* **Root `Cargo.toml`:** nothing. `research-probes/pipe-prototype` has its own `[workspace]` and must stay out of the members list.
* **`CLAUDE.md`:** consider adding "the helper is the pipe server; the UI connects with SQOS Identification", and "portable builds never start the helper".

## References

* Named pipe security and access rights: <https://learn.microsoft.com/en-us/windows/win32/ipc/named-pipe-security-and-access-rights>
* CreateNamedPipeW: <https://learn.microsoft.com/en-us/windows/win32/api/namedpipeapi/nf-namedpipeapi-createnamedpipew>
* GetNamedPipeClientProcessId / GetNamedPipeServerProcessId (Windows Vista+): <https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-getnamedpipeclientprocessid>, <https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-getnamedpipeserverprocessid>
* ImpersonateNamedPipeClient: <https://learn.microsoft.com/en-us/windows/win32/api/namedpipeapi/nf-namedpipeapi-impersonatenamedpipeclient>
* Impersonation levels: <https://learn.microsoft.com/en-us/windows/win32/secauthz/impersonation-levels>
* CreateFileW (SQOS flags): <https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-createfilew>
* OpenThreadToken (`OpenAsSelf`): <https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-openthreadtoken>
* SHELLEXECUTEINFOW / ShellExecuteExW: <https://learn.microsoft.com/en-us/windows/win32/api/shellapi/ns-shellapi-shellexecuteinfow>, <https://learn.microsoft.com/en-us/windows/win32/api/shellapi/nf-shellapi-shellexecuteexw>
* Mandatory Integrity Control: <https://learn.microsoft.com/en-us/windows/win32/secauthz/mandatory-integrity-control>
* Dynamic-link library security: <https://learn.microsoft.com/en-us/windows/win32/dlls/dynamic-link-library-security>
* SetDefaultDllDirectories: <https://learn.microsoft.com/en-us/windows/win32/api/libloaderapi/nf-libloaderapi-setdefaultdlldirectories>
* WinVerifyTrust: <https://learn.microsoft.com/en-us/windows/win32/api/wintrust/nf-wintrust-winverifytrust>
* WTS_PROCESS_INFO_EXW: <https://learn.microsoft.com/en-us/windows/win32/api/wtsapi32/ns-wtsapi32-wts_process_info_exw>
* Administrator protection: <https://learn.microsoft.com/en-us/windows/security/application-security/application-control/administrator-protection/>
* Microsoft Security Servicing Criteria for Windows: <https://www.microsoft.com/en-us/msrc/windows-security-servicing-criteria>
* Raymond Chen, *When does a process ID become available for reuse?*: <https://devblogs.microsoft.com/oldnewthing/20110107-00/?p=11803>
* Control Panel redirect research (branch `claude/redirect-research-d64409`): `docs/research/control-panel-redirect.md`
