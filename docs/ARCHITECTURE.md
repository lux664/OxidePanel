# OxidePanel architecture

OxidePanel is one unelevated GPUI process (`op-app`, `oxidepanel.exe`) plus
one elevated helper process (`op-helper`, `oxidepanel-helper.exe`). The
helper starts after a single UAC prompt, on the first change that needs
administrator rights. A third, tiny program (`oxide-redirect`,
`oxide-redirect.exe`) exists only for the optional Control Panel redirect.

This page is an overview. For depth, see:

- [design/elevated-helper.md](design/elevated-helper.md): launch, pipe,
  protocol, lifetime, install location, machine journal, threat model.
- [design/protocol-6.md](design/protocol-6.md): machine environment
  variables and the Control Panel redirect.
- [INSTALLER.md](INSTALLER.md): the setup program and the portable zip.

To add a page, read [ADDING_A_PAGE.md](ADDING_A_PAGE.md). For theme files,
read [THEMES.md](THEMES.md). The safety rules for contributors are in
[CONTRIBUTING.md](../CONTRIBUTING.md).

## Crates

| Crate | What it holds | Depends on (inside the workspace) |
|---|---|---|
| `op-core` | Domain types: `Category`, `PageId`, `SettingEntry` and its target, fuzzy search, the change and undo model (`ChangeOp`, `NewChange`, `ChangeRecord`, `ChangeApplier`), the closed Control Panel item table, and the index of Windows-only settings (about 430 entries, generated from `data/settings-index.json`). No Win32, no GPUI. | nothing |
| `op-proto` | The helper protocol (`PROTOCOL_VERSION` is 6): the closed `Request`, `Reply` and `HelperError` enums, a fixed-layout handshake, length-prefixed postcard frames (64 KiB cap), the transport-generic session, the Windows client that launches the helper, and the rules the UI and the helper share (the hosts-file model, the environment-variable name policy, the redirect status). | nothing |
| `op-journal` | The undo journal: the `Journal` trait, `MemoryJournal`, the on-disk `FileJournal` and its lazy opener `LazyJournal`, `AreaRouter` (routes ops to per-area appliers), all-or-nothing undo with rollback, paged history queries, and sealing of stored values through a `Protector`. | `op-core` |
| `op-win` | Safe wrappers over Windows APIs, one module per area, each with a read trait, a write trait, a real implementation and a fake. | `op-core` |
| `op-ui` | Theme tokens and theme files, the three built-in themes, and every control. | nothing (it uses `gpui`) |
| `op-app` | The UI binary: shell, settings, page registry, pages, the helper session, background mode, the redirect's app side. Its tests also use `op-helper`. | `op-core`, `op-win`, `op-ui`, `op-journal`, `op-proto` |
| `op-helper` | The elevated helper binary: pipe server, peer checks, the request handler (validate, compare with live state, policy, journal, apply) over backend traits, and its own machine journal. Backends for DNS, IPv4, adapters, network category, Wi-Fi profiles, services, machine startup entries, the hosts file, hibernation and Fast Startup, power-plan values, date and time, machine environment variables and the redirect are real. Tests run them against fakes. | `op-proto` |
| `oxide-redirect` | The stub `oxide-redirect.exe`. It decides where a redirected `control.exe` or `.cpl` start lands. No window, no network, writes nothing. | nothing |

## Threads and the UI thread rule

The UI thread never waits on disk, the registry, WMI or the network.

- Anything in `op-win` is blocking. Call it on the background executor:
  `cx.background_executor().spawn(async move { ... })`, then apply the
  result on the UI thread with `cx.spawn(async move |this, cx| ...)`.
- `op-app` loads settings, theme files, the system appearance and the search
  index in the background **before** the window opens, so the first frame is
  already themed (`main.rs`, `state::load`).
- Settings are saved 300 ms after the last change, in the background, with an
  atomic write (temp file, then rename).
- Journal calls (`record`, `undo`) happen only on the background executor,
  because the journal is on disk.
- Launching a Windows page (`ShellExecuteW`) runs in the background.
- Whether the administrator helper can start is asked once, in the
  background (`HelperSession::check`). Pages read the answer without waiting.
- Search runs on the UI thread: a few hundred entries take microseconds. Move
  it to the background if the index grows to tens of thousands.

