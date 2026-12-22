//! Environment variables: your variables and the system (all users)
//! variables are both editable, PATH as a reorderable list that flags empty,
//! duplicate and missing folders.
//!
//! - **Your variables** are written by this process, in your own account.
//! - **System variables** are written by the elevated helper
//!   (`machine_env.rs`, protocol 6). The page mirrors the helper's policy so
//!   the owner is told before a request is refused: Windows-defined names
//!   are read only with a reason, `Path`, `PATHEXT`, `TEMP` and `TMP` ask for
//!   an extra confirmation, every delete asks, the rest applies at once.
//!   Without a helper (a copy that cannot start it) the section is read only
//!   and says why.
//!
//! Every change keeps the variable's registry type (an expandable PATH stays
//! expandable), tells running programs once (this process does, never the
//! helper), and can be undone. Programs that are already running keep the
//! old values. A variable's value is masked when its name looks secret and
//! is never put in a message, a History line or a log.

use super::machine_env::{self, Change, Gate, HelperState, Secret};
use super::{CAT, Load, SystemBackend, current_backend, open_indexed};
use crate::page::{PageArgs, PageInfo};
use crate::pages::scaffold;
use crate::shell::{close_dialog, show_dialog};
use crate::state::{GlobalState, Services, record_change, record_change_ids, toast};
use gpui::{
    AnyElement, AnyView, App, AppContext, Context, Entity, IntoElement, Render, ScrollHandle,
    SharedString, Subscription, Window, div, prelude::*,
};
use op_core::{PageId, SettingEntry, SettingTarget};
use op_proto::env::{MAX_ENV_NAME_UNITS, MAX_ENV_VALUE_UNITS};
use op_ui::ActiveThemeExt;
use op_ui::controls::{
    Button, ButtonVariant, Card, Dialog, DialogAction, SettingRow, TextInput, TextInputEvent,
    Toast, section_header,
};
use op_ui::icons;
use op_win::Error;
use op_win::environment::{
    EnvKind, EnvRead, EnvScope, EnvVar, PATH_WARN_LEN, PathEntry, StoredValue, analyse_path,
    find_var, join_path, move_entry, split_path,
};
use std::collections::HashSet;

const ID: PageId = PageId::new("system.env");

pub(super) const INFO: PageInfo = PageInfo {
    id: ID,
    title: "Environment variables",
    description: "Edit your variables and PATH; see the system ones",
    category: CAT,
    icon: icons::CODE,
    entries: ENTRIES,
    build,
};

static ENTRIES: &[SettingEntry] = &[
    SettingEntry::new(
        "system.env.user",
        "Environment variables",
        "Add, change or delete your user environment variables",
        &[
            "env",
            "java_home",
            "set variable",
            "user variables",
            "temp folder",
            "system variables",
        ],
        CAT,
        SettingTarget::anchor(ID, "user"),
    )
    .replacing(&["cmd.EnvironmentVariables"]),
    SettingEntry::new(
        "system.env.path",
        "Edit PATH",
        "Add, remove and reorder the folders in your PATH",
        &["add to path", "path variable", "edit path", "path order"],
        CAT,
        SettingTarget::anchor(ID, "path"),
    ),
    SettingEntry::new(
        "system.env.system",
        "System environment variables",
        "Add, change or delete variables for all users, and edit the system PATH",
        &[
            "machine variables",
            "system path",
            "windir",
            "all users",
            "machine path",
            "edit system path",
        ],
        CAT,
        SettingTarget::anchor(ID, "system"),
    ),
];

// 0 is the header, 1 the toolbar, then the sections.
// Section 0 is the header (with its actions).
const ANCHORS: &[(&str, usize)] = &[("user", 1), ("path", 2), ("system", 3)];

fn build(args: &PageArgs, window: &mut Window, cx: &mut App) -> AnyView {
    let anchor = args.anchor;
    cx.new(|cx| EnvPage::new(anchor, window, cx)).into()
}

/// Parts of a name that mark a variable as probably secret (API keys,
/// tokens, passwords). Matched case-insensitively anywhere in the name.
const SECRET_PARTS: [&str; 8] = [
    "KEY",
    "TOKEN",
    "SECRET",
    "PASSWORD",
    "PASSWD",
    "PWD",
    "CREDENTIAL",
    "AUTH",
];

/// Whether a variable's name suggests its value is a secret. Such values
/// are masked until the user asks to see them. Errs on the side of masking.
pub(crate) fn looks_secret(name: &str) -> bool {
    let n = name.to_ascii_uppercase();
    SECRET_PARTS.iter().any(|p| n.contains(p)) || n.ends_with("_PAT")
}

/// Whether a value carries credentials in a URL
/// (`scheme://user:password@host/...`, or a token as the user part). Such a
/// value is a secret whatever the variable is called: proxy and database
/// URLs usually are.
pub(crate) fn carries_credentials(value: &str) -> bool {
    value.match_indices("://").any(|(i, _)| {
        let rest = &value[i + 3..];
        // The authority ends at the first of these; a user part before an
        // `@` inside it is the credential.
        let end = rest
            .find(|c: char| matches!(c, '/' | '?' | '#' | ';' | ',') || c.is_whitespace())
            .unwrap_or(rest.len());
        rest[..end].contains('@')
    })
}

/// Whether a variable's value is masked until the owner asks to see it: its
/// name suggests a secret, or its value carries credentials.
pub(crate) fn is_secret(v: &EnvVar) -> bool {
    looks_secret(&v.name) || carries_credentials(&v.value)
}

/// What a masked value shows: always the same length, so the real length
/// is not given away either.
pub(crate) const MASK: &str = "••••••••••••";

/// The accessible name of a row's action ("Delete NAME"). It takes the
/// variable's name and nothing else of the variable: a value can be a
/// secret and never goes into a name a screen reader says or a tool reads.
pub(crate) fn action_name(action: &str, name: &str) -> String {
    format!("{action} {name}")
}

/// The text a variable row shows as its description: the value (shortened)
/// and, for an unmasked value that refers to other variables, a note.
/// A secret value shows [`MASK`] unless `revealed`.
pub(crate) fn shown_value(v: &EnvVar, revealed: bool) -> String {
    if is_secret(v) && !revealed {
        return MASK.to_string();
    }
    // An expandable value only matters to the reader when it refers to
    // another variable (%USERPROFILE%...); say that in plain words.
    let kind = match v.kind {
        EnvKind::ExpandSz if v.value.contains('%') => " · uses other variables",
        _ => "",
    };
    format!("{}{kind}", shorten(&v.value, 160))
}

/// The key a revealed variable is remembered by: scope and name (names are
/// case-insensitive on Windows).
fn reveal_key(scope: EnvScope, name: &str) -> (EnvScope, String) {
    (scope, name.to_ascii_uppercase())
}

/// A value cut to one readable line.
pub(crate) fn shorten(s: &str, max: usize) -> String {
    let one: String = s
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    if one.chars().count() <= max {
        one
    } else {
        let cut: String = one.chars().take(max).collect();
        format!("{cut}…")
    }
}

/// What a PATH row says about its entry.
pub(crate) fn path_note(e: &PathEntry) -> Option<String> {
    if e.empty {
        Some("Empty entry".into())
    } else if e.missing && e.duplicate {
        Some("Folder not found, and listed earlier".into())
    } else if e.missing {
        Some("Folder not found".into())
    } else if e.duplicate {
        Some("Already listed earlier".into())
    } else if e.expanded != e.raw {
        Some(e.expanded.clone())
    } else {
        None
    }
}

struct Data {
    user: Vec<EnvVar>,
    machine: Vec<EnvVar>,
    /// The system values exactly as stored: the conflict guard and
    /// "can this be edited" come from these bytes, not from the text.
    machine_stored: Vec<StoredValue>,
    user_path: Vec<PathEntry>,
    machine_path: Vec<PathEntry>,
    /// Whether the system variables can be changed from this copy.
    helper: HelperState,
}

fn path_entries(read: &dyn EnvRead, vars: &[EnvVar]) -> Vec<PathEntry> {
    match find_var(vars, "Path") {
        Some(v) => analyse_path(&split_path(&v.value), &|s| read.expand(s), &|p| {
            read.dir_exists(p)
        }),
        None => Vec::new(),
    }
}

fn read_data(read: &dyn EnvRead, session: &crate::helper::HelperSession) -> Result<Data, Error> {
    let user = read.list(EnvScope::User)?;
    // One read: the rows, the editor text and the guard all come from the
    // same bytes (a second read could see a change the owner never saw).
    let machine_stored = read.stored(EnvScope::Machine)?;
    let machine: Vec<EnvVar> = machine_stored
        .iter()
        .filter_map(op_win::environment::StoredValue::to_var)
        .collect();
    Ok(Data {
        user_path: path_entries(read, &user),
        machine_path: path_entries(read, &machine),
        user,
        machine,
        machine_stored,
        // Looks at the disk once (never launches the helper): off the UI
        // thread, like everything in this function.
        helper: machine_env::helper_state(session),
    })
}

pub struct EnvPage {
    scroll: ScrollHandle,
    backend: SystemBackend,
    load: Load,
    data: Option<Data>,
    name: Entity<TextInput>,
    value: Entity<TextInput>,
    folder: Entity<TextInput>,
    /// The editor for system variables (add or change).
    m_name: Entity<TextInput>,
    m_value: Entity<TextInput>,
    m_folder: Entity<TextInput>,
    /// The system variable being changed through the helper, if any.
    machine_busy: Option<String>,
    /// What the owner saw when Edit filled the editor: the variable (upper
    /// case) and its stored form. Save guards against that, not against
    /// whatever a later read found.
    m_expect: Option<(String, op_proto::env::EnvExpect)>,
    /// An undo or redo ran: if the system variables differ after the next
    /// read, running programs are told (History may have undone a change
    /// made earlier, through the helper).
    after_undo: bool,
    generation: u64,
    undo_seen: u64,
    /// Secret-looking variables the user chose to show. Kept only while the
    /// page is open: leaving it masks them again.
    revealed: HashSet<(EnvScope, String)>,
    _subs: Vec<Subscription>,
}

