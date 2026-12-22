//! OxidePanel: the UI binary. Always runs unelevated (`asInvoker`).
//!
//! Startup: settings, theme files, the system appearance and the search
//! index are loaded on the background executor; the window opens when they
//! are ready, already themed, so there is no flash.
//!
//! Command line (for development and the visual check; nothing is saved):
//!   --theme <name>      use this theme for this run
//!   --mode light|dark|system
//!   --page <page id>    open this page, e.g. app.gallery
//!   --category <id>     open this category's view, e.g. network (one of
//!                       network, apps, system, personal, other, app);
//!                       ignored when --page is given
//!   --query <text>      start with this search
//!   --data-dir <path>   read settings and themes from here instead of
//!                       %APPDATA%\OxidePanel (writes go there too), and
//!                       keep the undo journal in <path>\journal instead of
//!                       %LOCALAPPDATA%\OxidePanel\journal
//!   --view-only         open the window without taking the keyboard and deaf
//!                       to mouse and keys (for screenshots; nothing can be
//!                       clicked or typed by accident)
//!   --scroll-y <pixels> with --view-only only: show the page scrolled this
//!                       far down (screenshots of what is below the fold)
//!   --tour [card]       with --view-only only: show the welcome tour on this
//!                       card (1 to 4; 1 if left out)
//!
//! One window per settings folder: a second copy started on the same folder
//! brings the first one forward and exits (`instance.rs`).

#![cfg_attr(not(test), windows_subsystem = "windows")]

mod background;
mod helper;
#[cfg(windows)]
mod instance;
mod logger;
mod page;
mod pages;
mod redirect;
mod registry;
mod settings;
mod shell;
mod state;
#[cfg(test)]
mod test_support;
mod tour;
mod window_icon;

use gpui::prelude::*;
use gpui::{
    App, Bounds, Task, TitlebarOptions, WindowBounds, WindowHandle, WindowOptions, px, size,
};
use gpui_platform::application;
use op_core::PRODUCT_NAME;
use op_ui::ActiveThemeExt;
use op_ui::theme::{self, ColorMode, Theme};
use op_win::launcher::SystemLauncher;
use settings::DataDir;
use shell::{Shell, Start};
use std::rc::Rc;
use std::sync::Arc;

#[derive(Debug, Default)]
struct Args {
    theme: Option<String>,
    mode: Option<ColorMode>,
    page: Option<String>,
    category: Option<String>,
    query: Option<String>,
    data_dir: Option<String>,
    /// `--view-only`: the window takes no keyboard focus and no input at all.
    view_only: bool,
    /// `--scroll-y <pixels>`: a view-only window shows its page scrolled down.
    scroll_y: u32,
    /// `--tour [card]`: a view-only window shows this card of the tour.
    tour: Option<usize>,
}

impl Args {
    /// Nothing asked for a certain view: the start a person makes.
    fn plain(&self) -> bool {
        self.page.is_none() && self.category.is_none() && self.query.is_none() && !self.view_only
    }
}

