//! What a native page is, from the shell's point of view.
//!
//! A page module exports `pub static PAGES: &[PageInfo]` (usually one) and
//! `pub fn appliers() -> Vec<(&'static str, Box<dyn ChangeApplier + Send>)>`
//! for the journal areas it writes. The registry (`registry.rs`) lists every
//! page module once; page workers edit only their own module.
//!
//! See `docs/ADDING_A_PAGE.md`.

use gpui::{AnyView, App, Window};
use op_core::{Category, ChangeApplier, PageId, SettingEntry};

/// What the shell passes when it opens a page.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PageArgs {
    /// The anchor of the search entry that opened the page (a section or
    /// row id), if any. The page should scroll it into view.
    pub anchor: Option<&'static str>,
}

/// Builds a page's view. Called on every navigation to the page, on the UI
/// thread: return immediately and load data on the background executor.
pub type BuildPage = fn(&PageArgs, &mut Window, &mut App) -> AnyView;

/// A native page.
pub struct PageInfo {
    pub id: PageId,
    pub title: &'static str,
    /// One line, shown on category pages.
    pub description: &'static str,
    pub category: Category,
    /// A Segoe Fluent Icons glyph (see `op_ui::icons`).
    pub icon: &'static str,
    /// Searchable entries that open this page, usually with anchors. The
    /// registry adds an entry for the page title itself.
    pub entries: &'static [SettingEntry],
    pub build: BuildPage,
}

/// The journal appliers a page module contributes, keyed by area.
pub type Appliers = Vec<(&'static str, Box<dyn ChangeApplier + Send>)>;
