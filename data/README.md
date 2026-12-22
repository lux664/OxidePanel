# OxidePanel settings index

`settings-index.json` is the catalogue of Windows 11 settings destinations that OxidePanel search falls back to. Every entry says what a person might type to find it and how to open the matching Windows page or tool.

Files:

| File | Purpose |
|---|---|
| `settings-index.json` | The data. Generated; do not hand-edit. |
| `src/ms-settings.psv` | Source rows for `ms-settings:` pages. |
| `src/classic.psv` | Source rows for Control Panel items, `.cpl`, `.msc` and commands. |
| `build-index.py` | Parses `src/`, probes this PC read-only, writes the JSON and the Rust table. |
| `../crates/op-core/src/index/table.rs` | Generated Rust table of the same entries, compiled into OxidePanel. Do not hand-edit. |
| `validate.ps1` | Read-only check of the JSON (structure plus existence on this PC). |

## Schema

Top level: `{ "schema_version": 1, "product": "OxidePanel", "generated_on_build": <int>, "entries": [...] }`.

Each entry:

| Field | Type | Meaning |
|---|---|---|
| `id` | string | Stable, unique. `ms.<page>`, `cp.<CanonicalName>`, `cpl.<name>`, `msc.<name>`, `cmd.<name>`. Never reuse or rename an id. |
| `title` | string | Name shown in results. |
| `description` | string | One line, own words. |
| `keywords` | string[] | Lower-case synonyms and phrases people type. |
| `category` | enum | `network`, `apps-startup`, `power-system`, `personal-devices`, `other`. |
| `target.kind` | enum | `ms-settings`, `control-panel`, `cpl`, `msc`, `command`. |
| `target.value` | string | See launch rules below. |
| `target.args` | string[] | Extra arguments, may be empty. |
| `target.guid` | string, optional | Control Panel CLSID, when known. |
| `admin` | enum | `none` (works without elevation), `for-changes` (opens unelevated, changing things prompts), `required` (needs elevation to work), `unknown`. |
| `builds` | `{min,max}` or null | Windows build range, `null` bounds are open. Null object means unknown. `min` is conservative (10240 for pages that exist since Windows 10). |
| `group` | string or null | Shared id linking different routes to the same setting (a Settings page, a Control Panel item, a `.cpl`, a tool). A group always has at least two members. |
| `found_on_machine` | bool or null | Result of the read-only probe on the build in `generated_on_build`. `null` means unverified. |
| `verification` | string | How `found_on_machine` was decided. |

### Launch rules

- `ms-settings`: `value` is the full URI, for example `ms-settings:network-wifi`. Hand it to `ShellExecute`.
- `control-panel`: `value` is the canonical name. Launch `control.exe /name <value> <args...>`. If `guid` is present, `explorer.exe shell:::<guid>` also works.
- `cpl`: launch `control.exe <value><args[0]>` with no space, so `mmsys.cpl` plus `,,1` becomes `control.exe mmsys.cpl,,1` (the `,,N` part picks a tab).
- `msc`: `ShellExecute` the file name (`mmc.exe <value>` also works).
- `command`: `value` is an executable in the Windows folders, or a URL (`windowsdefender://threat`, `ms-availablenetworks:`) for `ShellExecute`. `args` are separate arguments. `explorer.exe` with a `shell:` argument opens a shell folder.

`found_on_machine: false` means "not on this build or edition" (for example `gpedit.msc` on Windows Home). The search layer should hide those on a machine that reports the same, and may show them elsewhere.

## Sources and how each was checked