/// Set once at start by `--view-only`. A window opened for a visual check
/// must never take the keyboard from whoever is using the PC, nor react to a
/// stray click: its controls are wired to real changes.
static VIEW_ONLY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn parse_args(it: impl Iterator<Item = String>) -> Result<Args, String> {
    let mut it = it.peekable();
    let mut a = Args::default();
    while let Some(flag) = it.next() {
        let mut value = || it.next().ok_or_else(|| format!("{flag} needs a value"));
        match flag.as_str() {
            "--theme" => a.theme = Some(value()?),
            "--mode" => {
                a.mode = Some(match value()?.as_str() {
                    "light" => ColorMode::Light,
                    "dark" => ColorMode::Dark,
                    "system" => ColorMode::System,
                    other => return Err(format!("unknown mode `{other}`")),
                })
            }
            "--page" => a.page = Some(value()?),
            "--category" => a.category = Some(value()?),
            "--query" => a.query = Some(value()?),
            "--data-dir" => a.data_dir = Some(value()?),
            "--view-only" => a.view_only = true,
            "--scroll-y" => {
                let v = value()?;
                a.scroll_y = v
                    .parse()
                    .map_err(|_| format!("--scroll-y needs a whole number of pixels, not `{v}`"))?;
            }
            "--tour" => {
                let card = it.next_if(|v| v.parse::<usize>().is_ok());
                let card = card.map_or(1, |v| v.parse().unwrap_or(0));
                if !(1..=tour::STEPS).contains(&card) {
                    return Err(format!("--tour takes a card from 1 to {}", tour::STEPS));
                }
                a.tour = Some(card);
            }
            other => return Err(format!("unknown argument `{other}`")),
        }
    }
    if a.tour.is_some() && !a.view_only {
        return Err("--tour is only for --view-only windows".into());
    }
    // A window somebody can use must scroll freely.
    if a.scroll_y > 0 && !a.view_only {
        return Err("--scroll-y is only for --view-only windows".into());
    }
    Ok(a)
}

fn main() {
    logger::init();
    let args = parse_args(std::env::args().skip(1)).unwrap_or_else(|e| {
        // No console in a windows-subsystem build: log (to the debugger
        // stream) and carry on.
        log::error!("{e}");
        // A capture run with a mistake in its flags must not turn into an
        // ordinary window that takes the keyboard: end here instead.
        if std::env::args().any(|a| a == "--view-only") {
            std::process::exit(2);
        }
        Args::default()
    });
    VIEW_ONLY.store(args.view_only, std::sync::atomic::Ordering::Relaxed);
    pages::scaffold::CAPTURE_SCROLL_Y.store(args.scroll_y, std::sync::atomic::Ordering::Relaxed);
    let data_dir = match &args.data_dir {
        Some(d) => DataDir::at(d),
        None => DataDir::default_location().unwrap_or_else(|| DataDir::at(PRODUCT_NAME)),
    };
    // The helper's log (oxidepanel.log) lives with the settings.
    logger::open(data_dir.root());
    // Undo history is about this PC, so it lives in the local (not roaming)
    // profile. With --data-dir it stays inside that folder.
    let journal_dir = match &args.data_dir {
        Some(_) => None,
        None => std::env::var_os("LOCALAPPDATA").map(|l| {
            std::path::PathBuf::from(l)
                .join(PRODUCT_NAME)
                .join("journal")
        }),
    };

    #[cfg(windows)]
    let primary = match instance::claim(
        data_dir.root(),
        &registry::pages().map(|p| p.id).collect::<Vec<_>>(),
        instance::Request {
            page: args.page.as_deref(),
            view_only: args.view_only,
        },
    ) {
        instance::Instance::Primary(p) => Arc::new(p),
        instance::Instance::Secondary => return,
    };

    application().run(move |cx: &mut App| {
        op_ui::controls::bind_keys(cx);
        shell::bind_keys(cx);
        // Tokens exist from the first frame; replaced once settings load.
        theme::set_theme(Theme::glass(false), cx);

        let entries = registry::entries();
        let load = cx
            .background_executor()
            .spawn(async move { state::load(data_dir, entries) });
        cx.spawn(async move |cx| {
            let loaded = load.await;
            cx.update(|cx| start(loaded, args, journal_dir, cx));
        })
        .detach();
        #[cfg(windows)]
        watch_activation(primary, cx);
        // Remove the tray icon and release the shortcut (background mode),
        // and ask a running administrator helper to exit. Best effort: the
        // helper also exits when its pipe closes with this process.
        cx.on_app_quit(|cx| {
            let background = background::shutdown(cx);
            let helper = cx.background_executor().spawn(async { helper::shutdown() });
            async move {
                background.await;
                helper.await;
            }
        })
        .detach();
    });
}

