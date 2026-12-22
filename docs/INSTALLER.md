# Installer and portable zip

OxidePanel ships two ways:

- **A setup `.exe`**, made with Inno Setup from `installer/oxidepanel.iss`.
- **A portable zip**, made by `tools/package.ps1`.

There is no MSI and no MSIX.

> **Status:** Setup, compiled with Inno Setup 7.1.1, was installed, updated over a running copy and uninstalled successfully on one Windows 11 PC on 2026-12-22. Two checks have not been run: that Setup refuses another folder given with `/DIR=`, and that it refuses a journal folder whose permissions were loosened. Builds are unsigned, so Windows SmartScreen may warn and the permission prompt says "Unknown publisher".

## What the installer does

- **One UAC prompt, from Setup itself.** `PrivilegesRequired=admin`, with no per-user install mode.
- **Installs per machine into `C:\Program Files\OxidePanel`** (`{autopf}` in 64-bit mode). The folder page is switched off.
  - Before anything else, Setup refuses any other folder, so `/DIR=` and `/LOADINF` cannot move it.
  - It also refuses an existing folder of that name that is a link, or is not owned by Administrators, SYSTEM or TrustedInstaller.
  - The helper refuses to start from a folder that users can change (design 6.2).
  - A custom folder could therefore produce an install that cannot make administrator changes, without saying why.
- **Installs these files** from `target\release`:
  - `oxidepanel.exe`, `oxidepanel-helper.exe` and `oxide-redirect.exe`, side by side;
  - `LICENSE.txt`;
  - `THIRD-PARTY-NOTICES.txt` (see "Third-party notices"), which the uninstaller removes like the other files;
  - Inno Setup's own `unins000.exe` and `unins000.dat`.

  There are no DLLs. The folder keeps Program Files' default permissions: its `[Dirs]` entry adds none and only has the uninstaller remove the folder if it is empty.
- **Shows the MIT licence page** from `LICENSE`.
- **Creates shortcuts:**
  - a Start menu entry (all users);
  - an optional desktop shortcut, **unticked** by default.
- **Adds an uninstall entry** under Settings > Apps > Installed apps.
- **Creates the journal folders.** These are `%ProgramData%\OxidePanel`, `...\journal` and `...\journal\payload`, each with the design 7.1 permissions, protected from inheritance (see "Journal folders").
- **Writes one registry marker:** `HKLM\SOFTWARE\OxidePanel\Setup`, value `JournalFolderCreated` = 1. It says that Setup made the journal folder. Setup takes over an existing journal folder on a later install only if this marker is there.
- **Upgrades in place.** If OxidePanel is running, Setup asks you to close it first. The journal and its history are kept.

## What it does not do

- **No redirect switch.** It does not write the per-user `.cpl` verb (Switch A) or the `control.exe` IFEO value (Switch B). Both are off, and in version 0.1 they are locked: OxidePanel does not let you switch them on yet.
- **Nothing that runs by itself.** No autostart, no tray at login, no scheduled task, no service.
- **No system integration.** No file association, no change to PATH or any environment variable, no firewall rule.
- **No network.** No telemetry and no network call.
- **No "Launch OxidePanel" box on the last page.** If Setup was started with "Run as administrator", such a box would start the app elevated, and the UI never runs elevated. Start it from the Start menu.
- **No ending of processes.** It never ends a running OxidePanel or helper. It asks you to close OxidePanel and checks again. The Restart Manager is off, because it could end the helper in the middle of a journal write.

## Building

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File tools\package.ps1 -WhatIf
```

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File tools\package.ps1
```

**What `tools/package.ps1` does, in order:**

1. Reads the version from `[workspace.package]` in the root `Cargo.toml` (the only place the version is kept). It passes it to the compiler as `/DAppVersion=`. The `.iss` stops with an error if compiled without it.
2. Builds `oxidepanel`, `oxidepanel-helper` and `oxide-redirect`:
   - with `cargo build --release --frozen`, so it uses only `Cargo.lock` and the local cache, with no network;
   - at below-normal priority;
   - into this working copy's own `target`;
   - with the path of the builder's cargo folder, normally inside the home folder, replaced in the programs.

   It then refuses to package a program that still contains the builder's home path. This check also runs with `-SkipBuild`.