impl EnvPage {
    fn new(anchor: Option<&'static str>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let state = cx.global::<GlobalState>().0.clone();
        let undo_seen = state.read(cx).undo_count;
        let name = cx.new(|cx| {
            TextInput::new(cx)
                .label("Variable name")
                .placeholder("Name")
                .max_len(255)
        });
        let value = cx.new(|cx| {
            TextInput::new(cx)
                .label("Variable value")
                .placeholder("Value")
                .max_len(32_767)
        });
        let folder = cx.new(|cx| {
            TextInput::new(cx)
                .label("Folder to add to PATH")
                .placeholder("C:\\Tools\\bin or %USERPROFILE%\\bin")
                .max_len(1_000)
        });
        let m_name = cx.new(|cx| {
            TextInput::new(cx)
                .label("System variable name")
                .placeholder("Name")
                // A backstop in bytes, three per UTF-16 unit at most. The
                // real limit is the registry's, in UTF-16 units: the page
                // refuses a longer text by rule name, so a paste is never
                // cut without a word.
                .max_len(3 * MAX_ENV_NAME_UNITS + 4)
        });
        let m_value = cx.new(|cx| {
            TextInput::new(cx)
                .label("System variable value")
                .placeholder("Value")
                .max_len(3 * MAX_ENV_VALUE_UNITS + 4)
        });
        let m_folder = cx.new(|cx| {
            TextInput::new(cx)
                .label("Folder to add to the system PATH")
                .placeholder("C:\\Tools\\bin")
                .max_len(1_000)
        });
        let subs = vec![
            cx.observe(&state, |this: &mut Self, state, cx| {
                let n = state.read(cx).undo_count;
                if n != this.undo_seen {
                    this.undo_seen = n;
                    this.after_undo = true;
                    this.load(cx);
                }
            }),
            cx.subscribe_in(
                &m_value,
                window,
                |this: &mut Self, _, e: &TextInputEvent, window, cx| {
                    if *e == TextInputEvent::Submitted {
                        this.save_machine_variable(window, cx);
                    }
                },
            ),
            cx.subscribe_in(
                &m_folder,
                window,
                |this: &mut Self, _, e: &TextInputEvent, window, cx| {
                    if *e == TextInputEvent::Submitted {
                        this.add_machine_folder(window, cx);
                    }
                },
            ),
            cx.subscribe(&value, |this: &mut Self, _, e: &TextInputEvent, cx| {
                if *e == TextInputEvent::Submitted {
                    this.save_variable(cx);
                }
            }),
            cx.subscribe(&folder, |this: &mut Self, _, e: &TextInputEvent, cx| {
                if *e == TextInputEvent::Submitted {
                    this.add_folder(cx);
                }
            }),
        ];
        let scroll = ScrollHandle::new();
        if let Some(i) = scaffold::anchor_index(ANCHORS, anchor) {
            scroll.scroll_to_top_of_item(i);
        }
        let mut page = EnvPage {
            scroll,
            backend: current_backend(),
            load: Load::Loading,
            data: None,
            name,
            value,
            folder,
            m_name,
            m_value,
            m_folder,
            machine_busy: None,
            m_expect: None,
            after_undo: false,
            generation: 0,
            undo_seen,
            revealed: HashSet::new(),
            _subs: subs,
        };
        page.load(cx);
        page
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        self.generation += 1;
        let generation = self.generation;
        let read = self.backend.env_read.clone();
        let session = cx.global::<Services>().helper.clone();
        let task = cx
            .background_executor()
            .spawn(async move { read_data(read.as_ref(), &session) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            this.update(cx, |p, cx| {
                if p.generation != generation {
                    return;
                }
                match result {
                    Ok(d) => {
                        // After an undo or redo that moved the system
                        // variables, tell running programs (once, shortly).
                        let moved = std::mem::take(&mut p.after_undo)
                            && p.data.as_ref().is_some_and(|old| old.machine != d.machine);
                        p.data = Some(d);
                        p.load = Load::Ready;
                        if moved {
                            machine_env::schedule_broadcast(cx);
                        }
                    }
                    Err(e) => p.load = Load::Failed(e.to_string()),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// Sets a user variable off the UI thread; journals it; reloads.
    fn run_set(&mut self, name: String, value: String, kind: EnvKind, cx: &mut Context<Self>) {
        let service = self.backend.env_service();
        let task = cx.background_executor().spawn({
            let name = name.clone();
            async move { service.set(EnvScope::User, &name, &value, kind) }
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            this.update(cx, |p, cx| {
                match result {
                    Ok(Some(change)) => record_change(change, cx),
                    Ok(None) => {}
                    Err(e) => toast(Toast::new(format!("Could not save {name}: {e}")), cx),
                }
                p.load(cx);
            })
            .ok();
        })
        .detach();
    }

    fn run_remove(&mut self, name: String, cx: &mut Context<Self>) {
        let service = self.backend.env_service();
        let task = cx.background_executor().spawn({
            let name = name.clone();
            async move { service.remove(EnvScope::User, &name) }
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            this.update(cx, |p, cx| {
                match result {
                    Ok(change) => record_change(change, cx),
                    Err(e) => toast(Toast::new(format!("Could not delete {name}: {e}")), cx),
                }
                p.load(cx);
            })
            .ok();
        })
        .detach();
    }

    /// Saves the name and value in the editor. An existing variable keeps its
    /// registry type; a new one is expandable only if it uses `%VAR%`.
    fn save_variable(&mut self, cx: &mut Context<Self>) {
        let name = self.name.read(cx).text().trim().to_string();
        let value = self.value.read(cx).text().to_string();
        let kind = self
            .data
            .as_ref()
            .and_then(|d| find_var(&d.user, &name))
            .map_or_else(|| EnvKind::infer(&value), |v| v.kind);
        self.name.update(cx, |t, cx| t.set_text("", cx));
        self.value.update(cx, |t, cx| t.set_text("", cx));
        self.run_set(name, value, kind, cx);
    }

    /// Puts a variable in the editor. A masked value appears there (the
    /// user asked to edit it) but stays masked in its row.
    fn edit_variable(&mut self, name: &str, cx: &mut Context<Self>) {
        let Some(v) = self
            .data
            .as_ref()
            .and_then(|d| find_var(&d.user, name))
            .cloned()
        else {
            return;
        };
        self.name.update(cx, |t, cx| t.set_text(v.name, cx));
        self.value.update(cx, |t, cx| t.set_text(v.value, cx));
    }

    /// The user's PATH as stored: name, kind and entries.
    fn user_path(&self) -> (String, EnvKind, Vec<String>) {
        match self.data.as_ref().and_then(|d| find_var(&d.user, "Path")) {
            Some(v) => (v.name.clone(), v.kind, split_path(&v.value)),
            None => ("Path".into(), EnvKind::ExpandSz, Vec::new()),
        }
    }

    fn edit_path(&mut self, f: impl FnOnce(&mut Vec<String>), cx: &mut Context<Self>) {
        let (name, kind, mut entries) = self.user_path();
        f(&mut entries);
        self.run_set(name, join_path(&entries), kind, cx);
    }

    fn add_folder(&mut self, cx: &mut Context<Self>) {
        let folder = self.folder.read(cx).text().trim().to_string();
        if folder.is_empty() {
            return;
        }
        self.folder.update(cx, |t, cx| t.set_text("", cx));
        self.edit_path(|e| e.push(folder), cx);
    }

    // ---- system (all users) variables, through the elevated helper ----

    /// The system variable named `name` (any letter case), as last read.
    fn machine_var(&self, name: &str) -> Option<&EnvVar> {
        self.data.as_ref().and_then(|d| find_var(&d.machine, name))
    }

    /// The same variable's exact stored form.
    fn machine_stored(&self, name: &str) -> Option<&StoredValue> {
        self.data.as_ref().and_then(|d| {
            d.machine_stored
                .iter()
                .find(|s| s.name.eq_ignore_ascii_case(name))
        })
    }

    /// Whether system variables can be changed at all from this copy.
    fn machine_can_change(&self) -> bool {
        self.data.as_ref().is_some_and(|d| d.helper.can_change())
    }

    /// What the owner may do with the system PATH, if it exists.
    fn machine_path_gate(&self) -> Option<Gate> {
        self.machine_var("Path")
            .map(|v| machine_env::edit_gate(&v.name, self.machine_stored(&v.name)))
    }

    fn machine_path_editable(&self) -> bool {
        self.machine_can_change()
            && matches!(
                self.machine_path_gate(),
                Some(Gate::Free | Gate::Confirm(_))
            )
    }

    /// The system PATH as stored: name, kind and entries.
    fn machine_path(&self) -> Option<(String, EnvKind, Vec<String>)> {
        self.machine_var("Path")
            .map(|v| (v.name.clone(), v.kind, split_path(&v.value)))
    }

    /// Puts a system variable in the editor (a masked value stays masked in
    /// its row; the owner asked to edit it).
    fn edit_machine_variable(&mut self, name: &str, cx: &mut Context<Self>) {
        let Some(v) = self.machine_var(name).cloned() else {
            return;
        };
        self.m_expect = Some((
            v.name.to_ascii_uppercase(),
            machine_env::expect_for(self.machine_stored(&v.name)),
        ));
        self.m_name.update(cx, |t, cx| t.set_text(v.name, cx));
        self.m_value.update(cx, |t, cx| t.set_text(v.value, cx));
    }

    /// The guard for saving the variable `name`: what Edit showed if the
    /// editor was filled from it, else what the page holds now.
    fn expect_when_saving(&self, name: &str) -> op_proto::env::EnvExpect {
        match &self.m_expect {
            Some((edited, expect)) if edited.eq_ignore_ascii_case(name) => expect.clone(),
            _ => machine_env::expect_for(self.machine_stored(name)),
        }
    }

    /// Saves the system variable in the editor. An existing one keeps its
    /// stored spelling and registry type; a new one is expandable only if it
    /// uses `%VAR%`.
    fn save_machine_variable(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let typed = self.m_name.read(cx).text().trim().to_string();
        let value = self.m_value.read(cx).text().to_string();
        let existing = self.machine_var(&typed).cloned();
        let typed_name = typed.clone();
        let change = Change::Set {
            name: existing.as_ref().map_or(typed, |v| v.name.clone()),
            kind: existing
                .as_ref()
                .map_or_else(|| EnvKind::infer(&value), |v| v.kind),
            value: Secret(value),
            expect: self.expect_when_saving(&typed_name),
        };
        // Cleared only when the change goes ahead or is asked about; a name
        // the policy refuses stays in the field so it can be fixed.
        if self.dispatch(change, window, cx) {
            self.m_name.update(cx, |t, cx| t.set_text("", cx));
            self.m_value.update(cx, |t, cx| t.set_text("", cx));
            self.m_expect = None;
        }
    }

    /// Changes the system PATH as one value.
    fn edit_machine_path(
        &mut self,
        f: impl FnOnce(&mut Vec<String>),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((name, kind, mut entries)) = self.machine_path() else {
            return;
        };
        f(&mut entries);
        let change = Change::Set {
            expect: machine_env::expect_for(self.machine_stored(&name)),
            name,
            kind,
            value: Secret(join_path(&entries)),
        };
        self.dispatch(change, window, cx);
    }

    fn add_machine_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let folder = self.m_folder.read(cx).text().trim().to_string();
        if folder.is_empty() {
            return;
        }
        self.m_folder.update(cx, |t, cx| t.set_text("", cx));
        self.edit_machine_path(|e| e.push(folder), window, cx);
    }

    /// Deletes a system variable, after its confirmation.
    fn delete_machine_variable(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(v) = self.machine_var(name).cloned() else {
            return;
        };
        let change = Change::Delete {
            expect: machine_env::expect_for(self.machine_stored(&v.name)),
            name: v.name,
        };
        self.dispatch(change, window, cx);
    }

    /// What a system change needs before it is sent: nothing, a
    /// confirmation, or a refusal (the helper's own policy, said first).
    fn gate_for(&self, change: &Change) -> Gate {
        match change {
            Change::Set { name, .. } => machine_env::edit_gate(name, self.machine_stored(name)),
            Change::Delete { name, .. } => match self.machine_stored(name) {
                Some(s) => machine_env::delete_gate(name, s),
                None => Gate::Refused(format!("{name} no longer exists.")),
            },
        }
    }

    /// Decides what happens to a system change: refuse it with the reason,
    /// ask first, or send it. True if it was sent or asked about (so an
    /// editor can clear itself).
    fn dispatch(&mut self, change: Change, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.machine_busy.is_some() {
            return false;
        }
        if !self.machine_can_change() {
            toast(
                Toast::new("System variables cannot be changed from this copy of OxidePanel."),
                cx,
            );
            return false;
        }
        if let Some(why) = change.invalid() {
            toast(Toast::new(format!("{why} Nothing was changed.")), cx);
            return false;
        }
        match self.gate_for(&change) {
            Gate::Refused(why) => {
                toast(Toast::new(format!("{why} Nothing was changed.")), cx);
                false
            }
            Gate::Free => {
                self.send_machine(change, cx);
                true
            }
            Gate::Confirm(risk) => {
                self.ask(
                    machine_env::confirmation(risk, change.name()),
                    change,
                    window,
                    cx,
                );
                true
            }
        }
    }

    /// Opens the confirmation. Nothing is sent unless it is confirmed.
    fn ask(
        &mut self,
        c: machine_env::Confirmation,
        change: Change,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let this = cx.entity().downgrade();
        let delete = change.is_delete();
        let (title, body, label) = (c.title, c.body, c.label);
        show_dialog(
            move |focus, _, _| {
                let (this, change, label) = (this.clone(), change.clone(), label.clone());
                Dialog::new(focus, title.clone(), |_, window, cx| {
                    close_dialog(window, cx)
                })
                .body(
                    div()
                        .debug_selector(|| "env-confirm-body".into())
                        .child(body.clone()),
                )
                .action(DialogAction::new(
                    "env-confirm-cancel",
                    "Cancel",
                    ButtonVariant::Secondary,
                    |_, window, cx| close_dialog(window, cx),
                ))
                .action(DialogAction::new(
                    "env-confirm-ok",
                    label,
                    if delete {
                        ButtonVariant::Danger
                    } else {
                        ButtonVariant::Primary
                    },
                    move |_, window, cx| {
                        close_dialog(window, cx);
                        let change = change.clone();
                        this.update(cx, |p, cx| p.send_machine(change, cx)).ok();
                    },
                ))
            },
            window,
            cx,
        );
    }

    /// Sends a system change to the helper (which may raise the one
    /// administrator prompt) off the UI thread, then records it with the
    /// helper's journal ids (so undo goes back through the helper), tells
    /// running programs, and reads the variables again.
    fn send_machine(&mut self, change: Change, cx: &mut Context<Self>) {
        if self.machine_busy.is_some() {
            return;
        }
        self.machine_busy = Some(change.name().to_string());
        // What Edit showed stays until its own variable is changed: any
        // other system change leaves the guard alone.
        if self
            .m_expect
            .as_ref()
            .is_some_and(|(edited, _)| edited.eq_ignore_ascii_case(change.name()))
        {
            self.m_expect = None;
        }
        cx.notify();
        let session = cx.global::<Services>().helper.clone();
        let existed = self.machine_var(change.name()).is_some();
        let sent = change.clone();
        let task = cx.background_executor().spawn(async move {
            crate::helper::capture_write(|| machine_env::send(&session, &sent))
        });
        cx.spawn(async move |this, cx| {
            let (result, receipt) = task.await;
            let journal = move |cx: &mut gpui::App| {
                let name = change.name().to_string();
                match result {
                    Ok(sent) => {
                        record_change_ids(
                            machine_env::new_change(&change, &sent),
                            &receipt.ids,
                            cx,
                        );
                        machine_env::schedule_broadcast(cx);
                    }
                    Err(f) => {
                        match machine_env::failure_text(&f, &name) {
                            Some(text) => {
                                toast(Toast::new(text), cx);
                                if receipt.helper_answered() {
                                    crate::helper::refresh_history(cx);
                                }
                            }
                            None => crate::helper::report_failure(
                                &receipt,
                                || format!("Could not change {name}."),
                                cx,
                            ),
                        }
                        // Made, or maybe made: History lists it, and programs
                        // are told in case it landed.
                        crate::helper::record_unsettled(
                            &change.description(existed),
                            machine_env::unsettled_ops(&change),
                            op_win::environment::AREA_ENV,
                            crate::helper::Undo::ByRecord,
                            &receipt,
                            cx,
                        );
                        if receipt.may_have_changed() {
                            machine_env::schedule_broadcast(cx);
                        }
                    }
                }
            };
            crate::helper::finish_write(&this, cx, journal, |p, (), cx| {
                p.machine_busy = None;
                // Either way the page shows what is set now.
                p.load(cx);
            });
        })
        .detach();
    }

    /// A PATH list edit in either scope.
    fn edit_path_in(
        &mut self,
        scope: EnvScope,
        f: impl FnOnce(&mut Vec<String>),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match scope {
            EnvScope::User => self.edit_path(f, cx),
            EnvScope::Machine => self.edit_machine_path(f, window, cx),
        }
    }

    fn path_row(
        &self,
        i: usize,
        e: &PathEntry,
        scope: EnvScope,
        cx: &mut Context<Self>,
    ) -> SettingRow {
        let editable = match scope {
            EnvScope::User => true,
            EnvScope::Machine => self.machine_path_editable(),
        };
        let t = cx.theme().clone();
        let this = cx.entity().downgrade();
        let title = if e.empty {
            "(empty)".to_string()
        } else {
            e.raw.clone()
        };
        let mut row = SettingRow::new(SharedString::from(title)).id(SharedString::from(format!(
            "path-{}-{i}",
            if scope == EnvScope::User {
                "user"
            } else {
                "system"
            }
        )));
        if let Some(n) = path_note(e) {
            row = row.description(SharedString::from(n));
        }
        if !editable {
            return row;
        }
        let count = self.data.as_ref().map_or(0, |d| match scope {
            EnvScope::User => d.user_path.len(),
            EnvScope::Machine => d.machine_path.len(),
        });
        let busy = scope == EnvScope::Machine && self.machine_busy.is_some();
        let scope_id = if scope == EnvScope::User {
            "user"
        } else {
            "system"
        };
        let btn = |id: &'static str, glyph: &'static str, label: &'static str, disabled: bool| {
            Button::icon_only(
                SharedString::from(format!(
                    "{id}-{}-{i}",
                    if scope == EnvScope::User {
                        "user"
                    } else {
                        "system"
                    }
                )),
                glyph,
                label,
            )
            .subtle()
            .disabled(disabled || busy)
        };
        let up = {
            let this = this.clone();
            btn("path-up", icons::CHEVRON_UP, "Move up", i == 0).on_click(move |_, window, cx| {
                this.update(cx, |p, cx| {
                    p.edit_path_in(scope, |v| move_entry(v, i, i.saturating_sub(1)), window, cx)
                })
                .ok();
            })
        };
        let down = {
            let this = this.clone();
            btn(
                "path-down",
                icons::CHEVRON_DOWN,
                "Move down",
                i + 1 >= count,
            )
            .on_click(move |_, window, cx| {
                this.update(cx, |p, cx| {
                    p.edit_path_in(scope, |v| move_entry(v, i, i + 1), window, cx)
                })
                .ok();
            })
        };
        let remove = {
            let this = this.clone();
            btn("path-remove", icons::CLOSE, "Remove from PATH", false).on_click(
                move |_, window, cx| {
                    this.update(cx, |p, cx| {
                        p.edit_path_in(
                            scope,
                            |v| {
                                if i < v.len() {
                                    v.remove(i);
                                }
                            },
                            window,
                            cx,
                        )
                    })
                    .ok();
                },
            )
        };
        row.control(
            div()
                .flex()
                .items_center()
                .gap(t.spacing.xs)
                .child(up)
                .child(
                    div()
                        .debug_selector(move || format!("path-down-{scope_id}-{i}"))
                        .child(down),
                )
                .child(remove),
        )
    }

    /// Whether a secret-looking variable is shown in full.
    fn is_revealed(&self, scope: EnvScope, name: &str) -> bool {
        self.revealed.contains(&reveal_key(scope, name))
    }

    /// Shows or masks a secret-looking variable's value in its row.
    fn toggle_reveal(&mut self, scope: EnvScope, name: &str, cx: &mut Context<Self>) {
        let key = reveal_key(scope, name);
        if !self.revealed.remove(&key) {
            self.revealed.insert(key);
        }
        cx.notify();
    }

    /// The description a variable's row shows (masked or not).
    pub(crate) fn row_text(&self, v: &EnvVar, scope: EnvScope) -> String {
        shown_value(v, self.is_revealed(scope, &v.name))
    }

    fn var_row(&self, v: &EnvVar, scope: EnvScope, cx: &mut Context<Self>) -> SettingRow {
        let t = cx.theme().clone();
        let this = cx.entity().downgrade();
        let scope_id = if scope == EnvScope::User {
            "user"
        } else {
            "system"
        };
        // For a system variable: what the helper's policy lets the owner do.
        // `None`: a user variable, or a system section that is read only.
        let machine = (scope == EnvScope::Machine && self.machine_can_change()).then(|| {
            (
                machine_env::edit_gate(&v.name, self.machine_stored(&v.name)),
                self.machine_stored(&v.name)
                    .map_or(Gate::Refused(op_proto::env::ENV_NOT_EDITABLE.into()), |s| {
                        machine_env::delete_gate(&v.name, s)
                    }),
            )
        });
        let mut text = self.row_text(v, scope);
        if let Some((edit, delete)) = &machine {
            let note = match (edit, delete) {
                (Gate::Refused(_), _) => Some(machine_env::short_reason(&v.name, false)),
                (_, Gate::Refused(_)) => Some(machine_env::short_reason(&v.name, true)),
                _ => None,
            };
            if let Some(note) = note {
                text = format!("{text} · {note}");
            }
        }
        let row = SettingRow::new(SharedString::from(v.name.clone()))
            .id(SharedString::from(format!("env-{scope_id}-{}", v.name)))
            .description(SharedString::from(text));
        // Secret-looking values are masked; Show reveals one until the page
        // is left.
        let show = is_secret(v).then(|| {
            let (this, name) = (this.clone(), v.name.clone());
            let label = if self.is_revealed(scope, &v.name) {
                "Hide"
            } else {
                "Show"
            };
            Button::new(
                SharedString::from(format!("env-show-{scope_id}-{name}")),
                label,
            )
            .small()
            .aria_label(SharedString::from(action_name(
                &format!("{label} the value of"),
                &name,
            )))
            .on_click(move |_, _, cx| {
                this.update(cx, |p, cx| p.toggle_reveal(scope, &name, cx))
                    .ok();
            })
        });
        if scope == EnvScope::Machine && machine.is_none() {
            return match show {
                Some(show) => row.control(show),
                None => row,
            };
        }
        let (can_edit, can_delete) = match &machine {
            None => (true, true),
            Some((e, d)) => (
                !matches!(e, Gate::Refused(_)),
                !matches!(d, Gate::Refused(_)),
            ),
        };
        let busy = machine.is_some() && self.machine_busy.is_some();
        let suffix = if scope == EnvScope::Machine {
            " (all users)"
        } else {
            ""
        };
        let name = v.name.clone();
        let edit = can_edit.then(|| {
            let (this, name) = (this.clone(), name.clone());
            Button::new(
                SharedString::from(format!("env-edit-{scope_id}-{name}")),
                "Edit",
            )
            .small()
            .disabled(busy)
            .aria_label(SharedString::from(format!(
                "{}{suffix}",
                action_name("Edit", &name)
            )))
            .on_click(move |_, _, cx| {
                this.update(cx, |p, cx| match scope {
                    EnvScope::User => p.edit_variable(&name, cx),
                    EnvScope::Machine => p.edit_machine_variable(&name, cx),
                })
                .ok();
            })
        });
        let delete = can_delete.then(|| {
            let name = name.clone();
            Button::new(
                SharedString::from(format!("env-delete-{scope_id}-{name}")),
                "Delete",
            )
            .small()
            .danger_text()
            .disabled(busy)
            .aria_label(SharedString::from(format!(
                "{}{suffix}",
                action_name("Delete", &name)
            )))
            .on_click(move |_, window, cx| {
                let name = name.clone();
                this.update(cx, |p, cx| match scope {
                    EnvScope::User => p.run_remove(name, cx),
                    EnvScope::Machine => p.delete_machine_variable(&name, window, cx),
                })
                .ok();
            })
        });
        row.control(
            div()
                .flex()
                .items_center()
                .gap(t.spacing.s)
                .children(show)
                .children(edit)
                .children(delete.map(|b| {
                    let id = format!("env-delete-{scope_id}-{}", v.name);
                    div().debug_selector(move || id.clone()).child(b)
                })),
        )
    }

    fn sections(&self, data: &Data, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let t = cx.theme().clone();
        let this = cx.entity().downgrade();

        // Your variables: an editor row, then the list (PATH is below).
        let mut editor = div().flex().items_center().gap(t.spacing.s);
        editor = editor
            .child(div().w(gpui::px(200.)).child(self.name.clone()))
            .child(div().flex_1().child(self.value.clone()))
            .child({
                let this = this.clone();
                Button::new("env-save", "Save")
                    .primary()
                    .on_click(move |_, _, cx| {
                        this.update(cx, |p, cx| p.save_variable(cx)).ok();
                    })
            });
        // The editor sits in its own padded card; the variables are standard
        // setting rows in a plain card, so they have the usual height and
        // dividers.
        let editor_card = Card::new().id("env-user-editor").padded().child(editor);
        let mut user_card = Card::new().id("env-user-card");
        let mut rows = 0;
        for v in data.user.iter().filter(|v| !v.is_path()) {
            user_card = user_card.child(self.var_row(v, EnvScope::User, cx));
            rows += 1;
        }
        let mut user = div()
            .flex()
            .flex_col()
            .gap(t.spacing.s)
            .child(section_header("Your variables", cx).pb_0())
            .child(editor_card)
            .when(rows > 0, |el| el.child(user_card));
        if rows == 0 {
            user = user.child(
                div()
                    .text_color(t.colors.text_muted)
                    .child("You have no variables of your own besides PATH."),
            );
        }

        // Your PATH.
        let (_, _, entries) = self.user_path();
        let len = join_path(&entries).chars().count();
        let mut path_card = Card::new().id("env-path-card");
        for (i, e) in data.user_path.iter().enumerate() {
            path_card = path_card.child(self.path_row(i, e, EnvScope::User, cx));
        }
        let add = div()
            .flex()
            .items_center()
            .gap(t.spacing.s)
            .child(div().flex_1().child(self.folder.clone()))
            .child({
                let this = this.clone();
                Button::new("path-add", "Add folder")
                    .primary()
                    .on_click(move |_, _, cx| {
                        this.update(cx, |p, cx| p.add_folder(cx)).ok();
                    })
            });
        let mut path = div()
            .flex()
            .flex_col()
            .gap(t.spacing.s)
            .child(section_header("Your PATH", cx).pb_0())
            .child(
                div()
                    .text_color(t.colors.text_muted)
                    .child("Windows searches these folders in order, after the system PATH."),
            )
            .child(Card::new().id("env-path-add").padded().child(add))
            .child(path_card);
        if len > PATH_WARN_LEN {
            path = path.child(div().text_color(t.colors.warning).child(format!(
                "Your PATH is {len} characters. Some older programs cut it off after {PATH_WARN_LEN}."
            )));
        }

        // System (all users): through the elevated helper, or read only.
        let can = self.machine_can_change();
        let intro = match &data.helper {
            HelperState::Ready => machine_env::FIRST_CHANGE_NOTE.to_string(),
            HelperState::Unavailable(why) => {
                format!("System variables are read only in this copy. {why}")
            }
        };
        let mut sys_card = Card::new().id("env-system-card");
        for v in data.machine.iter().filter(|v| !v.is_path()) {
            sys_card = sys_card.child(self.var_row(v, EnvScope::Machine, cx));
        }
        let mut sys_path = Card::new().id("env-system-path-card");
        for (i, e) in data.machine_path.iter().enumerate() {
            sys_path = sys_path.child(self.path_row(i, e, EnvScope::Machine, cx));
        }
        let busy = self.machine_busy.is_some();
        let machine_editor = Card::new().id("env-system-editor").padded().child(
            div()
                .flex()
                .items_center()
                .gap(t.spacing.s)
                .child(div().w(gpui::px(200.)).child(self.m_name.clone()))
                .child(div().flex_1().child(self.m_value.clone()))
                .child({
                    let this = this.clone();
                    Button::new("env-system-save", "Save")
                        .primary()
                        .disabled(busy)
                        .on_click(move |_, window, cx| {
                            this.update(cx, |p, cx| p.save_machine_variable(window, cx))
                                .ok();
                        })
                }),
        );
        let mut system = div()
            .flex()
            .flex_col()
            .gap(t.spacing.s)
            .child(section_header("System variables (all users)", cx).pb_0())
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(t.spacing.m)
                    // `min_w_0`: a long sentence wraps instead of pushing
                    // the button past the window's edge.
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_color(t.colors.text_muted)
                            .child(intro),
                    )
                    .child(
                        div().flex_none().child(
                            Button::new("env-edit-windows", "Edit in Windows")
                                .icon(icons::OPEN_EXTERNAL)
                                .subtle()
                                .on_click(|_, _, cx| open_indexed("cmd.EnvironmentVariables", cx)),
                        ),
                    ),
            )
            .when(can, |el| el.child(machine_editor));
        if let Some(name) = &self.machine_busy {
            system = system.child(div().text_color(t.colors.text_muted).child(format!(
                "Changing {name}… Windows may ask for administrator permission."
            )));
        }
        system = system
            .child(sys_card)
            .child(section_header("System PATH", cx));
        if self.machine_path_editable() {
            let add = div()
                .flex()
                .items_center()
                .gap(t.spacing.s)
                .child(div().flex_1().child(self.m_folder.clone()))
                .child({
                    let this = this.clone();
                    Button::new("system-path-add", "Add folder")
                        .primary()
                        .disabled(busy)
                        .on_click(move |_, window, cx| {
                            this.update(cx, |p, cx| p.add_machine_folder(window, cx))
                                .ok();
                        })
                });
            system = system
                .child(
                    div()
                        .text_color(t.colors.text_muted)
                        .child("Windows searches these folders first, for every account."),
                )
                .child(Card::new().id("env-system-path-add").padded().child(add));
        }
        let system = system.child(sys_path);

        vec![
            user.into_any_element(),
            path.into_any_element(),
            system.into_any_element(),
        ]
    }
}

impl Render for EnvPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = cx.theme().clone();
        let this = cx.entity().downgrade();
        let header = scaffold::header_with_actions(
            "Environment variables",
            Some("Changes apply at once and can be undone. Programs that are already running keep the old values."),
            Button::new("env-refresh", "Refresh")
                .icon(icons::REFRESH)
                .subtle()
                .on_click(move |_, _, cx| {
                    this.update(cx, |p, cx| p.load(cx)).ok();
                }),
            cx,
        )
        .into_any_element();
        let body: Vec<AnyElement> = match (&self.load, &self.data) {
            (Load::Failed(e), _) => vec![
                div()
                    .text_color(t.colors.warning)
                    .child(format!("Environment variables could not be read: {e}"))
                    .into_any_element(),
            ],
            (_, None) => vec![
                div()
                    .text_color(t.colors.text_muted)
                    .child("Reading environment variables…")
                    .into_any_element(),
            ],
            (_, Some(d)) => self.sections(d, cx),
        };
        let mut sections = vec![header];
        sections.extend(body);
        scaffold::body("env-page", &self.scroll, sections, cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pages::system::fakes;
    use crate::state::{Services, undo_change};
    use crate::test_support::setup;
    use gpui::{TestAppContext, VisualTestContext};

    fn open(cx: &mut TestAppContext) -> (Entity<EnvPage>, &mut VisualTestContext) {
        let (page, vcx) = cx.add_window_view(|w, cx| EnvPage::new(None, w, cx));
        vcx.run_until_parked();
        (page, vcx)
    }

    fn journal_len(cx: &mut VisualTestContext) -> usize {
        cx.update(|_, cx| {
            cx.global::<Services>()
                .journal
                .lock()
                .unwrap()
                .list()
                .unwrap()
                .len()
        })
    }

    fn toasts(cx: &mut VisualTestContext) -> usize {
        cx.update(|_, cx| cx.global::<Services>().toasts.read(cx).len())
    }

    #[test]
    fn a_masked_value_is_nowhere_in_what_the_page_hands_a_screen_reader() {
        let (mut cx, _) = setup("env-a11y", None, None);
        let (page, cx) = open(&mut cx);
        // Invented, and secret-looking: a value that must not travel.
        let value = "invented-value-0123456789";
        cx.update(|_, cx| {
            page.update(cx, |p, cx| {
                p.name
                    .update(cx, |t, cx| t.set_text("INVENTED_API_TOKEN", cx));
                p.value.update(cx, |t, cx| t.set_text(value, cx));
                p.save_variable(cx);
            })
        });
        cx.run_until_parked();
        // A screen reader connects, so the window builds its accessibility
        // tree: every role, accessible name, description, value and element
        // id of what is rendered. (Painted text is not in it: the
        // row's text is checked on its own below.)
        let tree = |cx: &mut VisualTestContext| {
            cx.simulate_accessibility_activation();
            cx.update(|window, _| window.refresh());
            cx.run_until_parked();
            cx.update(|window, _| window.debug_a11y_tree_json())
                .expect("the window has an accessibility tree")
        };
        let masked = tree(cx);
        // It is the rendered page: the row and its actions are named in it.
        for name in [
            "Show the value of INVENTED_API_TOKEN",
            "Edit INVENTED_API_TOKEN",
            "Delete INVENTED_API_TOKEN",
        ] {
            assert!(masked.contains(name), "{name} is missing");
        }
        assert!(
            !masked.contains(value),
            "a masked value is in a name, a description, a value or an id"
        );
        // What the row paints is the mask.
        cx.update(|_, cx| {
            let p = page.read(cx);
            let v = find_var(&p.data.as_ref().unwrap().user, "INVENTED_API_TOKEN")
                .unwrap()
                .clone();
            assert_eq!(p.row_text(&v, EnvScope::User), MASK);
        });
        // The check can fail: once the user asks to edit the variable its
        // value is in the editor's field, and the same dump holds it.
        cx.update(|_, cx| page.update(cx, |p, cx| p.edit_variable("INVENTED_API_TOKEN", cx)));
        cx.run_until_parked();
        assert!(tree(cx).contains(value));
    }

    #[test]
    fn secret_names_are_recognised() {
        for name in [
            "OPENAI_API_KEY",
            "api_key",
            "GITHUB_TOKEN",
            "Client_Secret",
            "DB_PASSWORD",
            "SMTP_PASSWD",
            "MYSQL_PWD",
            "AZURE_CREDENTIALS",
            "NPM_AUTH",
            "AUTHORIZATION",
            "ADO_PAT",
            "my_pat",
        ] {
            assert!(looks_secret(name), "{name} should be masked");
        }
        for name in [
            "PATH",
            "TEMP",
            "CONTOSO_HOME",
            "PATHEXT",
            "PATTERN",
            "NUMBER_OF_PROCESSORS",
        ] {
            assert!(!looks_secret(name), "{name} should be shown");
        }
    }

    #[test]
    fn a_secret_value_is_masked_at_a_fixed_length() {
        let short = EnvVar::new("CONTOSO_API_KEY", "x", EnvKind::Sz);
        let long = EnvVar::new("CONTOSO_TOKEN", &"y".repeat(500), EnvKind::ExpandSz);
        assert_eq!(shown_value(&short, false), MASK);
        assert_eq!(shown_value(&long, false), MASK, "no length, no kind note");
        assert_eq!(shown_value(&short, true), "x");
        let plain = EnvVar::new("CONTOSO_HOME", "D:\\Contoso", EnvKind::Sz);
        assert_eq!(shown_value(&plain, false), "D:\\Contoso");
    }

    #[test]
    fn show_reveals_one_secret_row_until_the_page_is_left() {
        let (mut cx, _) = setup("env-reveal", None, None);
        let (page, cx) = open(&mut cx);
        let fake_secret = "fake-secret-0000";
        cx.update(|_, cx| {
            page.update(cx, |p, cx| {
                p.name.update(cx, |t, cx| t.set_text("CONTOSO_API_KEY", cx));
                p.value.update(cx, |t, cx| t.set_text(fake_secret, cx));
                p.save_variable(cx);
            })
        });
        cx.run_until_parked();
        let row = |cx: &mut VisualTestContext, scope| {
            cx.update(|_, cx| {
                let p = page.read(cx);
                let v = find_var(&p.data.as_ref().unwrap().user, "CONTOSO_API_KEY")
                    .unwrap()
                    .clone();
                p.row_text(&v, scope)
            })
        };
        assert_eq!(row(cx, EnvScope::User), MASK);
        // Revealing the user variable does not reveal a system one of the
        // same name.
        cx.update(|_, cx| {
            page.update(cx, |p, cx| {
                p.toggle_reveal(EnvScope::User, "contoso_api_key", cx)
            })
        });
        assert_eq!(row(cx, EnvScope::User), fake_secret);
        assert_eq!(row(cx, EnvScope::Machine), MASK);
        // Edit puts the value in the editor only; Hide masks the row again.
        cx.update(|_, cx| {
            page.update(cx, |p, cx| {
                p.toggle_reveal(EnvScope::User, "CONTOSO_API_KEY", cx);
                p.edit_variable("CONTOSO_API_KEY", cx);
            })
        });
        assert_eq!(row(cx, EnvScope::User), MASK);
        cx.update(|_, cx| {
            assert_eq!(page.read(cx).value.read(cx).text(), fake_secret);
        });
        // A new page (the page left and opened again) starts masked.
        let (again, cx) = open(cx);
        cx.update(|_, cx| assert!(again.read(cx).revealed.is_empty()));
    }

    #[test]
    fn a_secret_value_never_reaches_toasts_or_history() {
        let (mut cx, _) = setup("env-secret-history", None, None);
        let (page, cx) = open(&mut cx);
        let fake_secret = "fake-secret-1111";
        for value in [fake_secret, "fake-secret-2222"] {
            cx.update(|_, cx| {
                page.update(cx, |p, cx| {
                    p.name.update(cx, |t, cx| t.set_text("CONTOSO_TOKEN", cx));
                    p.value.update(cx, |t, cx| t.set_text(value, cx));
                    p.save_variable(cx);
                })
            });
            cx.run_until_parked();
        }
        cx.update(|_, cx| page.update(cx, |p, cx| p.run_remove("CONTOSO_TOKEN".into(), cx)));
        cx.run_until_parked();
        // The History page's own path: query the journal, build the rows.
        let entries = cx.update(|_, cx| {
            let j = cx.global::<Services>().journal.lock().unwrap();
            j.query(&op_journal::Query {
                limit: 500,
                ..op_journal::Query::default()
            })
            .unwrap()
            .entries
        });
        assert_eq!(entries.len(), 3);
        let rows =
            crate::pages::history::build_rows(0, &entries, 0, crate::pages::history::utc_time);
        let mut shown: Vec<String> = rows
            .into_iter()
            .filter_map(|r| match r {
                crate::pages::history::Row::Entry(e) => {
                    Some(format!("{} {}", e.description, e.detail))
                }
                crate::pages::history::Row::Day(_) => None,
            })
            .collect();
        let toasts = cx.update(|_, cx| cx.global::<Services>().toasts.read(cx).messages());
        shown.extend(toasts.iter().map(|m| m.to_string()));
        assert!(shown.len() >= 4, "{shown:?}");
        for text in &shown {
            assert!(!text.contains("fake-secret"), "a value leaked: {text}");
        }
        assert!(shown.iter().any(|t| t.contains("CONTOSO_TOKEN")));
    }

    #[test]
    fn notes_and_shortening() {
        let e = |raw: &str, expanded: &str, empty, duplicate, missing| PathEntry {
            raw: raw.into(),
            expanded: expanded.into(),
            empty,
            duplicate,
            missing,
        };
        assert_eq!(
            path_note(&e("", "", true, false, false)).as_deref(),
            Some("Empty entry")
        );
        assert_eq!(
            path_note(&e("a", "a", false, false, true)).as_deref(),
            Some("Folder not found")
        );
        assert_eq!(
            path_note(&e("a", "a", false, true, true)).as_deref(),
            Some("Folder not found, and listed earlier")
        );
        assert_eq!(
            path_note(&e("%X%", "C:\\x", false, false, false)).as_deref(),
            Some("C:\\x")
        );
        assert_eq!(path_note(&e("a", "a", false, false, false)), None);
        assert_eq!(shorten("abcdef", 3), "abc…");
        assert_eq!(shorten("a\nb", 10), "a b");
    }

    #[test]
    fn the_entries_replace_real_index_ids() {
        for e in ENTRIES {
            for id in e.replaces {
                assert!(op_core::index::by_id(id).is_some(), "{id}");
            }
        }
    }

    #[test]
    fn the_page_loads_both_scopes_and_flags_path_entries() {
        let (mut cx, _) = setup("env-load", None, None);
        let (page, cx) = open(&mut cx);
        cx.update(|_, cx| {
            let p = page.read(cx);
            assert_eq!(p.load, Load::Ready);
            let d = p.data.as_ref().unwrap();
            assert_eq!(d.user.len(), 3);
            assert_eq!(d.machine.len(), 3);
            // The fixture PATH: an empty entry, a missing folder, a duplicate.
            assert!(d.user_path.iter().any(|e| e.empty));
            assert!(d.user_path.iter().any(|e| e.missing && !e.empty));
            assert!(d.user_path.iter().any(|e| e.duplicate));
            assert_eq!(d.machine_path.len(), 3);
        });
    }

    #[test]
    fn a_read_failure_shows_an_error_state() {
        let (mut cx, _) = setup("env-fail", None, None);
        fakes().env.set_fail_reads(true);
        let (page, cx) = open(&mut cx);
        cx.update(|_, cx| assert!(matches!(page.read(cx).load, Load::Failed(_))));
    }

    #[test]
    fn adding_a_variable_notifies_once_and_undo_removes_it() {
        let (mut cx, _) = setup("env-add", None, None);
        let (page, cx) = open(&mut cx);
        let f = fakes();
        cx.update(|_, cx| {
            page.update(cx, |p, cx| {
                p.name.update(cx, |t, cx| t.set_text("FABRIKAM_KEY", cx));
                p.value
                    .update(cx, |t, cx| t.set_text("%CONTOSO_HOME%\\k", cx));
                p.save_variable(cx);
            })
        });
        cx.run_until_parked();
        let v = f.env.var(EnvScope::User, "FABRIKAM_KEY").unwrap();
        assert_eq!(v.kind, EnvKind::ExpandSz, "a %VAR% value is expandable");
        assert_eq!(f.env.broadcasts(), 1);
        assert_eq!(journal_len(cx), 1);
        assert_eq!(toasts(cx), 1);
        cx.update(|_, cx| undo_change(op_core::ChangeId(1), cx));
        cx.run_until_parked();
        assert!(f.env.var(EnvScope::User, "FABRIKAM_KEY").is_none());
        assert_eq!(f.env.broadcasts(), 2);
        cx.update(|_, cx| {
            assert!(find_var(&page.read(cx).data.as_ref().unwrap().user, "FABRIKAM_KEY").is_none())
        });
    }

    #[test]
    fn editing_an_existing_variable_keeps_its_type() {
        let (mut cx, _) = setup("env-edit", None, None);
        let (page, cx) = open(&mut cx);
        let f = fakes();
        cx.update(|_, cx| {
            page.update(cx, |p, cx| {
                p.edit_variable("TEMP", cx);
                p.value.update(cx, |t, cx| t.set_text("D:\\Temp", cx));
                p.save_variable(cx);
            })
        });
        cx.run_until_parked();
        let v = f.env.var(EnvScope::User, "TEMP").unwrap();
        assert_eq!((v.value.as_str(), v.kind), ("D:\\Temp", EnvKind::ExpandSz));
    }

    #[test]
    fn deleting_is_undoable() {
        let (mut cx, _) = setup("env-delete", None, None);
        let (page, cx) = open(&mut cx);
        let f = fakes();
        let old = f.env.var(EnvScope::User, "CONTOSO_HOME").unwrap();
        cx.update(|_, cx| page.update(cx, |p, cx| p.run_remove("CONTOSO_HOME".into(), cx)));
        cx.run_until_parked();
        assert!(f.env.var(EnvScope::User, "CONTOSO_HOME").is_none());
        cx.update(|_, cx| undo_change(op_core::ChangeId(1), cx));
        cx.run_until_parked();
        assert_eq!(f.env.var(EnvScope::User, "CONTOSO_HOME").unwrap(), old);
    }

    #[test]
    fn path_edits_keep_untouched_text_and_the_type_and_undo() {
        let (mut cx, _) = setup("env-path", None, None);
        let (page, cx) = open(&mut cx);
        let f = fakes();
        let old = f.env.var(EnvScope::User, "Path").unwrap();
        // Move the first entry down one place.
        cx.update(|_, cx| page.update(cx, |p, cx| p.edit_path(|v| move_entry(v, 0, 1), cx)));
        cx.run_until_parked();
        let now = f.env.var(EnvScope::User, "Path").unwrap();
        assert_eq!(now.kind, EnvKind::ExpandSz);
        let (a, b) = (split_path(&old.value), split_path(&now.value));
        assert_eq!(b[0], a[1]);
        assert_eq!(b[1], a[0]);
        assert_eq!(
            b[2..],
            a[2..],
            "everything else is byte-identical, empty entry included"
        );
        assert_eq!(f.env.broadcasts(), 1);
        cx.update(|_, cx| undo_change(op_core::ChangeId(1), cx));
        cx.run_until_parked();
        assert_eq!(f.env.var(EnvScope::User, "Path").unwrap(), old);
    }

    #[test]
    fn adding_and_removing_a_path_folder() {
        let (mut cx, _) = setup("env-path-add", None, None);
        let (page, cx) = open(&mut cx);
        let f = fakes();
        let before = split_path(&f.env.var(EnvScope::User, "Path").unwrap().value).len();
        cx.update(|_, cx| {
            page.update(cx, |p, cx| {
                p.folder
                    .update(cx, |t, cx| t.set_text("C:\\Tools\\New", cx));
                p.add_folder(cx);
            })
        });
        cx.run_until_parked();
        let v = f.env.var(EnvScope::User, "Path").unwrap();
        assert_eq!(split_path(&v.value).len(), before + 1);
        assert!(v.value.ends_with(";C:\\Tools\\New"));
        cx.update(|_, cx| {
            page.update(cx, |p, cx| {
                p.edit_path(
                    |v| {
                        v.remove(0);
                    },
                    cx,
                )
            })
        });
        cx.run_until_parked();
        assert_eq!(
            split_path(&f.env.var(EnvScope::User, "Path").unwrap().value).len(),
            before
        );
    }

    #[test]
    fn invalid_names_toast_and_change_nothing() {
        let (mut cx, _) = setup("env-invalid", None, None);
        let (page, cx) = open(&mut cx);
        cx.update(|_, cx| {
            page.update(cx, |p, cx| {
                p.name.update(cx, |t, cx| t.set_text("A=B", cx));
                p.value.update(cx, |t, cx| t.set_text("x", cx));
                p.save_variable(cx);
            })
        });
        cx.run_until_parked();
        assert_eq!(toasts(cx), 1);
        assert_eq!(journal_len(cx), 0);
        assert!(fakes().env.log().is_empty());
    }

    #[test]
    fn system_variables_are_never_written() {
        let (mut cx, _) = setup("env-system", None, None);
        let (_page, cx) = open(&mut cx);
        cx.run_until_parked();
        assert!(fakes().env.log().is_empty());
        assert_eq!(fakes().env.broadcasts(), 0);
    }

    #[test]
    fn edit_in_windows_opens_the_system_dialog_through_the_launcher() {
        let (mut cx, launcher) = setup("env-open", None, None);
        let (_page, cx) = open(&mut cx);
        cx.update(|_, cx| open_indexed("cmd.EnvironmentVariables", cx));
        cx.run_until_parked();
        assert_eq!(launcher.opened().len(), 1);
    }

    // ================= system (all users) variables, through the helper =================

    use crate::helper::Failure;

    use crate::helper::testing::{
        InProcess, Scripted, history_rows, recorded, redo_newest, undo_newest,
    };
    use crate::state::shown_toasts;
    use op_helper::backend::fake::{FakeSystem, SharedFake, backends};
    use op_proto::env::{REG_EXPAND_SZ, REG_SZ, request_data};
    use op_win::environment::FakeEnvironment;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    /// An invented value that stands for a secret: it must appear nowhere on
    /// screen, in a toast, in History, in the journal or in a log.
    const SECRET: &str = "invented-secret-7c2q9z";

    /// A system value in its standard stored form.
    fn st(name: &str, text: &str, kind: EnvKind) -> StoredValue {
        StoredValue::from_var(&EnvVar::new(name, text, kind))
    }

    fn seed(sys: &SharedFake, name: &str, reg_type: u32, text: &str) {
        sys.lock().unwrap().env.insert(
            name.to_ascii_uppercase(),
            (name.to_string(), reg_type, request_data(text)),
        );
    }

    fn stored(sys: &SharedFake, name: &str) -> Option<(u32, String)> {
        let g = sys.lock().unwrap();
        let (_, t, d) = g.env.get(&name.to_ascii_uppercase())?;
        let units: Vec<u16> = d
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes(*c))
            .collect();
        let end = units.iter().position(|&u| u == 0).unwrap_or(units.len());
        Some((*t, String::from_utf16_lossy(&units[..end])))
    }

    /// The machine as the page's fixture: invented names only.
    fn machine() -> SharedFake {
        let sys: SharedFake = Arc::new(Mutex::new(FakeSystem::default()));
        seed(
            &sys,
            "Path",
            REG_EXPAND_SZ,
            "C:\\Windows\\System32;C:\\Contoso\\bin;C:\\Fabrikam\\tools",
        );
        seed(&sys, "windir", REG_SZ, "C:\\Windows");
        seed(&sys, "CONTOSO_HOME", REG_SZ, "C:\\Contoso");
        seed(&sys, "JAVA_TOOL_OPTIONS", REG_SZ, "-Xmx1g");
        seed(&sys, "PATHEXT", REG_SZ, ".COM;.EXE");
        seed(&sys, "TEMP", REG_EXPAND_SZ, "%SystemRoot%\\TEMP");
        sys
    }

    /// Reads the user side from the page fakes and the system side from the
    /// helper's fake machine, so the page shows what the helper wrote.
    struct OverHelper {
        sys: SharedFake,
        user: FakeEnvironment,
    }

    impl EnvRead for OverHelper {
        fn list(&self, scope: EnvScope) -> Result<Vec<EnvVar>, Error> {
            match scope {
                EnvScope::User => self.user.list(scope),
                EnvScope::Machine => Ok(self
                    .stored(scope)?
                    .iter()
                    .filter_map(StoredValue::to_var)
                    .collect()),
            }
        }

        /// The helper's machine, as the real reader reads it: every string
        /// value, exactly as stored.
        fn stored(&self, scope: EnvScope) -> Result<Vec<StoredValue>, Error> {
            match scope {
                EnvScope::User => self.user.stored(scope),
                EnvScope::Machine => Ok(self
                    .sys
                    .lock()
                    .unwrap()
                    .env
                    .values()
                    .filter(|(_, t, _)| matches!(*t, REG_SZ | REG_EXPAND_SZ))
                    .map(|(name, t, d)| StoredValue {
                        name: name.clone(),
                        reg_type: *t,
                        data: d.clone(),
                    })
                    .collect()),
            }
        }

        fn expand(&self, s: &str) -> String {
            self.user.expand(s)
        }

        fn dir_exists(&self, p: &str) -> bool {
            self.user.dir_exists(p)
        }
    }

    /// Puts an in-process helper (the real handler over fake backends) behind
    /// History and the page. Nothing launches until a change is sent.
    fn with_helper(cx: &mut TestAppContext, sys: &SharedFake) -> InProcess {
        let shared = sys.clone();
        let h = InProcess::with_backends(move || backends(&shared, Default::default()));
        let session = h.session();
        cx.update(|cx| cx.global_mut::<Services>().helper = session);
        h
    }

    fn open_over<'a>(
        cx: &'a mut TestAppContext,
        sys: &SharedFake,
    ) -> (Entity<EnvPage>, &'a mut VisualTestContext) {
        let reader = Arc::new(OverHelper {
            sys: sys.clone(),
            user: fakes().env,
        });
        let (page, vcx) = cx.add_window_view(|w, cx| {
            let mut p = EnvPage::new(None, w, cx);
            p.backend.env_read = reader;
            p.load(cx);
            p
        });
        vcx.run_until_parked();
        (page, vcx)
    }

