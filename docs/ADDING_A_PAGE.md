# Adding a page

This is the guide for writing a page. First read
[ARCHITECTURE.md](ARCHITECTURE.md) and the safety rules in
[CONTRIBUTING.md](../CONTRIBUTING.md). `crates/op-app/src/pages/appearance.rs`
is a complete, working example; `pages/gallery.rs` shows every control.
For a page that changes machine-wide state through the administrator helper,
read `pages/system/power.rs` and `pages/system/machine_env.rs` too.

## Which files to edit

| Edit freely | Shared: discuss in an issue first |
|---|---|
| `crates/op-app/src/pages/<area>/...` (the area module is already declared and in the registry) | `crates/op-app/src/registry.rs`, `pages/mod.rs`, `page.rs`, `state.rs`, `shell.rs`, `main.rs` |
| `crates/op-win/src/<area>/...` (the area module is already declared) | root `Cargo.toml` members, `op-win/src/lib.rs` module list |
| `crates/op-app/src/pages/help/topics.rs`, for a new page's help topic | |
| tests for the above | `op-proto` `Request`/`Response` enums, `op-ui`, `op-core`, `op-journal` |

Page modules: `network`, `apps` (apps and startup), `system` (power and
system), `personal`, `devices`, and OxidePanel's own `appearance`,
`behaviour`, `history` and `gallery`. Each area module lists its pages in a
`PAGES` slice (one `INFO` per page file) and its journal appliers in
`appliers()`. A new page file in an existing area is a new `INFO` in that
module's `PAGES`. A new area module needs one line in `pages/mod.rs` and two in
`registry.rs` (`MODULES` and `appliers`). If you need a change in a shared file (a
new `op-proto` variant, a new `windows` crate feature, a shared control), open
an issue first and say exactly what you need.

## 1. The OS layer (`op-win`)

One trait per area, reads separate from writes, a real implementation and a
fake. Follow `op_win::appearance` (read-only with change notification) and
`op_win::launcher` (a side effect with a fake that records calls).

```rust
pub trait PowerRead: Send + Sync {
    fn plans(&self) -> Result<Vec<PowerPlan>, Error>;          // blocking
}
pub trait PowerWrite: Send + Sync {
    fn set_active_plan(&self, id: PlanId) -> Result<(), Error>; // blocking, mutates
}
pub struct SystemPower;          // real: reviewed, NOT exercised in tests
pub struct FakePower { /* Mutex<state>, log of calls */ }
```

- Every method is blocking: callers run it on the background executor.
- Real **write** implementations are written and reviewed but never run
  by tests. Tests use the fake. Read-only real
  calls may run live.
- Parameters are typed (`PlanId`, not `String` paths or command lines).
- Machine-wide writes will go through the elevated helper; per-user state
  (HKCU, user environment, per-user startup) is written by the UI process.

## 2. The page module

```rust
use super::scaffold;
use crate::page::{Appliers, PageArgs, PageInfo};
use gpui::{AnyView, App, AppContext, Context, IntoElement, Render, ScrollHandle, Window, div, prelude::*};
use op_core::{Category, PageId, SettingEntry, SettingTarget};
use op_ui::controls::{Card, SettingRow, section_header};

const ID: PageId = PageId::new("system.power");      // dotted lowercase ASCII, digits and `-`; checked at compile time
const CAT: Category = Category::PowerAndSystem;

pub static PAGES: &[PageInfo] = &[PageInfo {
    id: ID,
    title: "Power",
    description: "Power plans, sleep and lid settings",
    category: CAT,
    icon: op_ui::icons::SETTINGS,                     // a Segoe Fluent glyph (&'static str)
    entries: ENTRIES,
    build,
}];

// Searchable entries that open this page. Each anchor names a section.
static ENTRIES: &[SettingEntry] = &[SettingEntry::new(
    "system.power.plan",                              // unique id
    "Power plan",                                     // title
    "Balanced, power saver or high performance",      // description
    &["battery", "performance"],                      // keywords
    CAT,
    SettingTarget::anchor(ID, "plan"),
)];

// Section index of each anchor. Index 0 is the header, then sections in the
// order you pass them to `scaffold::body`.
const ANCHORS: &[(&str, usize)] = &[("plan", 1)];

pub fn appliers() -> Appliers {
    // One applier per journal area this page writes (see step 4).
    Vec::new()
}

fn build(args: &PageArgs, window: &mut Window, cx: &mut App) -> AnyView {
    let anchor = args.anchor;
    cx.new(|cx| PowerPage::new(anchor, window, cx)).into()
}

pub struct PowerPage { scroll: ScrollHandle, plans: Option<Vec<PowerPlan>> }

impl PowerPage {
    fn new(anchor: Option<&'static str>, _: &mut Window, cx: &mut Context<Self>) -> Self {
        // Load off the UI thread, then update.
        let task = cx.background_executor().spawn(async { /* PowerRead::plans() */ Vec::new() });
        cx.spawn(async move |this, cx| {
            let plans = task.await;
            this.update(cx, |p, cx| { p.plans = Some(plans); cx.notify(); }).ok();
        }).detach();
        let scroll = ScrollHandle::new();
        if let Some(i) = scaffold::anchor_index(ANCHORS, anchor) {
            scroll.scroll_to_top_of_item(i);
        }
        PowerPage { scroll, plans: None }
    }
}

impl Render for PowerPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let sections = vec![
            scaffold::header("Power", Some("Plans, sleep and lid"), cx).into_any_element(),
            div().child(section_header("Plan", cx))
                .child(Card::new().id("plan").child(SettingRow::new("Power plan").description("…")))
                .into_any_element(),
        ];
        scaffold::body("power-page", &self.scroll, sections, cx)
    }
}
```

