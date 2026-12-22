//! Accounts: a read-only overview of the local user accounts.
//!
//! Creating, removing or changing accounts is destructive and needs an
//! administrator, so this page only shows them and opens the Windows pages
//! for changes. Nothing here writes, so there is no applier and no undo.

use super::{CAT, Load, current_backend, open_settings};
use crate::page::{PageArgs, PageInfo};
use crate::pages::scaffold;
use gpui::{
    AnyView, App, AppContext, Context, IntoElement, Render, ScrollHandle, Window, div, prelude::*,
};
use op_core::{PageId, SettingEntry, SettingTarget};
use op_ui::ActiveThemeExt;
use op_ui::controls::{Card, LinkRow, SettingRow, Toggle, section_header};
use op_ui::icons;
use op_win::personal::{Account, CurrentUser};

const ID: PageId = PageId::new("personal.accounts");

pub(super) const INFO: PageInfo = PageInfo {
    id: ID,
    title: "Accounts",
    description: "Who can sign in to this PC, and what kind of account you are using",
    category: CAT,
    icon: icons::CONTACT,
    entries: ENTRIES,
    build,
};

// Deliberately replaces nothing: Windows' own account pages stay searchable,
// because changing accounts happens there.
static ENTRIES: &[SettingEntry] = &[
    SettingEntry::new(
        "personal.accounts.current",
        "Your account type",
        "See whether you are an administrator or a standard user",
        &[
            "administrator",
            "standard user",
            "who am i",
            "account type",
            "elevated",
            "uac",
        ],
        CAT,
        SettingTarget::anchor(ID, "current"),
    ),
    SettingEntry::new(
        "personal.accounts.list",
        "Local accounts",
        "See every user account on this PC (read-only)",
        &[
            "users",
            "other users",
            "local users",
            "guest",
            "sign in",
            "family",
        ],
        CAT,
        SettingTarget::anchor(ID, "list"),
    ),
];

/// Section index of each anchor (index 0 is the header).
const ANCHORS: &[(&str, usize)] = &[("current", 1), ("list", 2)];

const WINDOWS_USERS_PAGE: &str = "ms-settings:otherusers";
const WINDOWS_SIGNIN_PAGE: &str = "ms-settings:signinoptions";

fn build(args: &PageArgs, window: &mut Window, cx: &mut App) -> AnyView {
    let anchor = args.anchor;
    cx.new(|cx| AccountsPage::new(anchor, window, cx)).into()
}

struct Loaded {
    accounts: Vec<Account>,
    current: CurrentUser,
}

pub struct AccountsPage {
    scroll: ScrollHandle,
    backend: super::PersonalBackend,
    loaded: Option<Loaded>,
    load: Load,
    /// Also list disabled and built-in accounts.
    show_all: bool,
    generation: u64,
}

