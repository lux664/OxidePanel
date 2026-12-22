# Changelog

## Unreleased

Nothing yet. Planned updates are listed under
[Coming soon](README.md#coming-soon) in the README.

## 0.1.0

First public release. This is a preview.

### Added

- Search across every Windows setting. A setting without an OxidePanel page
  opens Windows' own page.
- Network pages: Network, DNS, Proxy, Wi-Fi networks, Hosts file.
- App pages: Installed apps, Startup apps, Services.
- System pages: Power, Environment variables, System.
- Personal and device pages: Colours and theme, Date and time, Region and
  formats, Accounts, Mouse and keyboard, Sound, Display, Printers, Paired
  devices.
- An undo history for changes. Things that cannot be undone ask first.
- A separate administrator helper, started after one permission prompt per
  session.
- Glass, Graphite and Console themes, light and dark modes, and custom theme
  files.
- A Help page, a "?" on each page, and a short welcome tour.
- An optional tray icon and global shortcut, off by default.
- A setup program and a portable zip.

### Known limits

- Windows 11 64-bit (x64) only.
- The files are not signed, so Windows shows warnings when you run them.
- Most changes have automated tests only and have not been confirmed on a real
  PC. The README lists [what is tested](README.md#what-is-tested-and-what-is-not).
- Paired devices has never been tried with a real Bluetooth device.
- Taking the place of Control Panel, display scale, default sound device and
  HDR are locked.
- The portable copy cannot make administrator changes.
- There is no update check.