The registry adds a search entry for the page title automatically, and its
tests check that page and entry ids are unique, entries target their own page
and category, every Windows entry a page replaces exists, and appliers' areas
are unique. Run `cargo test -p op-app`.

**Page ids and the second copy.** One window runs per settings folder. A
second copy started with `--page <id>` hands the id over to the running
window through a named event per page (`instance.rs`). That works only for a
plain id (lowercase ASCII letters, digits, `-` and `.`, at most 64 bytes, no
leading, trailing or doubled dot) among the first 63 pages of the registry. A
test checks that every registered id is plain. Keep ids short and plain.

**Sections that can be absent.** A page whose section may not exist (a PC
without a battery) uses `scaffold::body_sparse` with `None` for the missing
section. That keeps the anchors' section indices stable.

### The page's help topic

A new page brings at least one help topic: add it to `TOPICS` in
`crates/op-app/src/pages/help/topics.rs`. The Help page, the "?" beside your page's title and
the main search all read that table; your page needs no code for it. A test
fails while a registered page has no topic.

```rust
on(
    "system.power",                        // your page's id
    "help.power",                          // unique, starts with `help.`
    "Should this PC sleep or hibernate?",  // as a person would ask it
    "Sleep wakes quickly but ...",         // what it does, when to change it, whether it can be undone
    Some("Turning hibernation off ..."),   // technical detail, or None
    &["battery", "lid"],                   // search words the texts do not hold
),
```

- One to three plain sentences; what needs an administrator, file names and
  exceptions go in the detail.
- Every sentence must be true in the code: check it, do not write from memory.
  "Can be undone" means the change is recorded with `NewChange::reversible`.
- The main search lists answers after settings, so a topic may use a setting's
  own words.
- A new key binding outside text fields goes in `bound()` in
  `pages/help/mod.rs`, which draws the shortcut list (a test checks).

## 3. The Windows entries your page replaces

Every Windows setting is already searchable: `op_core::index::WINDOWS_ENTRIES`
is the full index (about 430 entries, generated from `data/settings-index.json`;
see `data/README.md`). An entry there opens the matching Windows page. When
your page replaces one, say so on your page's entry with `replacing`, and
search hides the Windows entry and shows yours:

```rust
static ENTRIES: &[SettingEntry] = &[
    SettingEntry::new(
        "network.dns.servers", "DNS servers", "Set the DNS servers of an adapter",
        &["dns", "name server", "resolver"], CAT, SettingTarget::anchor(ID, "dns"),
    )
    // Index ids (the `id` field in data/settings-index.json). They must exist:
    // `op-app`'s registry test fails on an id that names no index entry.
    .replacing(&["ms.network-ethernet", "cpl.ncpa"]),
];
```

What `replacing` does:

- The listed entries disappear from search results and from the entry list
  (`SearchIndex::entries`). They are not deleted from the index: tests and
  other pages can still look them up with `op_core::index::by_id`.
- Your entry **joins the group** of the first replaced entry that has one.
  Entries in a group are one setting reachable several ways, and search shows
  one result for the group: yours, since a native page always beats a Windows
  route. The Windows routes that stay (for example the classic Control Panel
  item you did not list) appear as that result's `alternates`, so they remain
  reachable. List every route you really replace; leave the others out.