## Startup

1. `logger::init()` sends `log` records to the debugger stream
   (`OutputDebugStringW`; read them with a debugger or DebugView). Nothing
   reaches a console.
2. Command-line flags are read (see "Command line" below). `logger::open`
   starts `oxidepanel.log` in the settings folder: a plain text file with
   fixed words and numbers about the administrator helper's life (start,
   loss, exit codes, shutdown). It never holds a request value, a path in the
   user's profile or a setting. It stays on the PC.
3. `instance::claim` makes sure one window runs per settings folder. A second
   copy hands over to the first and exits (see "One window per settings
   folder").
4. `gpui_platform::application().run(...)` installs key bindings and a
   placeholder Glass theme. The background executor runs `state::load`:
   settings, user themes, the `UISettings` snapshot and change subscription,
   and the search index built from `registry::entries()`.
5. On the UI thread: `AppState` becomes the `GlobalState` global and the
   theme is applied. `Services` (launcher, journal, appliers, toasts, helper
   session) is installed. The background-mode controller is installed too;
   with background mode off it creates nothing. Then the window opens with
   the theme's backdrop.

### Command line

Flags apply to that run only and are never saved: `--theme`, `--mode`,
`--page <id>`, `--category <id>`, `--query <text>`, `--data-dir <folder>`,
`--view-only` and `--scroll-y <pixels>` (with `--view-only` only). The last
two are for captures: a view-only window takes no keyboard focus and no
input. `--data-dir` moves settings, themes, `oxidepanel.log` and the undo
journal into that folder.

## One window per settings folder

The undo journal can have one writer, so `op-app/src/instance.rs` allows one
window per settings folder. The names derive from the folder, so copies with
different `--data-dir` values are independent.

- The first copy creates one auto-reset named event for "come forward", and
  one per page of its own registry (`<base>.Page.<page id>`).
- A later copy started with `--page <id>` signals that page's event if it
  exists, and otherwise the plain one, then exits. Only which event was
  signalled travels: no text, no other argument. The first copy maps the
  event back to a page of its own registry, so an id it does not know can
  only bring the window forward.
- A view-only copy signals nothing. If one is started on a folder another
  copy owns, it just exits.
- If the events cannot be created, the app runs normally. The journal's file
  lock is the backstop: the second window then shows a read-only history and
  says so.

## The shell (`op-app/src/shell.rs`)

- **Layout:** a sidebar with the search box, Home and the categories, then a
  top bar (Back, breadcrumb) and the content: search results, Home tiles, a
  category list, or a page.
- **Routes:** `Home`, `Category(c)`, or `Page(id, anchor)`, with a back stack.
  A page view is rebuilt each time it is shown; the anchor is passed in
  `PageArgs`. An unknown page id falls back to Home.
- **Keyboard:**
  - Typing anywhere outside a text field goes to the search box. This is a
    keystroke interceptor, so it works even when nothing has focus.
  - With focus in the search box, Up/Down/PageUp/PageDown move through
    results and Enter opens one.
  - Esc clears the search, then goes back. Alt+Left goes back.
  - Ctrl+F or Ctrl+E focuses the search box. Tab/Shift+Tab move focus.
- **Opening entries:** a native target navigates to its page and anchor. A
  `ms-settings:` or Control Panel target is opened by the `Launcher` on the
  background executor.
- **Dialog host:** `shell::show_dialog(build, window, cx)` shows a modal over
  the whole window, and `close_dialog` removes it. Focus moves in and is
  restored afterwards.
- **Window:** after every theme change and every system light/dark change,
  `sync_window` re-applies the backdrop and sets DWM's dark frame flag on our
  own HWND. GPUI resets that flag from the system mode, which would be wrong
  for a dark theme in light mode.

## Pages and search

- Every native page is listed once in `op-app/src/registry.rs`, through its
  module's `PAGES`. The module's `appliers()` gives the journal appliers for
  the areas it writes. The registry checks that page ids and entry ids are
  unique, that entries point at their own page, and that every Windows entry
  a page replaces exists.
- The registry builds the search entries: one per page title, the entries
  each page lists, and the whole Windows index. A page entry can replace
  Windows entries (`replacing`): search then shows the native one, with the
  Windows routes as alternates.
- Pages today: Network, DNS, Proxy, Wi-Fi networks, Hosts file; Installed
  apps, Startup apps, Services; Power, Environment variables, System;
  Colours and theme, Date and time, Region and formats, Accounts; Mouse and
  keyboard, Sound, Display, Printers, Paired devices; and OxidePanel's own
  Appearance, Behaviour, Undo history and Controls gallery.
- Every other Windows setting is searchable. Its entry opens the matching
  `ms-settings:` page or Control Panel item.

## Settings, themes and appearance

- `settings.rs`: `AppSettings` in `%APPDATA%\OxidePanel\settings.toml`:
  - theme, mode, accent (`system` or `#rrggbb`), density, font family and
    size, translucency;
  - background mode (`keep_running`, `global_shortcut`, `shortcut`,
    `close_hides`), off by default;
  - `tour_seen`: the welcome tour was shown once.

  The Control Panel redirect is not stored here: its switches are described
  below and live on the Behaviour page. An old file's `replace_control_panel`
  key is ignored.

  A corrupt file falls back to defaults and the error is shown on the
  Appearance page.
- `op-ui` resolves a theme file plus options into a `Theme` of tokens and
  installs it as the `ActiveTheme` global. Every window redraws, so switching
  is live.
- The accent comes from WinRT `UISettings` (`op_win::appearance`). The shell
  subscribes to `ColorValuesChanged`, because GPUI only reports light/dark
  flips, not accent changes.
- **Background mode** (`op-app/src/background/`) is optional and off by
  default. When on, it keeps a tray icon and a global shortcut that summon the
  window; hiding closes the window so nothing renders while hidden. One
  controller entity reconciles what exists with what the settings ask for, so
  undo, the settings page and startup all take the same road. With it off,
  no tray window and no hotkey thread exist.

## Changes and undo

Every change applies at once and is recorded in the journal. Only
irreversible actions show a confirmation (`Dialog::confirm`), and they are
journalled as irreversible.

```
page applies the change (via its area's trait, off the UI thread)
  -> state::record_change(NewChange::reversible(desc, ops))   // background
  -> toast with Undo
Undo -> state::undo_change(id)
  -> journal.undo(id, applier)                                // background
       ops in area "app.settings" -> collected, applied to AppState on UI thread
       other areas                -> AreaRouter -> the page's ChangeApplier
```

- Each `ChangeOp` names an area and a key, with typed before and after
  values. Undo applies the inverted ops last-first. If one fails, the ops
  already undone are re-applied, so the system is never left half-undone.
- App settings are journalled 500 ms after the last change to a key, so a
  slider drag is one undo step.
- The journal is on disk (`op_journal::FileJournal`) in
  `%LOCALAPPDATA%\OxidePanel\journal`, or under the folder `--data-dir` names.
  Values in it are sealed with the user's Windows account (DPAPI); the id,
  time, description, area and keys stay readable so the history can be
  listed. It opens on first use, off the UI thread (`LazyJournal`); a damaged
  or unreadable journal is a toast, never a crash. If the journal is still
  locked by another copy, it opens read-only and says so.
- The history page (`app.history`, "Undo history") lists every entry, newest
  first and grouped by day, with Undo and Redo where allowed.

### Changes the helper made

```
page write (off the UI thread)
  -> helper::capture_write(|| op-win write)       // collects helper journal ids
       op-win shim request -> helper::convert -> op_proto::Request
       -> HelperSession::send                     // validate, size check, launch once, send
  -> state::record_change_ids(change, ids)        // ids stored in the entry's `ext`
Undo / Redo of that entry
  -> ids found in `ext` -> UndoMachineChange / RedoMachineChange per id
     (through the helper's own journal; the page applier is not used)
```

- Undo is routed by whether the entry carries helper journal ids, never by
  its scope. Machine-wide changes the UI process makes itself (power plans
  and plan settings, the time zone) are journalled as `Machine` and undo
  through their page appliers. A power value the UI process was denied is the
  exception: the page asks the helper, and that entry carries helper ids.
- The helper keeps its own journal of what it changed, with before and after
  snapshots taken by the helper itself; undo there refuses a value that
  changed since ("changed since", nothing written).
- If a write fails after the helper already made its change, that change is
  put back, since it has no UI journal entry.

## Mutations, fakes and safety

- **Trait per area:** every area in `op-win` is a trait (`Send + Sync`) with
  reads separated from writes. It has a real implementation and a fake.
- **Tests use fakes:** tests run against the fakes. Real write
  implementations are written and reviewed, but tests never run them.
  Only some have been tried on a real PC; the [README](../README.md) says
  which.
- **Per-user state:** HKCU, user environment variables, per-user startup
  entries and the per-user `.cpl` verb are written by the unelevated UI
  process, never by the helper. The helper may run as a different account.
- **Machine state:** machine-wide changes go through the helper, using
  `op-proto` requests. Each request is a closed enum variant with typed,
  validated parameters. No variant carries a path, a registry key or a
  command line. `op-win` cannot depend on `op-proto`, so `op-win` keeps small
  typed request shims and `op-app/src/helper/convert.rs` maps them, with
  exhaustive matches in both directions. Requests the closed set cannot
  express (a scheduled-task path, a custom DNS-over-HTTPS template) are
  refused there, before any prompt.
- **Secrets:** a page that can list secrets (environment variables) masks
  them by default. A value never goes into a toast, a History line, a log
  line or a test.

## The helper session (`op-app/src/helper`)

- `HelperSession` alone holds the connection. The first request
  that needs it launches the helper: one UAC prompt, and the session stays
  until the app closes (the app asks it to exit on quit; it also exits when
  its pipe closes).
- A declined prompt changes nothing and says so; the next change asks again.
- A helper that dies mid-request is reported as "may or may not have been
  made"; the page reloads what is set, and the next request launches a new
  helper (a new prompt), which reconciles its journal at start. A helper
  that dies while idle is noticed at the next request. Nothing prompts by
  itself.
- A version mismatch is reported once and not retried for the run.
- Requests are validated and size-checked before any launch.
- **One source for what pages say** (`helper/status.rs`): `AdminState`
  (not asked yet, not started, running, stopped, other version, or off for a
  reason) turns into one `AdminStatus`: whether administrator controls may be
  used, the sentence above them, and the short label beside a disabled
  control. Pages call `admin_status()` while they draw. It never waits. A
  page may narrow it with what its own backend reports, never widen it. The
  reasons a helper cannot start are: a development build without the
  opt-in below, the helper program missing beside OxidePanel, and an
  install folder that ordinary programs can change (a build folder or a
  portable copy).
- **Launch guard:** the real launcher is not compiled into tests, and a
  debug build launches only when you set
  `OXIDEPANEL_ALLOW_ELEVATED_HELPER=1`. Without it the pages show their
  "needs administrator" state. A release build needs no opt-in. The helper
  refuses to start from a folder that is not admin-only, and the app checks
  the same before asking.
- **Tests** use `helper::testing::InProcess`: the real handshake, frames and
  handler over an in-memory pipe, against fake backends (or backends over
  the page-side `op-win` fakes, for end-to-end tests). Nothing is elevated.

### The helper itself (`op-helper`)

The helper creates the pipe and the UI connects. It checks the peer
(process id, image path, session, token, a session nonce) before it reveals
its protocol version, and it serves one request at a time. Every request goes
through the same steps: static validation, comparison with live state and the
UI's expected current value, policy, journal entry first, then the change,
then the journal entry is settled. The machine journal is
`%ProgramData%\OxidePanel\journal\machine.log` with a private `payload\`
folder beside it. The setup program creates both folders; the helper never
creates or repairs them. The helper has no idle timeout. See
[design/elevated-helper.md](design/elevated-helper.md).

## Machine-wide environment variables

The Environment variables page (`system.env`) has user variables and
machine variables (all users).

- **User variables** are per-user state: the UI process writes them, and
  undo goes through the page's applier.
- **Machine variables** go through the helper (`SetMachineEnvVar`,
  `DeleteMachineEnvVar`, protocol 6, design part A). The registry key is a
  constant in the helper. The name policy lives in `op_proto::env`, which the
  UI reads to tell the user before a request would be refused, and which the
  helper enforces. Windows-defined names, `PROCESSOR_*` and names that load
  code are refused. Essential names (Path, PATHEXT, TEMP, TMP) ask for a
  confirmation on edit, and deleting one is refused. Deleting any other
  variable asks for a confirmation.
- A change carries the variable's expected current value, so a variable
  changed elsewhere since the page read it gives a conflict, not a write.
- Values travel only on the pipe. The helper keeps the before and after
  values in `payload\`, and the helper's journal records only keyed digests.
  The UI journal entry holds the helper's ids and digests, no values. The
  digest key is created by the helper on its first environment change, in
  `payload\`. The helper checks that `payload\` is readable by
  administrators and SYSTEM only before it uses it.
- After a change the UI process (not the helper) broadcasts the Windows
  "environment changed" message. Running programs keep their copy until they
  restart, and the page says so.
- Every change is undoable from History, through the helper.

## The Control Panel redirect

An opt-in feature, off by default, with two switches on the Behaviour page.
Only the user's click changes one, and each is undoable from History. The
design of the machine-wide switch is in
[design/protocol-6.md](design/protocol-6.md) part B.

**It is built but locked in 0.1**, because it has been tested against fakes
only and never tried on a real PC. Turning either switch on is refused unless
the environment variable `OXIDEPANEL_ENABLE_UNVERIFIED` lists `control-panel`
(`op-app/src/redirect/mod.rs`). The lock never blocks turning a
switch off. A development build refuses both directions. The Behaviour page
shows "Coming soon".

- **Switch A, this account's `.cpl` files.** The UI process writes the
  per-user verb `HKCU\Software\Classes\cplfile\shell\cplopen\command`, so
  that it runs `oxide-redirect.exe` (`op-app/src/redirect/cpl.rs`). It is
  recorded in the UI journal.
- **Switch B, `control.exe` for the whole PC.** The helper writes the Image
  File Execution Options `Debugger` value of `control.exe`, in the 64-bit and
  32-bit views, through `SetControlPanelRedirect`. The helper journals it.
  The app refuses Switch B unless Switch A is on and the stub is present.
- **Both refuse in an unprotected folder.** If the install folder, the stub
  or any folder above them can be changed by ordinary programs (a build
  folder, a portable copy), neither switch can be turned on. Switching off is
  always offered when anything of ours is present, and never needs the stub.
- **One status.** `redirect/status.rs` builds the status the page draws from
  what was read unelevated, plus what a running helper reports. Opening the
  page only reads. The helper is never started for it. `machine_log.rs` reads
  `machine.log` read-only to notice a redirect change that did not finish.
- **The stub** opens OxidePanel on the matching page only for an account whose
  Switch A is on. Any other account, any elevated start, and any doubt
  starts the real Control Panel instead.
- **No loop.** The stub starts the real `control.exe` by its full system
  path, as a debuggee (the one start that Image File Execution Options does
  not redirect), then detaches. It also counts hops in the environment
  variable `OXIDEPANEL_REDIRECT_HOPS`: above 0 means pass through only, and 8
  means start nothing. OxidePanel's own "Open in Windows" starts
  `control.exe` with the hop count set to 1, so it cannot come back.
- The stub's page hand-over uses `--page`. If OxidePanel is already open,
  `instance.rs` brings the running window to that page.

## Tests

- **Unit tests:** pure logic in every crate, covering search ranking,
  settings round trips, journal undo and rollback, wire golden bytes, helper
  handler behaviour against fake backends, redirect decisions and theme
  contrast.
- **Headless shell tests (`op-app/src/shell.rs`):** these run on GPUI's test
  platform, so no real window opens, with a fake launcher and a temp settings
  directory. They exercise search, opening entries, back, typing from
  anywhere, dialogs, journalling and undo, and render every page in every
  built-in theme. The test platform uses no real fonts or GPU, so these tests
  prove behaviour, not looks. Looks need the visual check
  (`scripts/visual-check.ps1`).
- **Real runs** of the write code are done by hand, never by the tests. Use a
  test PC or a virtual machine.

## Repository folders outside the crates

- `docs/`: this page, the guides, and the design records in `design/`.
- `data/`: the Windows settings index source and its generator
  (`data/README.md`).
- `installer/`, `tools/package.ps1`: the Inno Setup script and the packaging
  script ([INSTALLER.md](INSTALLER.md)).
- `scripts/`: window capture for the visual check.