impl AccountsPage {
    fn new(anchor: Option<&'static str>, _window: &mut Window, cx: &mut Context<Self>) -> Self {
        let scroll = ScrollHandle::new();
        if let Some(i) = scaffold::anchor_index(ANCHORS, anchor) {
            scroll.scroll_to_top_of_item(i);
        }
        let mut page = AccountsPage {
            scroll,
            backend: current_backend(),
            loaded: None,
            load: Load::Loading,
            show_all: false,
            generation: 0,
        };
        page.load(cx);
        page
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        self.generation += 1;
        let generation = self.generation;
        let read = self.backend.accounts_read.clone();
        let task = cx.background_executor().spawn(async move {
            let accounts = read.list()?;
            let current = read.current()?;
            Ok::<_, op_win::Error>(Loaded { accounts, current })
        });
        cx.spawn(async move |this, cx| {
            let r = task.await;
            this.update(cx, |p, cx| {
                if p.generation != generation {
                    return;
                }
                match r {
                    Ok(l) => {
                        p.loaded = Some(l);
                        p.load = Load::Ready;
                    }
                    Err(e) => p.load = Load::Failed(e.to_string()),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn set_show_all(&mut self, on: bool, cx: &mut Context<Self>) {
        self.show_all = on;
        cx.notify();
    }

    /// The accounts the list shows right now.
    fn visible(&self) -> Vec<&Account> {
        self.loaded.as_ref().map_or_else(Vec::new, |l| {
            l.accounts
                .iter()
                .filter(|a| self.show_all || a.is_listed())
                .collect()
        })
    }
}

fn account_description(a: &Account) -> String {
    let mut parts = vec![a.kind().to_string()];
    if a.is_current {
        parts.push("signed in now".into());
    }
    if a.built_in {
        parts.push("built in".into());
    }
    if !a.enabled {
        parts.push("disabled".into());
    }
    if a.locked_out {
        parts.push("locked out".into());
    }
    if a.display_name() != a.name {
        parts.push(a.name.clone());
    }
    parts.join(" · ")
}

fn current_description(c: &CurrentUser) -> &'static str {
    match (c.is_admin, c.elevated) {
        (true, true) => "Administrator, running with full rights",
        (true, false) => "Administrator. OxidePanel runs without elevation and asks first.",
        (false, _) => "Standard user. Changes that need an administrator will ask for one.",
    }
}

impl Render for AccountsPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = cx.theme().clone();
        let this = cx.entity().downgrade();

        let mut sections = vec![
            scaffold::header(
                "Accounts",
                Some("An overview. Changing accounts is done in Windows."),
                cx,
            )
            .into_any_element(),
        ];

        // --- Current user ---
        let mut current = Card::new().id("card-current");
        match (&self.load, &self.loaded) {
            (Load::Failed(e), _) => {
                current = current.child(
                    div()
                        .p(t.spacing.m)
                        .text_color(t.colors.warning)
                        .child(format!("The account information could not be read: {e}")),
                );
            }
            (_, Some(l)) => {
                current = current.child(
                    SettingRow::new(l.current.name.clone())
                        .icon(icons::CONTACT)
                        .description(current_description(&l.current)),
                );
            }
            _ => {
                current = current.child(
                    div()
                        .p(t.spacing.m)
                        .text_color(t.colors.text_muted)
                        .child("Reading accounts…"),
                );
            }
        }
        sections.push(
            div()
                .child(section_header("You", cx))
                .child(
                    current.footer(
                        LinkRow::new("open-signin", "Sign-in options in Windows")
                            .on_click(|_, _, cx| open_settings(WINDOWS_SIGNIN_PAGE, cx)),
                    ),
                )
                .into_any_element(),
        );

        // --- All accounts ---
        let mut list = Card::new().id("card-accounts");
        if let Some(l) = &self.loaded {
            let visible = self.visible();
            if l.accounts.is_empty() {
                list = list.child(
                    div()
                        .p(t.spacing.m)
                        .text_color(t.colors.text_muted)
                        .child("Windows reported no local accounts."),
                );
            } else {
                for a in visible {
                    list = list.child(
                        SettingRow::new(a.display_name().to_string())
                            .description(account_description(a)),
                    );
                }
            }
        }
        let this_t = this.clone();
        // The switch is a row of the list it filters; the Windows page is
        // the card's last row.
        let list = list
            .child(
                SettingRow::new("Show disabled and built-in accounts")
                    .id("accounts-show-all-row")
                    .control(
                        Toggle::new(
                            "accounts-show-all",
                            self.show_all,
                            "Show disabled and built-in accounts",
                        )
                        .on_change(move |on, _, cx| {
                            this_t.update(cx, |p, cx| p.set_show_all(on, cx)).ok();
                        }),
                    ),
            )
            .footer(
                LinkRow::new("open-users", "Manage accounts in Windows")
                    .on_click(|_, _, cx| open_settings(WINDOWS_USERS_PAGE, cx)),
            );
        sections.push(
            div()
                .child(section_header("Accounts on this PC", cx))
                .child(list)
                .into_any_element(),
        );

        scaffold::body("accounts-page", &self.scroll, sections, cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::setup;
    use gpui::{TestAppContext, VisualTestContext};

    fn open(cx: &mut TestAppContext) -> (gpui::Entity<AccountsPage>, &mut VisualTestContext) {
        let (page, vcx) = cx.add_window_view(|w, cx| AccountsPage::new(None, w, cx));
        vcx.run_until_parked();
        (page, vcx)
    }

    #[test]
    fn page_loads_and_hides_disabled_accounts_by_default() {
        let (mut cx, _) = setup("accounts-load", None, None);
        let (page, cx) = open(&mut cx);
        cx.update(|_, cx| {
            let p = page.read(cx);
            assert_eq!(p.load, Load::Ready);
            let names: Vec<_> = p.visible().iter().map(|a| a.name.clone()).collect();
            assert_eq!(names, ["alex", "sam"]);
            let l = p.loaded.as_ref().unwrap();
            assert!(l.current.is_admin && !l.current.elevated);
            assert_eq!(
                current_description(&l.current),
                "Administrator. OxidePanel runs without elevation and asks first."
            );
        });
    }

    #[test]
    fn show_all_lists_built_in_and_disabled_accounts() {
        let (mut cx, _) = setup("accounts-all", None, None);
        let (page, cx) = open(&mut cx);
        cx.update(|_, cx| page.update(cx, |p, cx| p.set_show_all(true, cx)));
        cx.update(|_, cx| {
            let p = page.read(cx);
            assert_eq!(p.visible().len(), 6);
            let guest = p.visible().into_iter().find(|a| a.name == "Guest").unwrap();
            assert_eq!(
                account_description(guest),
                "Standard user · built in · disabled"
            );
        });
    }

    #[test]
    fn descriptions_name_the_current_account_and_the_full_name() {
        let (mut cx, _) = setup("accounts-desc", None, None);
        let (page, cx) = open(&mut cx);
        cx.update(|_, cx| {
            let p = page.read(cx);
            let me = p.visible()[0];
            assert!(me.is_current);
            assert_eq!(
                account_description(me),
                "Administrator · signed in now · alex"
            );
        });
    }

    #[test]
    fn an_empty_list_loads_as_ready_and_renders() {
        let (mut cx, _) = setup("accounts-empty", None, None);
        let mut b = current_backend();
        b.accounts_read = std::sync::Arc::new(op_win::personal::FakeAccounts::empty());
        let (page, cx) = cx.add_window_view(|w, cx| {
            let mut p = AccountsPage::new(None, w, cx);
            p.backend = b;
            p.load(cx);
            p
        });
        cx.run_until_parked();
        cx.update(|_, cx| {
            let p = page.read(cx);
            assert_eq!(p.load, Load::Ready);
            assert!(p.visible().is_empty());
        });
    }
}