3. Checks that the three `.exe` files exist in `target\release`.
4. Writes `target\release\THIRD-PARTY-NOTICES.txt` with `tools\third-party-notices.py` (see "Third-party notices"). It stops if that script fails, or if the file is then missing or older than `Cargo.lock`. Python must be on `PATH`.
5. Writes `dist\OxidePanel-<version>-portable.zip`, containing:
   - the three programs;
   - `LICENSE`;
   - `THIRD-PARTY-NOTICES.txt`;
   - `README.txt`, which says a portable copy cannot make administrator changes or use the redirect, and why.
6. Compiles the installer only if `ISCC.exe` is already on this PC:
   - on `PATH`, or in `Inno Setup 7` or `Inno Setup 6` under Program Files, Program Files (x86) or `%LOCALAPPDATA%\Programs`;
   - the result is `dist\OxidePanel-<version>-setup.exe`;
   - the UI's icon, from op-app's build script, becomes Setup's icon when it is found.

   The script never fetches Inno Setup.
7. Prints the SHA-256 of the three programs, the notices file, the zip and (if built) the setup `.exe`.

**Options:**
- `-WhatIf` shows every step and changes nothing.
- `-SkipBuild` packages what is already in `target\release`.
- `-NoInstaller` skips the compiler even if it is installed.