- **`ms-settings:` pages.** The list was taken from the page table inside this PC's `C:\Windows\ImmersiveControlPanel\SystemSettings.dll` (read as a file, nothing launched) cross-checked with Microsoft's "Launch the Windows Settings app" reference. Titles, descriptions and keywords are written by hand. Verification is *static*: the URI is present in the DLL string table. That shows the page is known to this build; it does not prove it opens without error. The DLL table holds 271 URIs; the 15 not indexed (internal helpers, group landing pages, or older aliases such as `colors`) are: `a9`, `accounts`, `advanceddisplay`, `cellular-id`, `colors`, `easeofaccess-colorfilter-adaptivecolorlink`, `easeofaccess-colorfilter-bluelightlink`, `easeofaccess-narrator-isautostartenabled`, `personalization-60813048`, `personalization-60813048-extensions`, `personalization-background-promptUserToEnableDesktopSpotlight`, `privacy-feedback-optinlevelgroup`, `privacy-feedback-telemetryviewergroup`, `workplace-provisioning`, `workplace-repairtoken`.
- **Control Panel items.** Canonical names and GUIDs come from `HKLM\...\Explorer\ControlPanel\NameSpace` and the `System.ApplicationName` value of each `HKCR\CLSID\{guid}`. Sub-pages (`/page` arguments) come from documented Control Panel page names and are unverified beyond their parent item.
- **`.cpl` and `.msc`.** File exists in `System32`. Tab numbers (`,,1`) are the long-standing `control.exe applet,,tab` convention.
- **Commands.** Executable exists in `System32`/`Windows`, or the URL protocol key exists in `HKCR`. `shell:` targets and URL path parts are not checked.
- Nothing was opened to verify: no `ms-settings:` URI, applet, console, dialog, Explorer or browser. The validator and generator only read registry values and files.

## Regenerate or extend

1. Edit rows in `src/ms-settings.psv` or `src/classic.psv` (pipe-separated; column list is in the first comment line of each file; `;` separates keywords, `^` separates args; no `|` inside text).
2. Run, from the repo root: `python data/build-index.py` (add `--no-probe` on a non-Windows machine; every `found_on_machine` becomes `null`). This rewrites the JSON and `crates/op-core/src/index/table.rs`.
3. Run `powershell -File data/validate.ps1`. It must print `OK`.
4. Commit the `.psv` changes, the regenerated JSON and the regenerated Rust table together.

`python data/build-index.py --rust-only` rebuilds only the Rust table from the existing JSON (no probe), and `--check` fails if the checked-in table differs from what the JSON would produce. A test in `op-core` (`index::tests::generated_table_matches_the_json`) compares the JSON's hash with the one stored in the table, so a JSON change without a regenerated table fails `cargo test`.

## How OxidePanel embeds the index

The JSON is never read at run time. `table.rs` is a constant array of `SettingEntry` values (static data, no allocation, no parsing at startup), exposed as `op_core::index::WINDOWS_ENTRIES`. Each target kind becomes a typed, validated value (`ControlPanelName`, `CplApplet`, `MscConsole`, `ProgramCommand`, `ProtocolUri`) whose constructor is private to `op-core` and checks the shape at compile time, so a malformed row fails the build. The launcher additionally refuses any such target that is not in this table. Entries whose `found_on_machine` is `false` get `Availability::CheckPresence`: the app shows them only if a read-only file check finds the target on the running PC.

What may appear in a `command` row: a program is `<name>.exe` (no path; resolved in `System32`, then the Windows folder); arguments use letters, digits, space and `_ . , : \ / { } -` only; a URL must use one of the schemes listed in `op_core::external::PROTOCOL_SCHEMES`. Adding a new URL scheme means editing that list in the same commit.

To find new `ms-settings:` pages after a Windows update, list the `ms-settings:` strings in `SystemSettings.dll` (UTF-16) and compare with `src/ms-settings.psv`; `build-index.py` already uses the same read for `found_on_machine`.

Adding an entry: choose a unique id, write at least a few real search phrases (what people type, not just the title), set the closest category, and give it a `group` shared with the other routes to the same setting.

## Category rules

`network`: connections, Wi-Fi, VPN, proxy, firewall, sharing. `apps-startup`: installed apps, defaults, startup, optional features, services. `power-system`: display, sound, power, storage, about, recovery, system tools. `personal-devices`: personalization, accounts, Bluetooth and devices, input, language and region, accessibility. `other`: privacy, updates, security, search, gaming, general launchers.

## Known gaps

- `ms-settings:` entries exist only for pages in this build's table (26300). Pages from older Windows builds that were removed (for example `network-wificalling`, `gaming-broadcasting`) are not included.
- No `ms-settings:` page takes a deep-link argument here; per-app pages (`appsfeatures-app` with a package name) need parameters and are listed bare.
- Control Panel sub-pages are limited to the few documented `/page` names. Many task links inside classic applets have no stable launch string.
- Keywords are English only.
- `admin` values for consoles are judged by what changing settings requires, not measured by launching them.
- Items that exist only on Pro/Enterprise/Server (`gpedit.msc`, `secpol.msc`, `printmanagement.msc`, `rsop.msc`, `wbadmin.msc`) are present but marked `found_on_machine: false` on a Home edition PC.