    fn broadcasts() -> u32 {
        machine_env::fake_broadcast().calls()
    }

    /// Lets the coalescing wait pass, so a scheduled broadcast runs.
    fn tell_programs(cx: &mut VisualTestContext) {
        cx.executor()
            .advance_clock(machine_env::COALESCE + Duration::from_millis(10));
        cx.run_until_parked();
    }

    fn set_machine(cx: &mut VisualTestContext, page: &Entity<EnvPage>, name: &str, value: &str) {
        cx.update(|window, cx| {
            page.update(cx, |p, cx| {
                p.m_name.update(cx, |t, cx| t.set_text(name, cx));
                p.m_value.update(cx, |t, cx| t.set_text(value, cx));
                p.save_machine_variable(window, cx);
            })
        });
        cx.run_until_parked();
    }

    /// What the delete confirmation's button does.
    fn confirm_delete(cx: &mut VisualTestContext, page: &Entity<EnvPage>, name: &str) {
        cx.update(|_, cx| {
            page.update(cx, |p, cx| {
                let v = p.machine_var(name).cloned().unwrap();
                let change = Change::Delete {
                    expect: machine_env::expect_for(p.machine_stored(&v.name)),
                    name: v.name,
                };
                p.send_machine(change, cx);
            })
        });
        cx.run_until_parked();
    }