- Several entries of one page may replace different ids. An id may be listed
  by only one page (the registry test does not enforce that yet; do not list an
  id another page lists).
- Use an entry's `keywords` to make up for what you hide: the replaced entries'
  keywords stop matching, so copy the ones people really type.

To find ids, search `data/settings-index.json` (ids look like `ms.network-wifi`,
`cp.Microsoft.Sound`, `cpl.ncpa`, `msc.services`, `cmd.regedit`) or run
`python -c "import json;[print(e['id'],e['title']) for e in json.load(open('data/settings-index.json',encoding='utf-8'))['entries']]"`
from the repo root.

## 4. Applying a change and undo

Every change applies instantly and is journalled; only irreversible actions
confirm first.

```rust
// In a control callback (UI thread):
let write = /* Arc<dyn PowerWrite> */;
let (before, after) = (Value::Text(old_id.to_string()), Value::Text(new_id.to_string()));
let task = cx.background_executor().spawn(async move { write.set_active_plan(new_id) });
cx.spawn(async move |cx| match task.await {
    Ok(()) => cx.update(|cx| crate::state::record_change(
        NewChange::reversible("Power plan set to Balanced", vec![ChangeOp {
            area: "system.power".into(), key: "active_plan".into(),
            scope: Scope::Machine, before, after,
        }]),
        cx,
    )),
    Err(e) => cx.update(|cx| crate::state::toast(Toast::new(format!("Could not change the plan: {e}")), cx)),
}).detach();
```

- `record_change` shows a toast with Undo. Undo calls your `ChangeApplier`
  (registered via `appliers()` under the same area) **off the UI thread**
  with the inverted op. Compare-and-set on `before` when you can (see
  `op_journal::FakeApplier`), and return `ApplyError` on failure; the journal
  rolls back a partial undo.
- After an undo or redo, reload your page's data: observe the app state
  (`cx.observe(&cx.global::<GlobalState>().0.clone(), ..)`) and re-read when
  `AppState::undo_count` changes. Every successful undo or redo bumps it, and
  so does an answer from the helper that the setting may have moved.
- Irreversible actions (uninstall, delete a Wi-Fi profile):
  `shell::show_dialog(|focus, _, _| Dialog::confirm(focus, title, message, "Uninstall", on_confirm, on_cancel), window, cx)`
  and call `shell::close_dialog` in both handlers. Journal them with
  `NewChange::irreversible`.
- App-settings keys (`app.settings`) are reserved for the shell.

## 5. Controls

Use `op_ui::controls`; never draw literal colours: read tokens from
`cx.theme()` (`t.colors.*`, `t.spacing.*`, `t.radius.*`, `t.font.*`).

| Need | Control |
|---|---|
| A setting with a control | `Card` + `SettingRow::new(title).description(..).control(..)` |
| On/off | `Toggle` (`.on_change(|on, window, cx| ..)`) or `Checkbox` |
| One of a few | `Segmented`; one of many: `Select` (an entity; subscribe to `SelectEvent`) |
| Number | `Slider` |
| Text | `TextInput` (an entity; subscribe to `TextInputEvent`) |
| Many rows | `virtual_list` + `ListState`, or `Table` (sortable, virtualised; set rows from a background task) |
| Action | `Button` (`.primary()`, `.subtle()`, `.danger()`, `.icon()`, `Button::icon_only`) |
| Feedback | `state::toast(Toast::new(..))`, with `.with_undo(..)` |

If a control you need is missing, build it locally in your page module and
say so in your pull request, so it can move into `op-ui` later.

### House style (every page follows it)

- **Page-wide actions** (Refresh, Copy all) sit level with the title:
  `scaffold::header_with_actions`. Never a row of their own.
- **Links to Windows** go in a left-aligned, wrapping row under the card they
  belong to: `scaffold::link_row`.
- **Notices** (needs administrator, not available, warnings) use
  `op_ui::controls::Banner`; its text wraps.
- **Sliders** update the page on `on_change` (live preview) and make the
  journalled write on `Slider::on_commit`, which fires once when a drag or key
  adjustment ends. No timers.
- **Tables** share one column layout between header and rows; use
  `Column::proportional` for text columns and let numeric columns right-align.
  Lists and tables carry a `Scrollbar`; `scaffold::body` adds one for the page.