The script writes only under `dist\` (ignored by git) and `target\`. It never starts a program it built.

To compile the installer by hand, run `tools\third-party-notices.py` first (the `.iss` takes the file from `target\release` and the compile fails without it). Then, from the repository root:

```powershell
& "C:\Program Files (x86)\Inno Setup 6\ISCC.exe" /DAppVersion=0.1.0 installer\oxidepanel.iss
```

**Requirements:**
- Inno Setup 6.3 or later (for `x64compatible`), 32-bit or 64-bit edition. Version 7.1.1 compiles the script. The oldest version that does is not verified.
- The `.iss` must stay plain ASCII.

## Third-party notices

The programs link about 370 crates from crates.io, under MIT, Apache-2.0, BSD, Zlib, Unicode-3.0 and similar licences. Their terms ask for their notices in every copy. `THIRD-PARTY-NOTICES.txt` carries them:
- **in the zip**, beside `LICENSE`;
- **in the install folder**, beside `LICENSE.txt`.

**What is in it.** For every crate the three programs link on `x86_64-pc-windows-msvc`, it lists:
- the name and version;
- the licence expression;
- the repository;
- references to the licence and notice texts shipped in the crate's source.

**Where the texts are found.** The script searches each crate's source folder four folders deep, for example `regex-syntax`'s `src/unicode_tables/LICENSE-UNICODE`. It leaves out:
- test, example, bench, fixture and hidden folders;
- source code named like a licence, such as `license.rs`.

A licence file or folder that is a symbolic link or junction is never read: the run fails and names it.

**The Rust standard library.** `std`, `core`, `alloc` and what they include are in every program, but not in cargo's metadata, so the file has one fixed entry for them. Its details come from the installed toolchain:
- **Licence:** MIT OR Apache-2.0.
- **Texts:** the toolchain's own `share\doc\rust\licenses\Apache-2.0.txt`, `MIT.txt` and `Unicode-3.0.txt`. The Unicode text covers core's Unicode tables.
- **Copyright holders:** taken from the toolchain's `COPYRIGHT-library.html`.

The run fails if any of these files is missing.

Those texts follow the list, each identical text written once. Which crates are counted:
- **In:** normal dependencies, followed from `op-app`, `op-helper` and `oxide-redirect`. Proc-macro crates count, because the code they generate is in the programs.
- **Out:** dev- and build-dependencies, and OxidePanel's own crates (`LICENSE` covers those).

The output is sorted, with no timestamps and no local paths, so two runs on the same `Cargo.lock` give the same file.

**How it is made.** `tools\package.ps1` runs it on every build. To run it alone, from the repository root:

```powershell
python tools\third-party-notices.py
```

It only reads: `cargo metadata --locked --offline` and the crate sources already in the local cargo registry. It makes no network call and needs no extra tool. It writes `target\release\THIRD-PARTY-NOTICES.txt`, or the path given with `--out`. When a check fails it writes no file and removes an old one, so an incomplete file can never be packaged.

**Why it is not committed.** Built each time, it always matches the `Cargo.lock` being shipped. A committed copy would be about 0.6 MB that changes with every dependency update. After a checkout, its date would also say nothing about whether it is current.

**When it fails.** The script ends with five lists, and exits with an error if any of them is not empty:
1. packages with no licence expression;
2. packages whose source has no licence file;
3. packages whose expression joins licences with `AND` while one part has no text of any of its licences (each text is recognised by its wording);
4. licence files or folders that are links;
5. packages naming a licence that is not on its permissive list (GPL, LGPL, AGPL, MPL, EUPL, SSPL, a custom licence, anything unknown). Any such identifier counts, even as one alternative of an `OR`.

Each needs a person's decision. The script decides nothing.

**Crates without a licence file.** Twelve crates ship no licence file in their package:
- accesskit, accesskit_consumer, accesskit_windows;
- anes;
- lyon_geom, lyon_path;
- profiling, profiling-procmacros;
- seahash;
- svg_fmt;
- taffy;
- zune-inflate.

As notice tools usually do, the script reproduces the standard text of each licence they declare, from `tools\licence-texts\<SPDX id>.txt`. Each such entry says three things: that its package contains no licence file, which standard texts are reproduced, and that the MIT text's copyright line was filled in from the package's metadata. Both texts were copied from the local cargo registry, not written from memory:
- **`Apache-2.0.txt`** is `cfg-if` 1.0.5's `LICENSE-APACHE`, byte for byte. It is the full standard wording, including the appendix with `[yyyy] [name of copyright owner]`. bitflags, either, autocfg, backtrace and 93 more linked crates carry the identical file.
- **`MIT.txt`** is `cfg-if` 1.0.5's `LICENSE-MIT`, with its copyright line turned into `Copyright (c) <copyright holders>`. The body is identical in bitflags, either, autocfg, backtrace and 106 more.

  The script fills the placeholder per crate from the crate's own metadata. It uses its authors. If there are none, it uses "the authors of <name>" and its repository or homepage URL.

zune-inflate declares `MIT OR Apache-2.0 OR Zlib`: MIT and Apache-2.0 are reproduced, and its entry says that Zlib is not.

A future crate with no licence file, and no standard text for any of its licences, still fails the script.

## Journal folders: how, and how to check them

The helper's design (`docs/design/elevated-helper.md`, 7.1) asks for the three folders below. "Protected" means they take no permissions from the folder above.

| Folder | Owner | Permissions |
|---|---|---|
| `%ProgramData%\OxidePanel` | Administrators | SYSTEM and Administrators full control, Users read |
| `...\journal` | Administrators | SYSTEM and Administrators full control, Users read (the UI reads `machine.log` unelevated) |
| `...\journal\payload` | Administrators | SYSTEM and Administrators full control, nobody else |

The helper checks all three at every start (owner, permissions, no links) and never repairs them. If they fail, it refuses every machine-wide change. The UI reads the change history from `machine.log` without elevation.

**How Setup does it.** `[Dirs] Permissions` cannot do this: it only adds entries to the inherited ones, and it can neither protect a folder nor set its owner. The `[Code]` section does it with Windows API calls, and no command line is involved:

- **Fresh install** (`%ProgramData%\OxidePanel` does not exist):
  1. Setup makes the three folders in `C:\Program Files\OxidePanel\journal-setup.tmp`, which only administrators can change.
  2. It gives each folder its owner and protected permissions there, with `SetFileSecurityW` and an exact SDDL string:
     - `O:BAD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FR;;;BU)`;
     - `O:BAD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)` for `payload`.

     The whole permission list is replaced, not added to.
  3. It moves the tree to `%ProgramData%\OxidePanel` with `MoveFileExW`, without "replace".

  Moving a folder on one drive keeps its permissions. So the folder never exists in ProgramData with the loose permissions it would otherwise inherit, which let every user create files there.

  If something appears under that name while Setup runs, the move fails and Setup stops.

  The move also fails, and Setup stops, if `%ProgramData%` is on a different drive from Program Files (error 17). Setup's message says exactly that. That is not the case on a standard Windows install.

  The mechanism was tried on a scratch folder, unelevated, with the permissions only and not the owner. Applying the SDDL string read back exactly as written. `AreAccessRulesProtected` was True. A move kept the permissions, and a move onto an existing name failed with error 183.
- **The folder already exists:** Setup uses it only if all of these hold. Otherwise it stops and says what it found (see "A folder already exists").
  - Setup's marker is in HKLM.
  - The root, `journal` and `payload` (each one that exists) are exactly as Setup makes them:
    - each is looked at through a handle that opens a link as the link, never its target;
    - each is a plain folder, not a link;
    - each is owned by Administrators;
    - each has a protected permission list whose entries are byte for byte those of Setup's SDDL. That comparison was probed: an exact copy matches, and one changed right or an inherited list does not.

  Then nothing is written to them. A missing `journal` or `payload` is created inside the verified folder.

  Setup never sets an owner or permissions on a folder it did not create in this run.

**Checking the folders after installing.** It is read only, and runs in a PowerShell **run as administrator**: `payload` is closed to Users, so an unelevated window cannot read its permissions.

```powershell
Get-Item -Force "$env:ProgramData\OxidePanel", "$env:ProgramData\OxidePanel\journal", "$env:ProgramData\OxidePanel\journal\payload" | ForEach-Object { '{0}  [{1}]' -f $_.FullName, $_.Attributes; '    ' + (Get-Acl -LiteralPath $_.FullName).Sddl }
```

Expected:
- Each folder's attributes include `Directory` and never `ReparsePoint`. Others, such as `NotContentIndexed`, do not matter.
- Each SDDL starts with `O:BA` (owner Administrators). The `G:` part that follows does not matter.
- Each has `D:P` (protected) and exactly these entries:
  - `OxidePanel` and `journal`: `(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FR;;;BU)`;
  - `payload`: `(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)`.

Any other entry, an `ID` flag (inherited) or a missing `P` means the folder is wrong. `D:PAI` instead of `D:P` is fine: only the protection (`P`) and the entries matter.

The command was tried in Windows PowerShell 5.1, not in PowerShell 7.

## Upgrade

Setup finds the earlier install by its `AppId`, which must never change. It asks you to close OxidePanel, then replaces the files.

The journal folder is kept with its contents, if it passes the exact check (see "Journal folders"): its permissions are checked, not rewritten. A missing `journal` or `payload` folder is created inside it.

## Uninstall

The uninstaller works in this order:

1. **Close OxidePanel.** The uninstaller asks and waits. The helper exits with OxidePanel.
2. **Machine-wide redirect.** The `Debugger` value of `control.exe` under Image File Execution Options is removed in the 64-bit and the 32-bit registry view. It is removed only where it is exactly `"C:\Program Files\OxidePanel\oxide-redirect.exe"`, with the quotes, ignoring case, as the helper compares it.
   - Someone else's value stays.
   - After our value is removed, the `control.exe` key is removed too, but only if nothing is left in it (the helper may have created it).
   - This happens before any file is removed, so `control.exe` never points at a missing program.
3. **Per-user redirect.** For the account running the uninstaller only:
   - `HKCU\Software\Classes\cplfile\shell\cplopen\command` is removed if its default value is exactly `"C:\Program Files\OxidePanel\oxide-redirect.exe" --cpl "%1",%*` and the key holds nothing else.
   - Then `cplopen`, `shell` and `cplfile` are each removed if left empty.

   When another administrator account approves the uninstall (over the shoulder), this is that account's setting, not yours. Run the recovery line below in your own account. The uninstaller's last message says so too.
4. **The program files.** Inno Setup removes the files it installed and their shortcuts.
5. **The journal.** A question asks whether to delete it; the default is **No**. A silent uninstall keeps it.
   - "Yes" deletes `%ProgramData%\OxidePanel` and the marker, but only if the root, `journal` and `payload` pass the same exact check as at install: no links, owner Administrators, exactly Setup's permissions.
   - Otherwise nothing is deleted, and a message says what was found.
6. **Other accounts.** A message shows the per-user recovery line for other accounts that switched `.cpl` files on. Their `.cpl` files stop opening once the stub is gone, and the uninstaller cannot reach their settings:

   ```
   reg delete "HKCU\Software\Classes\cplfile\shell\cplopen" /f
   ```

   Each such account runs it in an ordinary Command Prompt.

Each account's own settings and per-user history (`%APPDATA%\OxidePanel`, `%LOCALAPPDATA%\OxidePanel`) are not removed.

### Uninstalling by hand, if Setup's uninstaller is broken

Run these in a Command Prompt **run as administrator**, in this order, and check before each delete.

1. **Close OxidePanel.** In Task Manager's Details tab, check that no `oxidepanel.exe`, `oxidepanel-helper.exe` or `oxide-redirect.exe` from `C:\Program Files\OxidePanel` is running.
2. **Remove the redirect, if it was on.** Version 0.1 keeps it locked, so normally there is nothing to remove. Check anyway.
   - **For `control.exe`**, in the administrator Command Prompt:

     ```
     reg query "HKLM\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Image File Execution Options\control.exe" /v Debugger /reg:64
     reg query "HKLM\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Image File Execution Options\control.exe" /v Debugger /reg:32
     ```

     "Unable to find" means there is nothing to remove. Only where the value names `oxide-redirect.exe`, delete it with the matching line:

     ```
     reg delete "HKLM\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Image File Execution Options\control.exe" /v Debugger /f /reg:64
     reg delete "HKLM\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Image File Execution Options\control.exe" /v Debugger /f /reg:32
     ```

     The two views may share one key. The second delete then cannot find the value, which is fine.
   - **For `.cpl` files**, in a Command Prompt opened normally, in each account that uses OxidePanel:

     ```
     reg query "HKCU\Software\Classes\cplfile\shell\cplopen\command"
     ```

     Only if the value names `oxide-redirect.exe`:

     ```
     reg delete "HKCU\Software\Classes\cplfile\shell\cplopen" /f
     ```

   The delete lines remove whatever is there, another program's value too. So never skip the check.
3. **Remove the program folder:** `rmdir /s /q "C:\Program Files\OxidePanel"`.
4. **Remove the shortcuts:**
   - `del "%ProgramData%\Microsoft\Windows\Start Menu\Programs\OxidePanel.lnk"`
   - `del "%PUBLIC%\Desktop\OxidePanel.lnk"` (only if you had ticked it)
5. **Remove the uninstall entry:** `reg delete "HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\{76B2334F-D967-49DD-86D4-0D7B2951011A}_is1" /f`.
6. **Optional: the change history.**
   - `rmdir /s /q "%ProgramData%\OxidePanel"`
   - `reg delete "HKLM\SOFTWARE\OxidePanel\Setup" /f`

   Without the marker, a later Setup will not take over a leftover folder. So delete both, or keep both.
7. **Afterwards**, check that Control Panel opens normally:
   - the three `reg query` lines in step 2 answer "unable to find", or show a value that is not OxidePanel's;
   - Win+R `control` opens Control Panel, `ncpa.cpl` opens Network Connections and `sysdm.cpl` opens System Properties;
   - Task Manager's Details tab shows no `oxide-redirect.exe`.

## A folder already exists

Setup stops before installing anything if `%ProgramData%\OxidePanel` exists and any of these holds:

- the marker `HKLM\SOFTWARE\OxidePanel\Setup` is missing;
- the folder, its `journal` or its `payload` is a file, a junction or a link;
- one of them is not owned by Administrators;
- one of them does not have exactly Setup's protected permission list.

Its message names the folder and what it found.

A history folder copied back from a backup, or recreated by hand, usually fails the permission check. It has inherited permissions, which let users add files.

Why: any user can create folders in ProgramData. A folder that someone else prepared could hold a forged change history, or permissions that let them change it later. Setup never takes over a folder it did not make.

To go on:
1. Look at the folder.
2. If it is a leftover of your own, move it away (keep it if you want its history) or delete it.
3. Run Setup again.

If Setup stops before installing (OxidePanel still running, or a journal folder problem), an empty `C:\Program Files\OxidePanel` may be left behind. It is harmless, and the next Setup uses it.

## Wanted from the programs (not in `crates/` yet)

- **Version information.** None of the three `.exe` files has a version resource, so Explorer's Details tab and the UAC prompt show no product name or version. Setup's own version comes from the define. A `VERSIONINFO` resource from the workspace version would fill this.
- **Icons.** Only `oxidepanel.exe` has an icon. The helper's UAC prompt and `oxide-redirect.exe` show the default icon.
- **A fixed mutex.** The UI's single-instance object is a named event whose name depends on the settings folder, so Inno Setup's `AppMutex` cannot see it, and Setup probes the program files instead. A fixed-name mutex, such as `OxidePanel.Running`, created by the UI in both the `Local` and `Global` namespaces, would let `AppMutex` do this.
- **Signing.** The build is unsigned, so the UAC prompts say "Unknown publisher".
- **`machine.log` ownership.** The helper checks `journal` and `payload` but not `machine.log` itself. Setup's fresh folder makes a planted file impossible. A check of the log file's owner at open would close the case where an administrator loosened the folder later.