    fn a11y(cx: &mut VisualTestContext) -> String {
        cx.simulate_accessibility_activation();
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        cx.update(|window, _| window.debug_a11y_tree_json())
            .expect("the window has an accessibility tree")
    }

    /// Everything the owner or a log could see, from the toasts, History,
    /// the journal's own entries and the app's log events.
    fn everything_shown(cx: &mut VisualTestContext) -> Vec<String> {
        let mut all: Vec<String> = cx.update(|_, cx| shown_toasts(cx));
        all.extend(
            history_rows(cx)
                .iter()
                .map(|e| format!("{} {}", e.description, e.detail)),
        );
        all.extend(cx.update(|_, cx| {
            let j = cx.global::<Services>().journal.clone();
            let j = j.lock().unwrap();
            j.list()
                .unwrap()
                .iter()
                .map(|r| format!("{:?}", j.entry(r.id).unwrap()))
                .collect::<Vec<_>>()
        }));
        all.extend(crate::logger::take_captured().iter().map(|e| e.text()));
        all
    }

    #[test]
    fn the_page_policy_is_the_helpers_policy() {
        // A name the page lets through must be accepted by the helper, and one
        // it refuses must be refused by the helper, for Set and for Delete, in
        // any letter case.
        let names = [
            "Path",
            "path",
            "PATHEXT",
            "TEMP",
            "tmp",
            "JAVA_TOOL_OPTIONS",
            "node_options",
            "COR_ENABLE_PROFILING",
            "CoreCLR_X",
            "OXIDEPANEL_ALLOW_ELEVATED_HELPER",
            "ComSpec",
            "windir",
            "PSModulePath",
            "SystemRoot",
            "programfiles(x86)",
            "Processor_Level",
            "USERPROFILE",
            "NUMBER_OF_PROCESSORS",
            "CONTOSO_HOME",
            "FABRIKAM_TOOL",
        ];
        for name in names {
            let var = EnvVar::new(name, "C:\\Contoso", EnvKind::Sz);
            let page_set = !matches!(machine_env::edit_gate(name, None), Gate::Refused(_));
            let page_delete = !matches!(
                machine_env::delete_gate(name, &StoredValue::from_var(&var)),
                Gate::Refused(_)
            );

            let sys: SharedFake = Arc::new(Mutex::new(FakeSystem::default()));
            let h = InProcess::with_backends({
                let sys = sys.clone();
                move || backends(&sys, Default::default())
            });
            let set = Change::Set {
                name: name.into(),
                kind: EnvKind::Sz,
                value: Secret("C:\\Contoso".into()),
                expect: machine_env::expect_for(None),
            };
            let helper_set = machine_env::send(&h.session(), &set).is_ok();
            assert_eq!(page_set, helper_set, "set {name}");

            let sys: SharedFake = Arc::new(Mutex::new(FakeSystem::default()));
            seed(&sys, name, REG_SZ, "C:\\Contoso");
            let h = InProcess::with_backends({
                let sys = sys.clone();
                move || backends(&sys, Default::default())
            });
            let delete = Change::Delete {
                name: name.into(),
                expect: machine_env::expect_for(Some(&StoredValue::from_var(&var))),
            };
            let helper_delete = machine_env::send(&h.session(), &delete).is_ok();
            assert_eq!(page_delete, helper_delete, "delete {name}");
        }
    }

