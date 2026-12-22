//! Shared setup for headless tests on GPUI's test platform: no real window
//! opens, the launcher is a fake, and settings go to a temp directory.
//! Page workers use it for their own page tests:
//!
//! ```ignore
//! let (mut cx, _launcher) = crate::test_support::setup("power", None, None);
//! let (shell, cx) = cx.add_window_view(|w, cx| {
//!     Shell::new(Start { page: Some(ID), query: None }, w, cx)
//! });
//! cx.run_until_parked();
//! ```

use crate::registry;
use crate::settings::{AppSettings, DataDir};
use crate::shell::bind_keys;
use crate::state::{self, Loaded};
use gpui::TestAppContext;
use op_core::SearchIndex;
use op_ui::theme::{ColorMode, Theme};
use op_win::launcher::FakeLauncher;
use std::sync::Arc;

/// A test app with the shell's globals installed. `theme`/`mode` override
/// the theme for the run.
pub fn setup(
    name: &str,
    theme: Option<&str>,
    mode: Option<ColorMode>,
) -> (TestAppContext, Arc<FakeLauncher>) {
    let cx = TestAppContext::single();
    let launcher = Arc::new(FakeLauncher::new());
    let dir = std::env::temp_dir().join(format!("oxidepanel-smoke-{name}-{}", std::process::id()));
    let l = launcher.clone();
    cx.update(|cx| {
        op_ui::controls::bind_keys(cx);
        bind_keys(cx);
        op_ui::theme::set_theme(Theme::glass(false), cx);
        let loaded = Loaded {
            data_dir: DataDir::at(dir),
            settings: AppSettings::default(),
            settings_error: None,
            user_themes: Vec::new(),
            theme_errors: Vec::new(),
            system: None,
            index: SearchIndex::new(registry::entries()),
            watch: None,
        };
        let st = state::install_state(loaded, cx);
        st.update(cx, |s, cx| {
            s.run_theme = theme.map(str::to_string);
            s.run_mode = mode;
            s.apply_theme(cx);
        });
        state::install_services(l, cx);
    });
    (cx, launcher)
}
