# OxidePanel

A native Windows 11 app, written in Rust, for finding and changing Windows settings in one place.

> **This is a preview.** Version 0.1.0 is the first public release. It runs
> alongside Control Panel and does not replace it yet. Many changes have not
> been confirmed on a real PC. Read [What is tested](#what-is-tested-and-what-is-not)
> before you rely on it.

| Home | Search | Help |
| --- | --- | --- |
| ![Home page, dark Glass theme](docs/screenshots/home-dark.png) | ![Search results for DNS](docs/screenshots/search-dns.png) | ![Help page, dark](docs/screenshots/help-dark.png) |

The home page in the Graphite theme:

![Home page, Graphite theme](docs/screenshots/home-graphite.png)

## Download and install

You need Windows 11, 64-bit (x64). Get the files from the
[releases page](../../releases).

| File | Choose it if |
| --- | --- |
| `OxidePanel-0.1.0-setup.exe` | You want everything to work. Recommended. |
| `OxidePanel-0.1.0-portable.zip` | You want to look around without installing. |

### Setup

1. Download `OxidePanel-0.1.0-setup.exe`.
2. Check the file. Open a terminal in the download folder and run:

   ```
   certutil -hashfile OxidePanel-0.1.0-setup.exe SHA256
   ```

   The result must match the SHA-256 on the release page. If it does not,
   delete the file.
3. Run it. The file is not signed, so Windows SmartScreen may show "Windows
   protected your PC". Click **More info**, then **Run anyway**.
4. Windows asks for permission and says "Unknown publisher". This is also
   because the file is not signed. Click **Yes** to install.

OxidePanel installs to `C:\Program Files\OxidePanel`. To update, run the newer
setup program over the old version.

### Portable copy

Check the SHA-256 the same way, unpack the whole zip into a folder, and start
OxidePanel from there. SmartScreen may show the same message.

The portable copy cannot make administrator changes. Other programs could swap
the files in its folder, so OxidePanel does not give them administrator rights.
Use setup if you need those changes.

## What it does

- **Search.** Type what you want to change. Search covers every Windows
  setting. If OxidePanel has no page for a setting, it opens Windows' own page.
- **Its own pages.**

  | Area | Pages |
  | --- | --- |
  | Network | Network, DNS, Proxy, Wi-Fi networks, Hosts file |
  | Apps and startup | Installed apps, Startup apps, Services |
  | Power and system | Power, Environment variables, System |
  | Personal and devices | Colours and theme, Date and time, Region and formats, Accounts, Mouse and keyboard, Sound, Display, Printers, Paired devices |
  | OxidePanel | Appearance, Behaviour, Undo history, Help |

- **Undo.** Changes apply at once and are recorded in an undo history. Only
  things that cannot be undone, such as uninstalling an app, ask first.
- **Administrator rights only when needed.** The window runs without them. The
  first change that needs them shows one Windows permission prompt and starts a
  separate helper. The helper stays until OxidePanel closes. If you decline,
  nothing changes.
- **Themes.** Glass, Graphite and Console, in light, dark or system mode. You
  can also write your own [theme files](docs/THEMES.md).
- **Help.** Press F1, or the "?" on a page. A four-card tour runs on first
  start.
- **Tray icon and global shortcut.** Optional, and off by default.

## What is tested, and what is not

**Tested for real, on one Windows 11 PC:**

- Installing, updating over a running copy, and uninstalling, both keeping and
  deleting the change history.
- The administrator helper: starting, being declined, being killed, and
  recovering.
- Turning Fast Startup on, and undoing it.
- Clearing the DNS cache.
- Adding, changing, deleting and undoing a machine-wide environment variable.
- Changing the display-off time, and undoing it.

**Not confirmed on a real PC:** every other change. This includes DNS servers,
IP settings, services, startup entries, the hosts file, the clock, Wi-Fi
profiles, uninstalling apps, sound and display. These have automated tests, but
the tests use stand-ins for Windows. The Paired devices page has never been
tried with a real Bluetooth device.

**Create a restore point before large changes.** Search for "Create a restore
point" in the Start menu. A restore point covers system settings. It is not a
backup of your files.

**Locked in this version**, because they have never been tried on a real PC:

- Taking the place of Control Panel. The Behaviour page shows "Coming soon".
- Display scale, default sound device, and HDR.

## Coming soon

The goal is a full takeover of Control Panel, for people who want it. It will
always be your choice, and off by default. The updates below are planned. They
have no dates, and the order may change.

| Update | What it would add |
| --- | --- |
| **1. Close the gaps** | A list of every Control Panel item. Clock, region, wallpaper, printers, accounts, display and Bluetooth finished. |
| **2. Everyday comfort** | File Explorer options, taskbar auto-hide, accessibility, AutoPlay, fonts, and the rest of mouse, keyboard and sound. |
| **3. Safety and system** | Security and firewall status, sharing, PC name, visual effects, power plans, and app repair. |
| **4. Hardware and specialist** | Hardware list, Windows Tools, search index, and colour profiles. |

**Then the switch: the full takeover.** When you turn it on, opening
`control.exe` or a `.cpl` file brings up OxidePanel where it has a page for
that item.

Some things stay with Windows on purpose, one click away: creating accounts,
passwords, administrator rights, turning the firewall off, and firewall rules.
The Windows Settings app is never redirected.

## Uninstall

Open **Settings > Apps > Installed apps**, find OxidePanel, and choose
**Uninstall**. Uninstalling does not undo changes you made to Windows. Undo
those in OxidePanel first if you want them reversed.

The uninstaller asks whether to delete the record of machine-wide changes. The
default is No. Your own settings and undo history stay in these folders, which
you can delete by hand:

- `%APPDATA%\OxidePanel`
- `%LOCALAPPDATA%\OxidePanel`

For a portable copy, close OxidePanel and delete its folder. The two folders
above stay as well.

## Privacy

OxidePanel has no telemetry, makes no network calls of its own, and does not
check for updates. Look at the [releases page](../../releases) for new
versions. Settings and history stay on your PC.

## Reporting a problem

[Open an issue](../../issues). Say which page you used, what you did, what you
expected, and what happened. Add your OxidePanel and Windows versions.

Issues are public. Remove passwords, Wi-Fi keys, tokens and names from text and
screenshots. For a security problem, follow [SECURITY.md](SECURITY.md) instead.

## Build from source

You need Rust 1.90 or later with the MSVC toolchain. The first build compiles
GPUI and takes a few minutes.

```
cargo build --workspace
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all
cargo run -p op-app
```

A development build changes real Windows settings, just like the released app.
It refuses to start the administrator helper unless
`OXIDEPANEL_ALLOW_ELEVATED_HELPER=1` is set.

`tools\package.ps1` builds the release files. The setup program also needs
Inno Setup. See [docs/INSTALLER.md](docs/INSTALLER.md).

## Documentation

- [Architecture](docs/ARCHITECTURE.md)
- [Adding a page](docs/ADDING_A_PAGE.md)
- [Theme files](docs/THEMES.md)
- [Installer and portable zip](docs/INSTALLER.md)
- [Design notes](docs/design/)
- [Contributing](CONTRIBUTING.md)
- [Security](SECURITY.md)
- [Changelog](CHANGELOG.md)

## Licence

[MIT](LICENSE)