    #[test]
    fn gates_say_what_to_ask_and_what_is_refused() {
        use machine_env::Risk;
        let sz = |n: &str| EnvVar::new(n, "x", EnvKind::Sz);
        // Plain: at once for a change, a confirmation for a delete.
        assert_eq!(machine_env::edit_gate("CONTOSO_HOME", None), Gate::Free);
        assert_eq!(
            machine_env::delete_gate("CONTOSO_HOME", &StoredValue::from_var(&sz("CONTOSO_HOME"))),
            Gate::Confirm(Risk::Delete)
        );
        // The four: an extra confirmation to change, no delete.
        for n in ["Path", "PATHEXT", "temp", "TMP"] {
            assert_eq!(
                machine_env::edit_gate(n, None),
                Gate::Confirm(Risk::Essential),
                "{n}"
            );
            let Gate::Refused(why) = machine_env::delete_gate(n, &StoredValue::from_var(&sz(n)))
            else {
                panic!("{n} must not be deletable");
            };
            assert!(why.contains("can be edited but not deleted"), "{why}");
        }
        // Windows' own names: neither, with the helper's sentence.
        let Gate::Refused(why) = machine_env::edit_gate("windir", None) else {
            panic!("windir");
        };
        assert!(why.starts_with("Windows defines windir"), "{why}");
        assert!(matches!(
            machine_env::delete_gate("SystemRoot", &StoredValue::from_var(&sz("SystemRoot"))),
            Gate::Refused(_)
        ));
        // Code-loading names: no set, a confirmed delete.
        let Gate::Refused(why) = machine_env::edit_gate("NODE_OPTIONS", None) else {
            panic!("NODE_OPTIONS");
        };
        assert!(why.contains("make programs run other code"), "{why}");
        assert_eq!(
            machine_env::delete_gate("NODE_OPTIONS", &StoredValue::from_var(&sz("NODE_OPTIONS"))),
            Gate::Confirm(Risk::Delete)
        );
        // Names the helper cannot take, and values it cannot restore.
        assert!(matches!(
            machine_env::edit_gate("has space", None),
            Gate::Refused(_)
        ));
        assert!(matches!(
            machine_env::edit_gate("café", None),
            Gate::Refused(_)
        ));
        let long = EnvVar::new("CONTOSO_BIG", &"x".repeat(16_384), EnvKind::Sz);
        assert!(matches!(
            machine_env::edit_gate("CONTOSO_BIG", Some(&StoredValue::from_var(&long))),
            Gate::Refused(_)
        ));
        assert!(matches!(
            machine_env::delete_gate("CONTOSO_BIG", &StoredValue::from_var(&long)),
            Gate::Refused(_)
        ));
        // One short line each, and none repeats a value.
        for n in ["windir", "NODE_OPTIONS", "TEMP", "FABRIKAM"] {
            assert!(!machine_env::short_reason(n, n == "TEMP").is_empty());
        }
    }

    #[test]
    fn the_confirmation_names_the_risk_and_never_a_value() {
        use machine_env::{Risk, confirmation};
        let d = confirmation(Risk::Delete, "CONTOSO_HOME");
        assert_eq!(d.title, "Delete CONTOSO_HOME for all users?");
        assert!(d.body.contains("undo this from History"));
        assert_eq!(d.label, "Delete");
        let p = confirmation(Risk::Essential, "Path");
        assert!(p.body.contains("administrators") && p.body.contains("write"));
        assert!(
            confirmation(Risk::Essential, "TEMP")
                .body
                .contains("installers")
        );
        assert!(
            confirmation(Risk::Essential, "PATHEXT")
                .body
                .contains("file types")
        );
    }

    #[test]
    fn a_copy_that_cannot_start_the_helper_is_read_only_and_says_why() {
        // A development build without the owner's opt-in. Said through a
        // scripted helper: since the helper-state merge the tests' default
        // launcher reports itself available and only refuses the launch.
        let (mut cx, _) = setup("env-nohelper", None, None);
        let h = Scripted::new(|_| Err(op_proto::HelperError::Unsupported));
        h.set_unavailable(Some(crate::helper::Unavailable::NotPermitted));
        h.serve_history(&mut cx);
        let (page, cx) = open(&mut cx);
        cx.update(|_, cx| {
            let p = page.read(cx);
            let d = p.data.as_ref().unwrap();
            let HelperState::Unavailable(why) = &d.helper else {
                panic!("the helper cannot start here");
            };
            assert!(why.contains("development build"), "{why}");
            assert!(!p.machine_can_change());
        });
        // No Edit, no Delete, no editor for a system variable.
        let tree = a11y(cx);
        for control in [
            "Edit NUMBER_OF_PROCESSORS_NOTE (all users)",
            "Delete NUMBER_OF_PROCESSORS_NOTE (all users)",
            "Folder to add to the system PATH",
        ] {
            assert!(!tree.contains(control), "{control} is offered");
        }
        assert!(!tree.contains("System variable name"));
        // A change is refused without sending anything or opening a prompt.
        cx.update(|window, cx| {
            page.update(cx, |p, cx| {
                p.m_name.update(cx, |t, cx| t.set_text("FABRIKAM_TOOL", cx));
                p.m_value.update(cx, |t, cx| t.set_text("x", cx));
                p.save_machine_variable(window, cx);
            })
        });
        cx.run_until_parked();
        let toasts = cx.update(|_, cx| shown_toasts(cx));
        assert!(
            toasts
                .last()
                .unwrap()
                .contains("cannot be changed from this copy")
        );
        assert!(h.requests().is_empty(), "nothing was sent");
        assert_eq!(h.launches(), 0, "no prompt");
    }

