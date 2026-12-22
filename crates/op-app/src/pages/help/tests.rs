use super::*;
use crate::shell::{Route, Shell, Start, open_page, search_hits};
use crate::test_support::setup;
use gpui::VisualTestContext;
use op_core::SearchIndex;

/// Presses and releases Enter: a focused button answers the release.
fn enter(cx: &mut VisualTestContext) {
    cx.simulate_keystrokes("enter");
    cx.simulate_event(gpui::KeyUpEvent {
        keystroke: gpui::Keystroke::parse("enter").unwrap(),
    });
    cx.run_until_parked();
}

fn shown_on(shell: &Entity<Shell>, cx: &mut VisualTestContext) -> Vec<&'static Topic> {
    cx.update(|_, cx| {
        let view = shell.read(cx).page_view().expect("a page");
        let help = view.downcast::<HelpPage>().expect("the Help page");
        help.read(cx).shown(cx)
    })
}

#[test]
fn every_page_has_a_topic_and_every_topic_a_page() {
    for p in registry::pages() {
        assert!(has_topics(p.id), "no help topic for {}", p.id.as_str());
    }
    for t in TOPICS {
        // (Unique ids: the registry's test, topics are search entries.)
        assert!(t.id.starts_with("help."), "{}", t.id);
        if let Some(p) = t.page {
            assert!(registry::page(p).is_some(), "{}: {}", t.id, p.as_str());
        }
        assert!(t.question.ends_with('?'), "{}", t.id);
        let sentences = t.answer.matches(". ").count() + 1;
        assert!(sentences <= 3, "{}: {sentences} sentences", t.id);
    }
}

#[test]
fn the_question_mark_opens_help_on_that_pages_topics() {
    let (mut cx, _) = setup("help-mark", None, None);
    let (shell, cx) = cx.add_window_view(|w, cx| Shell::new(Start::default(), w, cx));
    cx.simulate_resize(gpui::size(px(1200.), px(900.)));
    for p in registry::pages().filter(|p| p.id != ID) {
        cx.update(|w, cx| open_page(p.id, w, cx));
        cx.run_until_parked();
        // It is the first control after the title.
        cx.simulate_keystrokes("tab");
        enter(cx);
        assert_eq!(
            cx.update(|_, cx| shell.read(cx).route()),
            Route::Page(ID, Some(p.id.as_str()))
        );
        let shown = shown_on(&shell, cx);
        assert!(!shown.is_empty(), "{}", p.title);
        assert!(shown.iter().all(|t| t.page == Some(p.id)), "{}", p.title);
        // Back returns to the page the question was about.
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert_eq!(
            cx.update(|_, cx| crate::shell::current_page(cx)),
            Some(p.id)
        );
    }
}

#[test]
fn f1_opens_all_of_help_from_the_search_too() {
    let (mut cx, _) = setup("help-f1", None, None);
    let (shell, cx) = cx.add_window_view(|w, cx| Shell::new(Start::default(), w, cx));
    cx.run_until_parked();
    cx.simulate_input("dns");
    cx.simulate_keystrokes("f1");
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_, cx| shell.read(cx).route()),
        Route::Page(ID, None)
    );
    assert_eq!(shown_on(&shell, cx).len(), TOPICS.len());
    assert!(cx.debug_bounds("help-scope").is_none());
}

#[test]
fn a_topic_opens_with_its_detail_and_filtering_searches_everything() {
    let (mut cx, _) = setup("help-topic", None, None);
    let (page, cx) = cx.add_window_view(|w, cx| HelpPage::new(Some("help.dns"), w, cx));
    cx.simulate_resize(gpui::size(px(1000.), px(900.)));
    cx.run_until_parked();
    let ids = |cx: &mut VisualTestContext| -> Vec<&str> {
        cx.update(|_, cx| page.read(cx).shown(cx).iter().map(|t| t.id).collect())
    };
    assert_eq!(ids(cx), ["help.dns"]);
    assert!(cx.debug_bounds("help.dns-detail").is_some());
    // Words of the question, the texts, the search words and the page's
    // title all count, in any order and case.
    for (query, id) in [
        ("UAC prompt", "help.admin"),
        ("wi-fi password", "help.wifi"),
        ("startup apps", "help.startup"),
        ("hiberfil", "help.power"),
    ] {
        page.update(cx, |p, cx| {
            p.filter.update(cx, |f, cx| f.set_text(query, cx))
        });
        cx.run_until_parked();
        assert!(ids(cx).contains(&id), "`{query}`: {:?}", ids(cx));
    }
    page.update(cx, |p, cx| {
        p.filter.update(cx, |f, cx| f.set_text("zebra", cx))
    });
    cx.run_until_parked();
    assert!(ids(cx).is_empty());
}

#[test]
fn topics_are_searchable_and_never_come_before_a_setting() {
    let with = SearchIndex::new(registry::entries());
    let first = |index: &SearchIndex, q: &str| search_hits(index, q).first().map(|h| h.entry.id);
    assert_eq!(first(&with, "unknown publisher"), Some("help.publisher"));
    assert_eq!(first(&with, "undo an uninstall"), Some("help.uninstall"));

    // Every title and every search word of a setting still opens what it
    // opened without the topics.
    let settings: Vec<SettingEntry> = registry::entries()
        .into_iter()
        .filter(|e| !is_topic(e.id))
        .collect();
    let without = SearchIndex::new(settings.iter().copied());
    let queries: HashSet<String> = settings
        .iter()
        .flat_map(|e| e.keywords.iter().copied().chain([e.title]))
        .map(str::to_lowercase)
        .collect();
    let mut moved: Vec<String> = queries
        .iter()
        .filter_map(|q| {
            let (was, is) = (first(&without, q), first(&with, q));
            // No setting at all: an answer is better than nothing.
            (was.is_some() && was != is).then(|| format!("`{q}`: {was:?} -> {is:?}"))
        })
        .collect();
    moved.sort();
    assert!(moved.is_empty(), "{}", moved.join("\n"));
}

#[test]
fn the_shortcut_list_holds_every_binding_outside_text_fields() {
    let (cx, _) = setup("help-keys", None, None);
    cx.update(|cx| {
        let keymap = cx.key_bindings();
        for b in keymap.borrow().bindings() {
            let place = b.predicate().map(|p| p.to_string()).unwrap_or_default();
            assert!(
                place == "TextInput"
                    || bound()
                        .iter()
                        .any(|(a, _)| a.iter().any(|a| a.partial_eq(b.action()))),
                "{} is not in the list",
                b.action().name()
            );
        }
        let lines = shortcuts(cx);
        for (keys, what) in &lines {
            assert!(!keys.is_empty(), "no key does this: {what}");
        }
        let keys = |what: &str| {
            let line = lines.iter().find(|(_, w)| w.starts_with(what));
            line.map(|(k, _)| k.join(" / ")).unwrap_or_default()
        };
        assert_eq!(keys("Go to the search"), "Ctrl+F / Ctrl+E");
        assert_eq!(keys("Move by a page"), "Page Up / Page Down");
        assert_eq!(keys("Open Help"), "F1");
        assert_eq!(keys("Clear the search"), "Esc / Alt+Left");
        assert_eq!(keys("Open or hide"), "", "the global shortcut is off");
    });
}