/// Brings the window forward whenever a second copy on the same settings
/// folder asks for it (also from the tray, when background mode has hidden
/// it). The wait runs on its own thread (it blocks forever).
#[cfg(windows)]
/// Brings the window forward each time a later copy asks, on the page it
/// handed over (always one of this copy's registry: see `instance.rs`).
fn watch_activation(primary: Arc<instance::Primary>, cx: &mut App) {
    let (tx, mut rx) = futures::channel::mpsc::unbounded::<Option<op_core::PageId>>();
    std::thread::spawn(move || {
        while let instance::Woken::Show(page) = primary.wait() {
            if tx.unbounded_send(page).is_err() {
                break;
            }
        }
    });
    cx.spawn(async move |cx| {
        use futures::StreamExt;
        while let Some(page) = rx.next().await {
            cx.update(|cx| {
                // A view-only window (a visual check) is never navigated.
                let page = page.filter(|_| !VIEW_ONLY.load(std::sync::atomic::Ordering::Relaxed));
                match (page, cx.try_global::<background::GlobalBackground>()) {
                    (Some(p), Some(bg)) => bg.0.clone().update(cx, |b, cx| b.summon(Some(p), cx)),
                    _ => background::summon(cx),
                }
            });
        }
    })
    .detach();
}

fn start(loaded: state::Loaded, args: Args, journal_dir: Option<std::path::PathBuf>, cx: &mut App) {
    // GPUI would quit as soon as the last window is gone, which is exactly what
    // hiding to the tray does. Quitting is decided in `on_window_closed` below.
    cx.set_quit_mode(gpui::QuitMode::Explicit);
    let state = state::install_state(loaded, cx);
    state.update(cx, |s, cx| {
        // Command-line overrides apply to this run only (not saved).
        s.run_theme = args.theme.clone();
        s.run_mode = args.mode;
        s.journal_dir = journal_dir;
        s.apply_theme(cx);
    });

    state::install_services(Arc::new(SystemLauncher), cx);

    // Background mode (off unless the settings turn it on): installing the
    // controller creates nothing by itself.
    let host = Rc::new(background::GpuiHost::new());
    background::install(Arc::new(background::SystemBackends), host.clone(), cx);

    // The category to open is handed to the first window's shell on the
    // side: `Start` is also built where a window is reopened from the tray.
    // An unknown id is ignored, as an unknown page id is. (The shell of the
    // window opened below removes it; if that window cannot be opened the
    // app quits, so it is never left for a later window.)
    if let Some(category) = args
        .category
        .as_deref()
        .and_then(|id| op_core::Category::ALL.into_iter().find(|c| c.id() == id))
    {
        cx.set_global(shell::StartCategory(category));
    }
    let (plain, card) = (args.plain(), args.tour);
    let start = Start {
        page: args
            .page
            .as_deref()
            .and_then(|p| registry::pages().find(|info| info.id.as_str() == p))
            .map(|info| info.id),
        query: args.query,
    };
    let opening = open_main_window(start, None, cx);
    cx.spawn(async move |cx| match opening.await {
        Ok(handle) => cx.update(|cx| {
            host.attach(handle.into(), cx);
            let window: gpui::AnyWindowHandle = handle.into();
            match card {
                Some(n) => {
                    window
                        .update(cx, |_, window, cx| tour::show(n - 1, window, cx))
                        .ok();
                }
                None => tour::on_start(plain, window, cx),
            }
        }),
        Err(e) => {
            // Quitting is explicit now: with no window and nothing in the
            // tray, staying alive would leave a process nobody can see.
            log::error!("could not open the window: {e}");
            cx.update(|cx| cx.quit());
        }
    })
    .detach();
    watch_last_window(cx, |cx| cx.quit());
    cx.activate(true);
}