    #[test]
    fn an_unprotected_folder_is_said_in_the_sessions_own_words() {
        let (mut cx, _) = setup("env-unprotected", None, None);
        let h = Scripted::new(|_| Err(op_proto::HelperError::Unsupported));
        h.set_unavailable(Some(crate::helper::Unavailable::NotProtected));
        h.serve_history(&mut cx);
        let (page, cx) = open(&mut cx);
        cx.update(|_, cx| {
            let d = page.read(cx).data.as_ref().unwrap();
            assert_eq!(
                d.helper,
                HelperState::Unavailable(crate::helper::NOT_PROTECTED.to_string())
            );
        });
        assert!(h.requests().is_empty(), "nothing was sent");
        assert_eq!(h.launches(), 0, "no prompt");
    }

    #[test]
    fn an_installed_copy_never_prompts_on_open() {
        let (mut cx, _) = setup("env-open-ready", None, None);
        let sys = machine();
        let h = with_helper(&mut cx, &sys);
        let (page, cx) = open_over(&mut cx, &sys);
        assert_eq!(h.launches(), 0, "opening the page raised a prompt");
        cx.update(|_, cx| {
            let p = page.read(cx);
            assert_eq!(p.data.as_ref().unwrap().helper, HelperState::Ready);
            assert!(p.machine_can_change());
            // The system side is what the helper holds.
            let d = p.data.as_ref().unwrap();
            assert!(find_var(&d.machine, "CONTOSO_HOME").is_some());
            assert_eq!(d.machine_path.len(), 3);
        });
        let tree = a11y(cx);
        assert!(tree.contains("Edit CONTOSO_HOME (all users)"));
        assert!(tree.contains("Delete CONTOSO_HOME (all users)"));
        // Windows' names and the four are marked, not offered a delete.
        assert!(!tree.contains("Edit windir (all users)"));
        assert!(!tree.contains("Delete windir (all users)"));
        assert!(!tree.contains("Edit JAVA_TOOL_OPTIONS (all users)"));
        assert!(tree.contains("Delete JAVA_TOOL_OPTIONS (all users)"));
        assert!(tree.contains("Edit TEMP (all users)"));
        assert!(!tree.contains("Delete TEMP (all users)"));
        assert_eq!(h.launches(), 0, "rendering raised a prompt");
        assert_eq!(broadcasts(), 0);
    }

