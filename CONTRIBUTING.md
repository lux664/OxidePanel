# Contributing to OxidePanel

Thank you for helping. Bug reports, fixes and new pages are all welcome.
For a large change, open an issue first so we can agree on the approach.

Report security problems privately. See [SECURITY.md](SECURITY.md).

## Build and test

You need Windows 11 (x64) and Rust 1.90 or later with the MSVC toolchain.

```
cargo build --workspace
cargo run -p op-app
```

The first build compiles GPUI and takes several minutes.

Before you open a pull request, run:

```
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

A development build refuses to start the administrator helper unless
`OXIDEPANEL_ALLOW_ELEVATED_HELPER=1` is set. You do not need it for the tests.
With it set, administrator changes are real changes to your PC.

Changes that need no administrator rights are real in a development build too.
Take care when you click through pages.

## Safety rules for code

OxidePanel changes system settings, so these rules are strict.

- **Every change to Windows goes through a trait with a fake.** Tests use the fake.
- **Tests never change real system state.** Reading it is fine.
- **The helper accepts only a closed, typed set of requests**, and checks every
  parameter. No request carries an arbitrary path, registry key or command line.
  The one exception is the value of a machine-wide environment variable, such as
  `PATH`. It is described in [docs/design/protocol-6.md](docs/design/protocol-6.md).
- **Per-user state is written by the window, never by the helper.** The helper
  may be running as a different account.
- **The UI thread never waits** on the disk, the registry or the network.
- **No telemetry and no network calls.**
- **Official `gpui` crates only.** No forks, and no crates that depend on forks.

Changes apply at once and are recorded in the undo history. Ask for confirmation
only when something cannot be undone, or when a variable is deleted.

## Adding a page

Start with [docs/ADDING_A_PAGE.md](docs/ADDING_A_PAGE.md).
[docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) explains how the parts fit together.

Every new page needs a help topic in `crates/op-app/src/pages/help/topics.rs`.
A test checks this. Write it in plain language: what the setting does and when to
change it, then the technical detail.

## Pull requests

- Keep each pull request to one subject.
- Say what you tested, and whether you tried it on a real PC or only against fakes.
- Remove private details from screenshots and logs: Wi-Fi names, addresses,
  tokens and environment values.

Contributions are released under the [MIT licence](LICENSE).