/// Calls `quit` when the last window is gone, unless it was hidden to the
/// tray on purpose. This runs inside `remove_window`, i.e. possibly while the
/// background controller is being updated, so it must not read that entity
/// (`background::quit_when_closed` reads plain cells). Tests install the same
/// observer with their own `quit`.
pub(crate) fn watch_last_window(cx: &mut App, quit: impl Fn(&mut App) + 'static) {
    cx.on_window_closed(move |cx, _| {
        if background::quit_when_closed(cx) {
            quit(cx);
        }
    })
    .detach();
}

/// Where the window was: remembered when background mode hides it, so it
/// comes back in the same place on the same monitor.
#[derive(Clone, Copy)]
pub(crate) struct Placement {
    pub bounds: WindowBounds,
    pub display: Option<gpui::DisplayId>,
}

/// Opens the one window: at `placement` if given (where it was when
/// background mode hid it), otherwise centred.
pub(crate) fn open_main_window(
    start: Start,
    placement: Option<Placement>,
    cx: &mut App,
) -> Task<anyhow::Result<WindowHandle<Shell>>> {
    let (bounds, display_id) = match placement {
        Some(p) => (p.bounds, p.display),
        None => (
            WindowBounds::Windowed(Bounds::centered(None, size(px(1120.), px(760.)), cx)),
            None,
        ),
    };
    let view_only = VIEW_ONLY.load(std::sync::atomic::Ordering::Relaxed);
    let options = WindowOptions {
        // View-only: shown without being activated.
        focus: !view_only,
        window_bounds: Some(bounds),
        // Bounds only mean something on the display they were measured on;
        // without this GPUI opens on the primary one and, if the saved
        // position is not on it, falls back to a default place.
        display_id,
        titlebar: Some(TitlebarOptions {
            title: Some(PRODUCT_NAME.into()),
            ..Default::default()
        }),
        window_background: cx.theme().backdrop.window_background(),
        window_min_size: Some(size(px(720.), px(480.))),
        app_id: Some(PRODUCT_NAME.into()),
        ..Default::default()
    };
    let opening = cx.open_window(options, move |window, cx| {
        if view_only {
            // Here, not after the await below: this runs in the same call
            // that created and showed the window, before the message loop
            // can hand it any mouse or key message.
            window_icon::disable_input(window);
        }
        cx.new(|cx| Shell::new(start, window, cx))
    });
    cx.spawn(async move |cx| {
        let handle = opening.await?;
        handle.update(cx, |_, window, _| {
            window_icon::set(window);
            if !view_only {
                window.activate_window();
            }
        })?;
        Ok(handle)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(s: &[&str]) -> Result<Args, String> {
        parse_args(s.iter().map(|s| s.to_string()))
    }

    #[test]
    fn scroll_y_is_for_view_only_windows_and_takes_whole_pixels() {
        assert_eq!(args(&[]).unwrap().scroll_y, 0);
        let a = args(&["--view-only", "--scroll-y", "900"]).unwrap();
        assert_eq!(a.scroll_y, 900);
        assert!(
            args(&["--scroll-y", "900"]).is_err(),
            "not without --view-only"
        );
        assert!(args(&["--view-only", "--scroll-y", "far"]).is_err());
        assert!(args(&["--view-only", "--scroll-y"]).is_err());
    }

    #[test]
    fn view_only_is_a_flag_without_a_value_and_off_by_default() {
        assert!(!args(&[]).unwrap().view_only);
        let a = args(&["--view-only", "--page", "app.gallery"]).unwrap();
        assert!(a.view_only);
        assert_eq!(a.page.as_deref(), Some("app.gallery"));
    }

    #[test]
    fn tour_is_for_view_only_windows_and_takes_a_card() {
        assert_eq!(args(&[]).unwrap().tour, None);
        assert_eq!(args(&["--view-only", "--tour"]).unwrap().tour, Some(1));
        let a = args(&["--tour", "3", "--view-only", "--scroll-y", "9"]).unwrap();
        assert_eq!((a.tour, a.scroll_y), (Some(3), 9));
        assert!(args(&["--tour"]).is_err(), "not without --view-only");
        for bad in ["0", "5", "two"] {
            assert!(args(&["--view-only", "--tour", bad]).is_err(), "{bad}");
        }
    }

    #[test]
    fn only_a_start_that_asks_for_nothing_is_a_plain_one() {
        assert!(args(&[]).unwrap().plain());
        assert!(
            args(&["--data-dir", "x", "--theme", "Glass"])
                .unwrap()
                .plain()
        );
        for flags in [
            &["--page", "network.dns"][..],
            &["--page", "no.such.page"],
            &["--query", "dns"],
            &["--category", "network"],
            &["--view-only"],
        ] {
            assert!(!args(flags).unwrap().plain(), "{flags:?}");
        }
    }

    #[test]
    fn parses_flags() {
        let a = args(&[
            "--theme",
            "Graphite",
            "--mode",
            "dark",
            "--page",
            "app.gallery",
            "--category",
            "network",
            "--query",
            "dns",
        ])
        .unwrap();
        assert_eq!(a.category.as_deref(), Some("network"));
        assert!(args(&["--category"]).is_err(), "it needs a value");
        assert_eq!(a.theme.as_deref(), Some("Graphite"));
        assert_eq!(a.mode, Some(ColorMode::Dark));
        assert_eq!(a.page.as_deref(), Some("app.gallery"));
        assert_eq!(a.query.as_deref(), Some("dns"));
    }

    /// The icon `build.rs` embeds as the program's icon: every size from 16 to
    /// 256, 32-bit, each image well-formed, the corners transparent and the
    /// middle of the tile opaque.
    #[test]
    fn the_program_icon_holds_the_usual_sizes() {
        let ico: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/oxidepanel.ico"));
        let u16_at = |at: usize| u16::from_le_bytes([ico[at], ico[at + 1]]) as usize;
        let u32_at = |at: usize| u32::from_le_bytes(ico[at..at + 4].try_into().unwrap()) as usize;
        assert_eq!((u16_at(0), u16_at(2)), (0, 1), "an icon file");
        let count = u16_at(4);
        let mut sizes = Vec::new();
        for i in 0..count {
            let e = 6 + 16 * i;
            let size = if ico[e] == 0 { 256 } else { ico[e] as usize };
            assert_eq!(ico[e + 1], ico[e], "square");
            assert_eq!(u16_at(e + 6), 32, "32 bits per pixel");
            let (len, at) = (u32_at(e + 8), u32_at(e + 12));
            assert!(at + len <= ico.len(), "the image lies inside the file");
            let image = &ico[at..at + len];
            assert_eq!(u32_at(at), 40, "a bitmap header");
            assert_eq!(u32_at(at + 4), size);
            assert_eq!(u32_at(at + 8), size * 2, "colour rows plus mask rows");
            let mask_row = size.div_ceil(32) * 4;
            assert_eq!(len, 40 + size * size * 4 + mask_row * size);
            // Bottom row first: the last row of the pixels is the picture's
            // top, whose corner is transparent; the picture's middle is solid
            // (alpha is the fourth byte).
            let px = |x: usize, y_from_top: usize| {
                let row = size - 1 - y_from_top;
                image[40 + (row * size + x) * 4 + 3]
            };
            assert_eq!(px(0, 0), 0, "{size}: the corner is transparent");
            assert_eq!(px(size / 2, size / 2), 255, "{size}: the tile is solid");
            sizes.push(size);
        }
        assert_eq!(sizes, [16, 24, 32, 48, 64, 128, 256]);
    }

    #[test]
    fn rejects_bad_input() {
        assert!(args(&["--mode", "sepia"]).is_err());
        assert!(args(&["--theme"]).is_err());
        assert!(args(&["--elevate"]).is_err());
    }
}