    #[test]
    fn a_new_system_variable_goes_through_the_helper_and_is_undoable() {
        let (mut cx, _) = setup("env-m-add", None, None);
        let sys = machine();
        let h = with_helper(&mut cx, &sys);
        let (page, cx) = open_over(&mut cx, &sys);
        set_machine(cx, &page, "FABRIKAM_HOME", "%CONTOSO_HOME%\\f");
        assert_eq!(h.launches(), 1, "one prompt, at the first change");
        assert_eq!(
            stored(&sys, "FABRIKAM_HOME"),
            Some((REG_EXPAND_SZ, "%CONTOSO_HOME%\\f".to_string())),
            "a %VAR% value is stored expandable"
        );
        // Your own variables were not touched.
        assert!(fakes().env.log().is_empty());
        let r = recorded(cx);
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].description, "Added FABRIKAM_HOME for all users");
        assert!(r[0].undoable);
        assert_eq!(r[0].ids.len(), 1, "the entry keeps the helper's id");
        // The page shows it and the editor is clear.
        cx.update(|_, cx| {
            let p = page.read(cx);
            assert!(p.machine_var("fabrikam_home").is_some());
            assert!(p.m_name.read(cx).text().is_empty());
            assert!(p.machine_busy.is_none());
        });
        // Programs are told once, by this process, after the helper confirmed.
        assert_eq!(broadcasts(), 0, "not on the UI thread's heels");
        tell_programs(cx);
        assert_eq!(broadcasts(), 1);
        // Undo goes to the helper's journal; programs are told again.
        undo_newest(cx);
        assert_eq!(stored(&sys, "FABRIKAM_HOME"), None);
        cx.update(|_, cx| assert!(page.read(cx).machine_var("FABRIKAM_HOME").is_none()));
        tell_programs(cx);
        assert_eq!(broadcasts(), 2);
        redo_newest(cx);
        assert_eq!(
            stored(&sys, "FABRIKAM_HOME").map(|s| s.1),
            Some("%CONTOSO_HOME%\\f".to_string())
        );
        tell_programs(cx);
        assert_eq!(broadcasts(), 3);
        assert_eq!(h.launches(), 1, "undo and redo reuse the session");
    }

    #[test]
    fn an_undo_from_history_tells_programs_with_the_page_closed() {
        let (mut cx, _) = setup("env-m-undo-closed", None, None);
        let sys = machine();
        let _h = with_helper(&mut cx, &sys);
        let (page, cx) = open_over(&mut cx, &sys);
        set_machine(cx, &page, "FABRIKAM_HOME", "f");
        tell_programs(cx);
        assert_eq!(broadcasts(), 1);
        // The page goes away: only the app is left to tell programs.
        cx.update(|window, _| window.remove_window());
        drop(page);
        cx.run_until_parked();
        undo_newest(cx);
        assert_eq!(stored(&sys, "FABRIKAM_HOME"), None);
        tell_programs(cx);
        assert_eq!(broadcasts(), 2, "told without the page");
        redo_newest(cx);
        tell_programs(cx);
        assert_eq!(broadcasts(), 3);
    }

    #[test]
    fn a_failed_undo_that_reached_the_helper_still_tells_programs() {
        let (mut cx, _) = setup("env-m-undo-failed", None, None);
        let sys = machine();
        let _h = with_helper(&mut cx, &sys);
        let (page, cx) = open_over(&mut cx, &sys);
        set_machine(cx, &page, "FABRIKAM_HOME", "f");
        tell_programs(cx);
        assert_eq!(broadcasts(), 1);
        cx.update(|window, _| window.remove_window());
        drop(page);
        cx.run_until_parked();
        // Something else changes the value: the undo is refused. A request
        // went out, so the app cannot rule out that the value moved, and
        // tells programs (once more than needed is harmless).
        seed(&sys, "FABRIKAM_HOME", REG_SZ, "E:\\Elsewhere");
        undo_newest(cx);
        assert_eq!(
            stored(&sys, "FABRIKAM_HOME").map(|s| s.1),
            Some("E:\\Elsewhere".to_string()),
            "the newer value stays"
        );
        tell_programs(cx);
        assert_eq!(broadcasts(), 2);
    }

    #[test]
    fn changing_a_system_variable_keeps_its_stored_name_and_type() {
        let (mut cx, _) = setup("env-m-edit", None, None);
        let sys = machine();
        let _h = with_helper(&mut cx, &sys);
        let (page, cx) = open_over(&mut cx, &sys);
        // Typed in another letter case: the stored spelling and type stay.
        set_machine(cx, &page, "contoso_home", "D:\\Contoso");
        assert_eq!(
            stored(&sys, "CONTOSO_HOME"),
            Some((REG_SZ, "D:\\Contoso".to_string()))
        );
        assert_eq!(
            sys.lock().unwrap().env["CONTOSO_HOME"].0,
            "CONTOSO_HOME",
            "the stored spelling"
        );
        assert_eq!(
            recorded(cx)[0].description,
            "Changed CONTOSO_HOME for all users"
        );
        undo_newest(cx);
        assert_eq!(
            stored(&sys, "CONTOSO_HOME"),
            Some((REG_SZ, "C:\\Contoso".to_string()))
        );
    }

    #[test]
    fn deleting_asks_first_and_a_cancelled_delete_sends_nothing() {
        let (mut cx, _) = setup("env-m-delete", None, None);
        let sys = machine();
        let h = with_helper(&mut cx, &sys);
        let (page, cx) = open_over(&mut cx, &sys);
        // The Delete button only asks (the dialog is the shell's; with no
        // confirmation nothing moves).
        cx.update(|window, cx| {
            page.update(cx, |p, cx| {
                p.delete_machine_variable("CONTOSO_HOME", window, cx)
            })
        });
        cx.run_until_parked();
        assert_eq!(h.launches(), 0, "a cancelled delete raised a prompt");
        assert!(stored(&sys, "CONTOSO_HOME").is_some());
        assert!(h.journal.records().is_empty());
        assert!(recorded(cx).is_empty());
        // Confirmed.
        confirm_delete(cx, &page, "CONTOSO_HOME");
        assert_eq!(stored(&sys, "CONTOSO_HOME"), None);
        assert_eq!(
            recorded(cx)[0].description,
            "Deleted CONTOSO_HOME for all users"
        );
        // Undone, byte for byte.
        undo_newest(cx);
        assert_eq!(
            stored(&sys, "CONTOSO_HOME"),
            Some((REG_SZ, "C:\\Contoso".to_string()))
        );
    }

    #[test]
    fn changing_the_system_path_asks_first_and_is_sent_as_one_value() {
        let (mut cx, _) = setup("env-m-path", None, None);
        let sys = machine();
        let h = with_helper(&mut cx, &sys);
        let (page, cx) = open_over(&mut cx, &sys);
        let old = stored(&sys, "Path").unwrap();
        // A list edit only asks: nothing is sent until it is confirmed.
        cx.update(|window, cx| {
            page.update(cx, |p, cx| {
                p.edit_machine_path(|v| move_entry(v, 0, 1), window, cx)
            })
        });
        cx.run_until_parked();
        assert_eq!(h.launches(), 0);
        assert_eq!(stored(&sys, "Path").unwrap(), old);
        // Confirmed: one request carrying the whole value.
        cx.update(|_, cx| {
            page.update(cx, |p, cx| {
                let (name, kind, mut entries) = p.machine_path().unwrap();
                move_entry(&mut entries, 0, 1);
                let change = Change::Set {
                    expect: machine_env::expect_for(p.machine_stored(&name)),
                    name,
                    kind,
                    value: Secret(join_path(&entries)),
                };
                p.send_machine(change, cx);
            })
        });
        cx.run_until_parked();
        let (t, now) = stored(&sys, "Path").unwrap();
        assert_eq!(t, REG_EXPAND_SZ, "the type is kept");
        let (a, b) = (split_path(&old.1), split_path(&now));
        assert_eq!((&b[0], &b[1]), (&a[1], &a[0]));
        assert_eq!(b[2..], a[2..]);
        assert_eq!(h.journal.records().len(), 1, "one request, one record");
        undo_newest(cx);
        assert_eq!(stored(&sys, "Path").unwrap(), old);
        // The list editor is offered for the system PATH.
        let tree = a11y(cx);
        assert!(tree.contains("Add folder"));
    }

    #[test]
    fn names_the_helper_refuses_are_said_before_anything_is_sent() {
        let (mut cx, _) = setup("env-m-refused", None, None);
        let sys = machine();
        let h = with_helper(&mut cx, &sys);
        let (page, cx) = open_over(&mut cx, &sys);
        let last = |cx: &mut VisualTestContext| {
            cx.update(|_, cx| shown_toasts(cx).last().cloned().unwrap_or_default())
        };
        // A Windows name.
        set_machine(cx, &page, "windir", "D:\\Windows");
        assert!(
            last(cx).starts_with("Windows defines windir"),
            "{}",
            last(cx)
        );
        // The name stays in the editor so it can be fixed.
        cx.update(|_, cx| assert_eq!(page.read(cx).m_name.read(cx).text(), "windir"));
        // A name that loads code.
        set_machine(cx, &page, "NODE_OPTIONS", "--inspect");
        assert!(
            last(cx).contains("make programs run other code"),
            "{}",
            last(cx)
        );
        // A delete the helper would refuse.
        cx.update(|window, cx| {
            page.update(cx, |p, cx| p.delete_machine_variable("TEMP", window, cx))
        });
        assert!(
            last(cx).contains("can be edited but not deleted"),
            "{}",
            last(cx)
        );
        // A value it would refuse (a character a PATH cannot hold).
        cx.update(|window, cx| {
            page.update(cx, |p, cx| {
                p.edit_machine_path(|v| v.push("C:\\a<b".into()), window, cx)
            })
        });
        assert!(last(cx).starts_with("Path:"), "{}", last(cx));
        assert!(!last(cx).contains("C:\\a<b"), "the value is in the message");
        // None of these touched the helper.
        assert_eq!(h.launches(), 0);
        assert!(h.journal.records().is_empty());
        assert!(recorded(cx).is_empty());
    }

    #[test]
    fn a_declined_prompt_changes_nothing_and_records_nothing() {
        let (mut cx, _) = setup("env-m-declined", None, None);
        let sys = machine();
        let h = with_helper(&mut cx, &sys);
        h.set(|o| o.decline = true);
        let (page, cx) = open_over(&mut cx, &sys);
        set_machine(cx, &page, "FABRIKAM_HOME", "C:\\f");
        assert_eq!(h.launches(), 1);
        assert_eq!(stored(&sys, "FABRIKAM_HOME"), None);
        assert!(recorded(cx).is_empty());
        let t = cx.update(|_, cx| shown_toasts(cx).last().cloned().unwrap());
        assert!(t.contains("declined"), "{t}");
        assert_eq!(broadcasts(), 0);
        cx.update(|_, cx| assert!(page.read(cx).machine_busy.is_none()));
    }

    #[test]
    fn a_value_changed_meanwhile_is_explained_and_not_retried() {
        let (mut cx, _) = setup("env-m-conflict", None, None);
        let sys = machine();
        let h = with_helper(&mut cx, &sys);
        let (page, cx) = open_over(&mut cx, &sys);
        // Something else changes it after the page read it.
        seed(&sys, "CONTOSO_HOME", REG_SZ, "E:\\Elsewhere");
        set_machine(cx, &page, "CONTOSO_HOME", "D:\\Mine");
        let t = cx.update(|_, cx| shown_toasts(cx).last().cloned().unwrap());
        assert!(
            t.contains("CONTOSO_HOME was changed by something else"),
            "{t}"
        );
        assert_eq!(
            stored(&sys, "CONTOSO_HOME").map(|s| s.1),
            Some("E:\\Elsewhere".to_string()),
            "the newer value stays"
        );
        assert!(
            h.journal.records().is_empty(),
            "nothing was retried or written"
        );
        assert_eq!(h.launches(), 1);
        assert!(recorded(cx).is_empty());
        // The page now shows what is set.
        cx.update(|_, cx| {
            let v = page.read(cx).machine_var("CONTOSO_HOME").cloned().unwrap();
            assert_eq!(v.value, "E:\\Elsewhere");
        });
    }

    #[test]
    fn an_unusable_history_is_not_stated_as_a_cause() {
        let (mut cx, _) = setup("env-m-journal", None, None);
        let sys = machine();
        let h = with_helper(&mut cx, &sys);
        sys.lock().unwrap().payload_readable_by_others = true;
        let (page, cx) = open_over(&mut cx, &sys);
        set_machine(cx, &page, "FABRIKAM_HOME", "C:\\f");
        let t = cx.update(|_, cx| shown_toasts(cx).last().cloned().unwrap());
        assert_eq!(t, machine_env::HISTORY_UNUSABLE);
        assert!(t.contains("may be readable") && t.contains("may be damaged"));
        assert!(t.contains("nothing was changed"));
        assert_eq!(stored(&sys, "FABRIKAM_HOME"), None);
        assert!(h.journal.records().is_empty());
        assert!(recorded(cx).is_empty());
    }

    #[test]
    fn a_helper_that_does_not_confirm_is_recorded_not_hidden() {
        // Sent, not confirmed (an unknown record): History lists it by the
        // helper's record, and running programs are told in case it landed.
        let (mut cx, _) = setup("env-m-unconfirmed", None, None);
        let h = Scripted::new(|_| Err(crate::helper::testing::os(op_proto::os_code::UNCONFIRMED)));
        h.serve_history(&mut cx);
        let (page, cx) = open(&mut cx);
        // The Scripted helper can start (no `unavailable`), so the section is on.
        cx.update(|_, cx| assert!(page.read(cx).machine_can_change()));
        set_machine(cx, &page, "FABRIKAM_HOME", "C:\\f");
        let r = recorded(cx);
        assert_eq!(r.len(), 1, "{r:?}");
        assert!(
            r[0].description
                .starts_with("Added FABRIKAM_HOME for all users (")
        );
        assert_eq!(r[0].ids, [crate::helper::testing::RECORD]);
        tell_programs(cx);
        assert_eq!(broadcasts(), 1);
    }

    #[test]
    fn replies_within_the_wait_share_one_broadcast_and_a_failed_one_does_not_fail_the_change() {
        let (mut cx, _) = setup("env-m-coalesce", None, None);
        let sys = machine();
        let _h = with_helper(&mut cx, &sys);
        let (page, cx) = open_over(&mut cx, &sys);
        set_machine(cx, &page, "FABRIKAM_A", "1");
        set_machine(cx, &page, "FABRIKAM_B", "2");
        assert_eq!(broadcasts(), 0);
        tell_programs(cx);
        assert_eq!(broadcasts(), 1, "two replies, one broadcast");
        // A broadcast that fails: the change stands, the toast says what holds.
        machine_env::fake_broadcast().set_fail(true);
        set_machine(cx, &page, "FABRIKAM_C", "3");
        tell_programs(cx);
        assert_eq!(broadcasts(), 2);
        let t = cx.update(|_, cx| shown_toasts(cx).last().cloned().unwrap());
        assert_eq!(t, machine_env::NOT_TOLD);
        assert!(stored(&sys, "FABRIKAM_C").is_some());
        assert_eq!(recorded(cx).len(), 3);
    }

    #[test]
    fn user_variables_never_go_to_the_helper() {
        let (mut cx, _) = setup("env-m-user", None, None);
        let sys = machine();
        let h = with_helper(&mut cx, &sys);
        let (page, cx) = open_over(&mut cx, &sys);
        cx.update(|_, cx| {
            page.update(cx, |p, cx| {
                p.name.update(cx, |t, cx| t.set_text("FABRIKAM_USER", cx));
                p.value.update(cx, |t, cx| t.set_text("u", cx));
                p.save_variable(cx);
            })
        });
        cx.run_until_parked();
        assert!(fakes().env.var(EnvScope::User, "FABRIKAM_USER").is_some());
        assert_eq!(h.launches(), 0);
        assert!(stored(&sys, "FABRIKAM_USER").is_none());
        // The page's own applier undoes it; the helper is not involved.
        assert!(recorded(cx)[0].ids.is_empty());
    }

    #[test]
    fn a_system_secret_is_masked_and_never_leaves_the_pipe() {
        let (mut cx, _) = setup("env-m-secret", None, None);
        let sys = machine();
        let h = with_helper(&mut cx, &sys);
        let (page, cx) = open_over(&mut cx, &sys);
        let second = format!("{SECRET}-two");

        // Add, change, a change that conflicts, delete, undo, redo.
        set_machine(cx, &page, "CONTOSO_API_TOKEN", SECRET);
        set_machine(cx, &page, "CONTOSO_API_TOKEN", &second);
        seed(&sys, "CONTOSO_API_TOKEN", REG_SZ, "another-invented-value");
        cx.update(|_, cx| page.update(cx, |p, cx| p.load(cx)));
        cx.run_until_parked();
        // Stale on purpose: the page re-read, so make it stale again.
        seed(
            &sys,
            "CONTOSO_API_TOKEN",
            REG_SZ,
            "yet-another-invented-value",
        );
        set_machine(cx, &page, "CONTOSO_API_TOKEN", SECRET);
        cx.update(|_, cx| page.update(cx, |p, cx| p.load(cx)));
        cx.run_until_parked();
        confirm_delete(cx, &page, "CONTOSO_API_TOKEN");
        undo_newest(cx);
        redo_newest(cx);
        tell_programs(cx);
        // The history refused to be used: another refusal path.
        sys.lock().unwrap().payload_readable_by_others = true;
        set_machine(cx, &page, "CONTOSO_API_TOKEN", SECRET);
        // A declined prompt: another one.
        sys.lock().unwrap().payload_readable_by_others = false;
        // (A fresh session that declines.)
        let declining = InProcess::with_backends({
            let sys = sys.clone();
            move || backends(&sys, Default::default())
        });
        declining.set(|o| o.decline = true);
        let session = declining.session();
        cx.update(|_, cx| cx.global_mut::<Services>().helper = session);
        set_machine(cx, &page, "CONTOSO_API_TOKEN", SECRET);
        assert!(h.launches() >= 1);

        // Nothing shown, journalled or logged holds a value.
        let shown = everything_shown(cx);
        assert!(shown.len() >= 6, "{shown:?}");
        for text in &shown {
            assert!(
                !text.contains("invented-secret") && !text.contains("invented-value"),
                "a value leaked: {text}"
            );
        }
        assert!(shown.iter().any(|t| t.contains("CONTOSO_API_TOKEN")));
        // Debug output of a change, of the secret and of a failure.
        let change = Change::Set {
            name: "CONTOSO_API_TOKEN".into(),
            kind: EnvKind::Sz,
            value: Secret(SECRET.into()),
            expect: machine_env::expect_for(None),
        };
        assert!(!format!("{change:?}").contains(SECRET));
        assert!(!format!("{:?}", change.request()).contains(SECRET));

        // The masked row, and the accessibility tree a screen reader reads.
        seed(&sys, "CONTOSO_API_TOKEN", REG_SZ, SECRET);
        cx.update(|_, cx| page.update(cx, |p, cx| p.load(cx)));
        cx.run_until_parked();
        let tree = a11y(cx);
        assert!(tree.contains("Show the value of CONTOSO_API_TOKEN"));
        assert!(!tree.contains(SECRET), "a masked value is in the tree");
        cx.update(|_, cx| {
            let p = page.read(cx);
            let v = p.machine_var("CONTOSO_API_TOKEN").cloned().unwrap();
            assert_eq!(p.row_text(&v, EnvScope::Machine), MASK);
        });
        // Show reveals only that row, and only until the page is left.
        cx.update(|_, cx| {
            page.update(cx, |p, cx| {
                p.toggle_reveal(EnvScope::Machine, "contoso_api_token", cx)
            })
        });
        cx.update(|_, cx| {
            let p = page.read(cx);
            let v = p.machine_var("CONTOSO_API_TOKEN").cloned().unwrap();
            assert_eq!(p.row_text(&v, EnvScope::Machine), SECRET);
        });
    }

    #[test]
    fn the_journal_entry_holds_digests_not_values() {
        let (mut cx, _) = setup("env-m-digest", None, None);
        let sys = machine();
        let _h = with_helper(&mut cx, &sys);
        let (page, cx) = open_over(&mut cx, &sys);
        set_machine(cx, &page, "CONTOSO_HOME", SECRET);
        let dump = cx.update(|_, cx| {
            let j = cx.global::<Services>().journal.clone();
            let j = j.lock().unwrap();
            let e = j.entry(op_core::ChangeId(1)).unwrap();
            format!("{:?}", e.ops)
        });
        assert!(!dump.contains(SECRET), "{dump}");
        assert!(dump.contains("machine:CONTOSO_HOME"), "{dump}");
        assert!(
            dump.contains("plain:"),
            "the helper's keyed digest is named: {dump}"
        );
    }

    #[test]
    fn expectations_and_wording() {
        use op_proto::env::EnvExpect;
        assert_eq!(machine_env::expect_for(None), EnvExpect::Absent);
        let a = EnvVar::new("X", "1", EnvKind::Sz);
        let b = EnvVar::new("X", "2", EnvKind::Sz);
        let c = EnvVar::new("X", "1", EnvKind::ExpandSz);
        let (ea, eb, ec) = (
            machine_env::expect_for(Some(&StoredValue::from_var(&a))),
            machine_env::expect_for(Some(&StoredValue::from_var(&b))),
            machine_env::expect_for(Some(&StoredValue::from_var(&c))),
        );
        assert_ne!(ea, eb);
        assert_ne!(ea, ec, "the type is part of what was read");
        assert_eq!(
            ea,
            machine_env::expect_for(Some(&StoredValue::from_var(&a)))
        );
        // The wording: names and verbs only.
        let set = Change::Set {
            name: "X".into(),
            kind: EnvKind::Sz,
            value: Secret(SECRET.into()),
            expect: ea,
        };
        assert_eq!(set.description(false), "Added X for all users");
        assert_eq!(set.description(true), "Changed X for all users");
        assert_eq!(
            Change::Delete {
                name: "X".into(),
                expect: eb
            }
            .description(true),
            "Deleted X for all users"
        );
        assert!(
            machine_env::failure_text(&Failure::Declined, "X").is_none(),
            "other answers keep the generic sentence"
        );
    }

    // ================= review follow-ups =================

    use gpui::Focusable;

    fn put_raw(sys: &SharedFake, name: &str, reg_type: u32, data: Vec<u8>) {
        sys.lock().unwrap().env.insert(
            name.to_ascii_uppercase(),
            (name.to_string(), reg_type, data),
        );
    }

    fn utf16(text: &str, terminator: bool) -> Vec<u8> {
        text.encode_utf16()
            .chain(terminator.then_some(0))
            .flat_map(u16::to_le_bytes)
            .collect()
    }

    fn last_toast(cx: &mut VisualTestContext) -> String {
        cx.update(|_, cx| shown_toasts(cx).last().cloned().unwrap_or_default())
    }

    #[test]
    fn save_guards_what_edit_showed_not_what_a_later_read_found() {
        let (mut cx, _) = setup("env-m-edit-guard", None, None);
        let sys = machine();
        let _h = with_helper(&mut cx, &sys);
        let (page, cx) = open_over(&mut cx, &sys);
        // The owner presses Edit and sees C:\Contoso.
        cx.update(|_, cx| page.update(cx, |p, cx| p.edit_machine_variable("CONTOSO_HOME", cx)));
        // Something outside changes it, and the page reads again (any undo
        // or unrelated change does that): it now holds the outside value.
        seed(&sys, "CONTOSO_HOME", REG_SZ, "F:\\Again");
        cx.update(|_, cx| page.update(cx, |p, cx| p.load(cx)));
        cx.run_until_parked();
        cx.update(|window, cx| {
            page.update(cx, |p, cx| {
                assert_eq!(p.machine_var("CONTOSO_HOME").unwrap().value, "F:\\Again");
                p.m_value.update(cx, |t, cx| t.set_text("D:\\Mine", cx));
                p.save_machine_variable(window, cx);
            })
        });
        cx.run_until_parked();
        assert!(
            last_toast(cx).contains("CONTOSO_HOME was changed by something else"),
            "{}",
            last_toast(cx)
        );
        assert_eq!(
            stored(&sys, "CONTOSO_HOME").map(|s| s.1),
            Some("F:\\Again".to_string()),
            "the outside change was not overwritten"
        );
    }

    #[test]
    fn another_system_change_between_edit_and_save_keeps_the_guard() {
        let (mut cx, _) = setup("env-m-edit-guard-2", None, None);
        let sys = machine();
        let _h = with_helper(&mut cx, &sys);
        let (page, cx) = open_over(&mut cx, &sys);
        cx.update(|_, cx| page.update(cx, |p, cx| p.edit_machine_variable("CONTOSO_HOME", cx)));
        // The owner changes something else (a PATH move, a new variable)
        // before saving.
        cx.update(|_, cx| {
            page.update(cx, |p, cx| {
                let change = Change::Set {
                    name: "FABRIKAM_OTHER".into(),
                    kind: EnvKind::Sz,
                    value: Secret("D:\\Other".into()),
                    expect: machine_env::expect_for(None),
                };
                p.send_machine(change, cx);
            })
        });
        cx.run_until_parked();
        assert_eq!(
            stored(&sys, "FABRIKAM_OTHER").map(|s| s.1),
            Some("D:\\Other".to_string()),
            "{}",
            last_toast(cx)
        );
        // Then something outside changes the variable being edited.
        seed(&sys, "CONTOSO_HOME", REG_SZ, "F:\\Again");
        cx.update(|_, cx| page.update(cx, |p, cx| p.load(cx)));
        cx.run_until_parked();
        cx.update(|window, cx| {
            page.update(cx, |p, cx| {
                p.m_value.update(cx, |t, cx| t.set_text("D:\\Mine", cx));
                p.save_machine_variable(window, cx);
            })
        });
        cx.run_until_parked();
        assert!(
            last_toast(cx).contains("CONTOSO_HOME was changed by something else"),
            "{}",
            last_toast(cx)
        );
        assert_eq!(
            stored(&sys, "CONTOSO_HOME").map(|s| s.1),
            Some("F:\\Again".to_string())
        );
        // Changing the edited variable itself does clear the guard.
        cx.update(|_, cx| page.update(cx, |p, cx| p.edit_machine_variable("CONTOSO_HOME", cx)));
        set_machine(cx, &page, "CONTOSO_HOME", "G:\\Final");
        cx.update(|_, cx| assert!(page.read(cx).m_expect.is_none()));
    }

    #[test]
    fn a_value_stored_without_a_terminator_is_edited_and_deleted_without_a_false_conflict() {
        let (mut cx, _) = setup("env-m-raw", None, None);
        let sys = machine();
        let h = with_helper(&mut cx, &sys);
        put_raw(&sys, "CONTOSO_RAW", REG_SZ, utf16("raw", false));
        put_raw(&sys, "CONTOSO_RAW2", REG_SZ, utf16("raw2", false));
        let (page, cx) = open_over(&mut cx, &sys);
        cx.update(|_, cx| {
            let p = page.read(cx);
            assert_eq!(p.machine_var("CONTOSO_RAW").unwrap().value, "raw");
            // The guard is over the bytes as stored, not the standard form.
            let stored = p.machine_stored("CONTOSO_RAW").unwrap();
            assert_eq!(stored.data, utf16("raw", false));
            assert_ne!(
                machine_env::expect_for(Some(stored)),
                machine_env::expect_for(Some(&st("CONTOSO_RAW", "raw", EnvKind::Sz)))
            );
        });
        // A change goes through.
        set_machine(cx, &page, "CONTOSO_RAW", "changed");
        assert_eq!(
            stored(&sys, "CONTOSO_RAW"),
            Some((REG_SZ, "changed".to_string())),
            "{}",
            last_toast(cx)
        );
        // So does a delete.
        confirm_delete(cx, &page, "CONTOSO_RAW2");
        assert_eq!(stored(&sys, "CONTOSO_RAW2"), None, "{}", last_toast(cx));
        assert_eq!(h.journal.records().len(), 2);
        // Undo restores the exact bytes.
        undo_newest(cx);
        assert_eq!(
            sys.lock().unwrap().env["CONTOSO_RAW2"].2,
            utf16("raw2", false)
        );
    }

    #[test]
    fn a_stored_value_the_helper_could_not_restore_is_read_only() {
        let (mut cx, _) = setup("env-m-notedit", None, None);
        let sys = machine();
        let h = with_helper(&mut cx, &sys);
        let mut odd = utf16("ab", true);
        odd.push(0x41);
        put_raw(&sys, "CONTOSO_ODD", REG_SZ, odd);
        let mut nul = utf16("ab", true);
        nul.extend(utf16("cd", true));
        put_raw(&sys, "CONTOSO_NUL", REG_EXPAND_SZ, nul);
        let (page, cx) = open_over(&mut cx, &sys);
        let tree = a11y(cx);
        for name in ["CONTOSO_ODD", "CONTOSO_NUL"] {
            assert!(
                !tree.contains(&format!("Edit {name} (all users)")),
                "{name} can be edited"
            );
            assert!(
                !tree.contains(&format!("Delete {name} (all users)")),
                "{name} can be deleted"
            );
        }
        assert!(tree.contains("Edit CONTOSO_HOME (all users)"));
        // A change that reaches the page anyway is refused before sending.
        set_machine(cx, &page, "CONTOSO_ODD", "x");
        assert_eq!(
            last_toast(cx),
            format!("{} Nothing was changed.", op_proto::env::ENV_NOT_EDITABLE)
        );
        assert_eq!(h.launches(), 0);
    }

    #[test]
    fn a_paste_loses_its_trailing_line_break_and_is_never_cut_in_silence() {
        let (mut cx, _) = setup("env-m-paste", None, None);
        let sys = machine();
        let _h = with_helper(&mut cx, &sys);
        let (page, cx) = open_over(&mut cx, &sys);
        let paste = |cx: &mut VisualTestContext, text: String| {
            cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
            cx.update(|window, cx| {
                let h = page.read(cx).m_value.read(cx).focus_handle(cx);
                window.focus(&h, cx);
            });
            cx.simulate_keystrokes("ctrl-v");
            cx.run_until_parked();
            cx.update(|_, cx| page.read(cx).m_value.read(cx).text().to_string())
        };
        // A copied line ends in a line break: no trailing space is saved.
        assert_eq!(paste(cx, "C:\\Fabrikam\r\n".into()), "C:\\Fabrikam");
        cx.update(|_, cx| {
            page.update(cx, |p, cx| {
                p.m_name.update(cx, |t, cx| t.set_text("FABRIKAM_HOME", cx));
            })
        });
        cx.update(|window, cx| page.update(cx, |p, cx| p.save_machine_variable(window, cx)));
        cx.run_until_parked();
        assert_eq!(
            stored(&sys, "FABRIKAM_HOME"),
            Some((REG_SZ, "C:\\Fabrikam".to_string()))
        );
        // About 6,000 CJK characters are 6,000 UTF-16 units: well inside the
        // registry's limit, and not cut.
        let cjk: String = "漢".repeat(6_000);
        cx.update(|_, cx| {
            page.update(cx, |p, cx| p.m_value.update(cx, |t, cx| t.set_text("", cx)))
        });
        assert_eq!(paste(cx, cjk.clone()).chars().count(), 6_000);
        cx.update(|_, cx| {
            page.update(cx, |p, cx| {
                p.m_name.update(cx, |t, cx| t.set_text("FABRIKAM_CJK", cx));
            })
        });
        cx.update(|window, cx| page.update(cx, |p, cx| p.save_machine_variable(window, cx)));
        cx.run_until_parked();
        assert_eq!(stored(&sys, "FABRIKAM_CJK"), Some((REG_SZ, cjk)));
        // 20,000 characters are over the limit: kept whole in the field and
        // refused by rule name, not cut and saved.
        cx.update(|_, cx| {
            page.update(cx, |p, cx| p.m_value.update(cx, |t, cx| t.set_text("", cx)))
        });
        assert_eq!(paste(cx, "a".repeat(20_000)).len(), 20_000);
        cx.update(|_, cx| {
            page.update(cx, |p, cx| {
                p.m_name.update(cx, |t, cx| t.set_text("FABRIKAM_BIG", cx));
            })
        });
        cx.update(|window, cx| page.update(cx, |p, cx| p.save_machine_variable(window, cx)));
        cx.run_until_parked();
        assert_eq!(stored(&sys, "FABRIKAM_BIG"), None);
        let t = last_toast(cx);
        assert!(t.starts_with("FABRIKAM_BIG: the value"), "{t}");
        assert!(!t.contains("aaaa"));
        // A very long CJK paste is over the unit limit too: whatever the
        // field keeps of it, it is not an acceptable length, so the rule
        // refuses it (a cut to exactly the limit would have been saved).
        cx.update(|_, cx| {
            page.update(cx, |p, cx| p.m_value.update(cx, |t, cx| t.set_text("", cx)))
        });
        paste(cx, "漢".repeat(17_000));
        cx.update(|_, cx| {
            page.update(cx, |p, cx| {
                p.m_name
                    .update(cx, |t, cx| t.set_text("FABRIKAM_CJK_BIG", cx));
            })
        });
        cx.update(|window, cx| page.update(cx, |p, cx| p.save_machine_variable(window, cx)));
        cx.run_until_parked();
        assert_eq!(stored(&sys, "FABRIKAM_CJK_BIG"), None);
        assert!(
            last_toast(cx).starts_with("FABRIKAM_CJK_BIG: the value"),
            "{}",
            last_toast(cx)
        );
    }

    #[test]
    fn a_value_with_credentials_in_a_url_is_masked_whatever_the_name() {
        assert!(carries_credentials(
            "http://alice:invented-pw-9x@proxy.contoso.test:8080"
        ));
        assert!(carries_credentials(
            "postgres://user:invented@db.contoso.test/app"
        ));
        assert!(carries_credentials(
            "https://invented-token@host.contoso.test"
        ));
        assert!(carries_credentials("a=1;http://u:p@h;b=2"));
        assert!(!carries_credentials("https://example.test/path"));
        assert!(!carries_credentials("https://example.test/a@b"));
        assert!(!carries_credentials("https://example.test?mail=a@b"));
        assert!(!carries_credentials("C:\\Tools;C:\\Other"));
        assert!(!carries_credentials("user@example.test"));
        // A name nothing secret about it, a URL with a password.
        let url = EnvVar::new(
            "CONTOSO_PROXY",
            "http://alice:invented-pw-9x@proxy.contoso.test:8080",
            EnvKind::Sz,
        );
        assert!(!looks_secret(&url.name));
        assert!(is_secret(&url));
        assert_eq!(shown_value(&url, false), MASK);
        assert_eq!(shown_value(&url, true), url.value);
        assert_eq!(
            shown_value(
                &EnvVar::new("CONTOSO_SITE", "https://example.test/p", EnvKind::Sz),
                false
            ),
            "https://example.test/p"
        );
    }

    #[test]
    fn a_url_secret_never_reaches_the_screen_or_a_message() {
        let (mut cx, _) = setup("env-m-url", None, None);
        let sys = machine();
        let _h = with_helper(&mut cx, &sys);
        let url = "http://alice:invented-pw-9x@proxy.contoso.test:8080";
        seed(&sys, "CONTOSO_PROXY", REG_SZ, url);
        let (page, cx) = open_over(&mut cx, &sys);
        let tree = a11y(cx);
        assert!(
            !tree.contains("invented-pw-9x"),
            "a masked value is in the tree"
        );
        assert!(tree.contains("Show the value of CONTOSO_PROXY"));
        cx.update(|_, cx| {
            let p = page.read(cx);
            let v = p.machine_var("CONTOSO_PROXY").cloned().unwrap();
            assert_eq!(p.row_text(&v, EnvScope::Machine), MASK);
        });
        // Change it, undo it, delete it: nothing shown carries the value.
        set_machine(
            cx,
            &page,
            "CONTOSO_PROXY",
            "http://bob:invented-pw-7y@proxy.contoso.test",
        );
        undo_newest(cx);
        confirm_delete(cx, &page, "CONTOSO_PROXY");
        for text in everything_shown(cx) {
            assert!(!text.contains("invented-pw"), "a value leaked: {text}");
        }
    }

    #[test]
    fn the_confirmation_dialog_is_pressed_for_real() {
        use crate::shell::{Shell, Start};
        let (mut cx, _) = setup("env-m-dialog", None, None);
        // The helper holds the same machine the page's fake reads.
        let sys: SharedFake = Arc::new(Mutex::new(FakeSystem::default()));
        seed(
            &sys,
            "Path",
            REG_EXPAND_SZ,
            "%SystemRoot%\\system32;%SystemRoot%;C:\\Tools\\Fabrikam",
        );
        seed(&sys, "NUMBER_OF_PROCESSORS_NOTE", REG_SZ, "8");
        let h = with_helper(&mut cx, &sys);
        let (_shell, cx) = cx.add_window_view(|w, cx| {
            Shell::new(
                Start {
                    page: Some(ID),
                    query: None,
                },
                w,
                cx,
            )
        });
        cx.update(|w, _| w.activate_window());
        cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(6000.)));
        cx.run_until_parked();
        // Each key is its own step with a redraw between: a focused button
        // only listens for Enter once it has been painted focused.
        let press = |cx: &mut VisualTestContext, keys: &[&str]| {
            for key in keys {
                cx.simulate_keystrokes(key);
                cx.update(|w, _| w.refresh());
                cx.run_until_parked();
            }
        };
        let click = |cx: &mut VisualTestContext, id: &'static str| match id {
            // Cancel is the Esc key, as the owner would press it (the Cancel
            // button runs the same handler).
            "env-confirm-cancel" => {
                press(cx, &["escape"]);
            }
            // The confirming button is the footer's right-most one: a click
            // just inside its right edge, found from the dialog's body and
            // the theme's spacing.
            "env-confirm-ok" => {
                let body = cx
                    .debug_bounds("env-confirm-body")
                    .expect("the dialog's body");
                let (xl, l, h) = cx.update(|_, cx| {
                    let s = cx.theme().spacing;
                    (s.xl, s.l, s.control_height)
                });
                let at = gpui::point(
                    body.right() + xl - l - gpui::px(12.),
                    body.bottom() + xl + l + h / 2.,
                );
                cx.simulate_click(at, gpui::Modifiers::default());
                cx.run_until_parked();
            }
            _ => {
                let b = cx
                    .debug_bounds(id)
                    .unwrap_or_else(|| panic!("{id} was not drawn"));
                cx.simulate_click(b.center(), gpui::Modifiers::default());
                cx.run_until_parked();
            }
        };
        // The dialog is open when its title is in the window's accessibility
        // tree.
        let dialog_open = |cx: &mut VisualTestContext| a11y(cx).contains(" for all users?");
        let delete = "env-delete-system-NUMBER_OF_PROCESSORS_NOTE";

        // Delete asks; Cancel sends nothing and raises no prompt.
        click(cx, delete);
        assert!(dialog_open(cx), "Delete did not ask");
        click(cx, "env-confirm-cancel");
        assert!(!dialog_open(cx));
        assert_eq!(h.launches(), 0);
        assert!(stored(&sys, "NUMBER_OF_PROCESSORS_NOTE").is_some());
        assert!(recorded(cx).is_empty());

        // Delete, then OK: the helper deletes, History has it.
        click(cx, delete);
        assert!(dialog_open(cx));
        assert_eq!(h.launches(), 0, "asking is not sending");
        click(cx, "env-confirm-ok");
        assert!(!dialog_open(cx));
        assert_eq!(h.launches(), 1);
        assert_eq!(stored(&sys, "NUMBER_OF_PROCESSORS_NOTE"), None);
        assert_eq!(
            recorded(cx)[0].description,
            "Deleted NUMBER_OF_PROCESSORS_NOTE for all users"
        );

        // A change to a name on the confirmed list asks, naming the risk.
        let before = stored(&sys, "Path").unwrap();
        click(cx, "path-down-system-0");
        assert!(dialog_open(cx), "a PATH change did not ask");
        assert_eq!(stored(&sys, "Path").unwrap(), before, "sent before OK");
        click(cx, "env-confirm-cancel");
        assert_eq!(stored(&sys, "Path").unwrap(), before);
        assert_eq!(h.launches(), 1);
        click(cx, "path-down-system-0");
        click(cx, "env-confirm-ok");
        assert_ne!(stored(&sys, "Path").unwrap(), before, "OK did not send");
        assert_eq!(recorded(cx)[0].description, "Changed Path for all users");
    }

    #[test]
    fn a_broadcast_asked_for_while_one_runs_waits_and_runs_once() {
        use machine_env::Phase;
        let mut p = Phase::default();
        // The first request starts a task; the ones that follow join it.
        assert!(p.request());
        assert!(!p.request());
        assert_eq!(p, Phase::Waiting);
        // It runs. Requests now are remembered once, however many.
        p.start();
        assert_eq!(p, Phase::Running);
        assert!(!p.request());
        assert!(!p.request());
        assert_eq!(p, Phase::RunningAgain);
        // It ends: exactly one more round, which waits first.
        assert!(p.finish());
        assert_eq!(p, Phase::Waiting);
        p.start();
        assert!(!p.finish(), "nothing asked during the second run");
        assert_eq!(p, Phase::Idle);
        // And a request after that starts afresh.
        assert!(p.request());
    }
}