- **Copy buttons** show `icons::COPY`, and a tick only briefly after copying.
- **Secrets.** A page that lists values which may be secrets (environment
  variables, keys, tokens) masks them by default at a fixed length with a
  per-row Show, as `pages/system/environment.rs` does (`looks_secret`). No such
  value may appear in a toast, a History description, a log line or a test.

### Changes that need administrator

- Machine-wide writes go through the one helper session
  (`crates/op-app/src/helper/`). Your `op-win` layer keeps a small typed
  request enum; `helper/convert.rs` maps it to `op-proto` with a test per
  variant. Do not add a request that carries a path, a registry key, a command
  line or any free-form text: open an issue first if you think you need one.
- Wrap the write in `capture_write` and record it with `record_change_ids`,
  so the journal entry carries the helper's journal ids.
- **Undo is routed by those ids, not by the scope label.** An entry with helper
  ids is undone by the helper; an entry without them is undone by your page's
  applier, even when its ops are labelled `Scope::Machine` (power plans and
  the time zone are written by the UI process and labelled that way).
- **Ask the helper's status, do not guess it.** `crate::helper::admin_status(cx)`
  gives an `AdminStatus` while you draw (it never waits): `usable`, the
  `note` to show above the administrator controls, and the `label` for a
  control that cannot be used ("Off in this build", "Needs the installed
  version", "Helper missing", "Versions differ", or the plain "Needs
  administrator"). Narrow it with what your own backend reports
  (`narrowed(backend_usable)`), never widen it. In tests and development
  builds the helper does not start, so the controls are disabled and say why.
  Never prompt from a test. Show a refusal with `helper::report_failure` or
  `Failure::message`, so the sentence says what happened to the change.
- A first change asks for permission once. A declined prompt changes
  nothing, and the next change asks again. Do not say more than that.

## GPUI 0.3.0 pitfalls (learned the hard way)

- **Focus:** `.focusable()` alone is not a Tab stop. Use
  `.track_focus(&handle)` with `cx.focus_handle().tab_stop(true)`, or
  `op_ui::controls::keyed_focus(id, window, cx)` in a `RenderOnce`.
- **Focus ring:** show it only when `op_ui::controls::has_visible_focus(&h, window)`
  (keyboard focus), via `focus_ring(radius, cx)` as a child of a
  `.relative()` element.
- **Accessibility:** `.role()` and `.aria_*()` need a stateful element: call
  `.id(..)` first.
- **Enter and Space:** a focused element with `on_click` is clicked on key-up
  of Enter or Space. Don't also bind Enter in a context that has clickable
  children, or it fires twice.
- **Keys:** bindings beat `on_key_down`. A binding in an outer context
  (`Shell`) swallows keys before an inner element's `on_key_down` sees them,
  so prefer actions in your own key context for arrows.
- **Lists:** `uniform_list` rows must all be the same height. Build rows with
  `cx.processor(|this, range, window, cx| ..)` to read your entity.
- **Helpers returning elements:** a function that takes `window`/`cx` and
  returns `impl IntoElement` captures their lifetimes under edition 2024. Add
  `+ use<>` if you call it in a loop.
- **Popups:** use `deferred(anchored().child(..))` so they draw on top.
- **Appearance:** GPUI notifies only light/dark flips. Accent changes come
  from `op_win::appearance` (already handled by the shell).
- **Window frame:** GPUI resets DWM's dark-frame flag on system changes; the
  shell re-applies ours. Don't touch window attributes from a page.
- **Screenshots:** `PrintWindow` shows Mica as a flat colour. Make
  captures with `scripts/visual-check.ps1`, which starts the app with
  `--view-only`, so its window takes no focus and no input.
- **Dialogs:** `show_dialog`/`close_dialog` update the shell entity; call
  them from page code and control callbacks, never from inside the shell's
  own listeners.
- **`Category::icon()`** returns a `&'static str` glyph.
- **Logging:** `log::*` goes to the debugger stream (DebugView), not a
  console.

## Before you finish

```
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

Add a headless test for your page in your own module if it has behaviour
beyond rendering (see the `shell.rs` tests for the `TestAppContext` setup);
the shell's tests already render every registered page in every built-in
theme. In your pull request, say what you could not verify.

Give each working copy its own `target` folder (the default). Pointing
`CARGO_TARGET_DIR` at a shared folder can mix crates built from different
sources. Check how the page looks in all three themes with
`scripts/visual-check.ps1`. Look at captures before you share them: some pages
show your own data.
