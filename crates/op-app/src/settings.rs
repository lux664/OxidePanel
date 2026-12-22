//! OxidePanel's own settings, persisted as TOML under
//! `%APPDATA%\OxidePanel\settings.toml`.
//!
//! Loading and saving are blocking file I/O: the app does both on the
//! background executor. Tests point [`DataDir`] at a temp directory and never
//! touch the real `%APPDATA%`.

use op_core::{PRODUCT_NAME, Value};
use op_ui::theme::{ColorMode, DEFAULT_THEME, Density};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Where settings and user themes live.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DataDir(PathBuf);

impl DataDir {
    /// `%APPDATA%\OxidePanel`.
    pub fn default_location() -> Option<DataDir> {
        std::env::var_os("APPDATA").map(|a| DataDir(PathBuf::from(a).join(PRODUCT_NAME)))
    }

    pub fn at(path: impl Into<PathBuf>) -> DataDir {
        DataDir(path.into())
    }

    pub fn root(&self) -> &Path {
        &self.0
    }

    pub fn settings_file(&self) -> PathBuf {
        self.0.join("settings.toml")
    }

    /// User theme files: `themes\*.toml`.
    pub fn themes_dir(&self) -> PathBuf {
        self.0.join("themes")
    }
}

/// Everything the user can set about OxidePanel itself.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppSettings {
    /// Theme name (built-in or user file).
    pub theme: String,
    pub mode: ColorMode,
    /// `"system"` for the Windows accent, or `#rrggbb`.
    pub accent: String,
    /// `None` uses the theme's default density.
    pub density: Option<Density>,
    /// `None` uses the theme's font.
    pub font_family: Option<String>,
    /// `None` uses the theme's size.
    pub font_size: Option<f32>,
    /// Use the theme's backdrop (Mica). Off makes the window opaque.
    pub translucent: bool,
    /// Background mode: keep running with a tray icon after the window is
    /// hidden (see `background.rs`). Off by default; with it off nothing
    /// extra exists. (Replaces the earlier stored-only `background_mode`
    /// flag, which did nothing: an old file's value is ignored, so nobody
    /// gets a tray icon they never asked for.)
    pub keep_running: bool,
    /// Register a global shortcut that summons the window. Only meaningful
    /// with `keep_running`.
    pub global_shortcut: bool,
    /// The shortcut, as `Ctrl+Shift+Space` text (`op_win::hotkey::Shortcut`).
    pub shortcut: String,
    /// The close button hides the window to the tray instead of quitting.
    /// Only meaningful with `keep_running`.
    pub close_hides: bool,
    /// The welcome tour was shown (finished or skipped). Not in [`KEYS`]:
    /// there is nothing to undo.
    pub tour_seen: bool,
    // The Control Panel redirect is not a setting here: its two switches
    // live in the registry and are drawn from what is set there (Behaviour
    // page). An old file's `replace_control_panel` key is ignored.
}

impl Default for AppSettings {
    fn default() -> Self {
        AppSettings {
            theme: DEFAULT_THEME.into(),
            mode: ColorMode::System,
            accent: "system".into(),
            density: None,
            font_family: None,
            font_size: None,
            translucent: true,
            keep_running: false,
            global_shortcut: false,
            shortcut: op_win::hotkey::Shortcut::DEFAULT.to_string(),
            close_hides: false,
            tour_seen: false,
        }
    }
}

/// The settings keys that changes are recorded under (journal area
/// [`AREA`]).
pub const KEYS: &[&str] = &[
    "theme",
    "mode",
    "accent",
    "density",
    "font_family",
    "font_size",
    "translucent",
    "keep_running",
    "global_shortcut",
    "shortcut",
    "close_hides",
];

/// Journal area for app-settings changes.
pub const AREA: &str = "app.settings";

fn mode_str(m: ColorMode) -> &'static str {
    match m {
        ColorMode::Light => "light",
        ColorMode::Dark => "dark",
        ColorMode::System => "system",
    }
}

fn density_str(d: Density) -> &'static str {
    match d {
        Density::Compact => "compact",
        Density::Standard => "standard",
        Density::Comfortable => "comfortable",
    }
}

/// Parses an accent setting: `"system"` or `#rrggbb`.
pub fn parse_accent(s: &str) -> Option<Option<u32>> {
    if s == "system" {
        return Some(None);
    }
    let hex = s.strip_prefix('#')?;
    (hex.len() == 6 && hex.bytes().all(|b| b.is_ascii_hexdigit()))
        .then(|| u32::from_str_radix(hex, 16).ok())
        .flatten()
        .map(Some)
}

impl AppSettings {
    /// The value of a journalled key.
    pub fn get(&self, key: &str) -> Option<Value> {
        Some(match key {
            "theme" => Value::Text(self.theme.clone()),
            "mode" => Value::Text(mode_str(self.mode).into()),
            "accent" => Value::Text(self.accent.clone()),
            "density" => self
                .density
                .map_or(Value::Absent, |d| Value::Text(density_str(d).into())),
            "font_family" => self.font_family.clone().map_or(Value::Absent, Value::Text),
            "font_size" => self
                .font_size
                .map_or(Value::Absent, |s| Value::Int(s.round() as i64)),
            "translucent" => Value::Bool(self.translucent),
            "keep_running" => Value::Bool(self.keep_running),
            "global_shortcut" => Value::Bool(self.global_shortcut),
            "shortcut" => Value::Text(self.shortcut.clone()),
            "close_hides" => Value::Bool(self.close_hides),
            _ => return None,
        })
    }

    /// Sets a journalled key, validating the value.
    pub fn set(&mut self, key: &str, value: &Value) -> Result<(), String> {
        let bad = || format!("invalid value {value:?} for `{key}`");
        match (key, value) {
            ("theme", Value::Text(t)) if !t.trim().is_empty() => self.theme = t.clone(),
            ("mode", Value::Text(t)) => {
                self.mode = match t.as_str() {
                    "light" => ColorMode::Light,
                    "dark" => ColorMode::Dark,
                    "system" => ColorMode::System,
                    _ => return Err(bad()),
                }
            }
            ("accent", Value::Text(t)) if parse_accent(t).is_some() => self.accent = t.clone(),
            ("density", Value::Absent) => self.density = None,
            ("density", Value::Text(t)) => {
                self.density = Some(match t.as_str() {
                    "compact" => Density::Compact,
                    "standard" => Density::Standard,
                    "comfortable" => Density::Comfortable,
                    _ => return Err(bad()),
                })
            }
            ("font_family", Value::Absent) => self.font_family = None,
            ("font_family", Value::Text(t)) if !t.trim().is_empty() => {
                self.font_family = Some(t.clone())
            }
            ("font_size", Value::Absent) => self.font_size = None,
            ("font_size", Value::Int(n)) if (8..=32).contains(n) => {
                self.font_size = Some(*n as f32)
            }
            ("translucent", Value::Bool(b)) => self.translucent = *b,
            ("keep_running", Value::Bool(b)) => self.keep_running = *b,
            ("global_shortcut", Value::Bool(b)) => self.global_shortcut = *b,
            ("close_hides", Value::Bool(b)) => self.close_hides = *b,
            // Stored in its canonical form, so the file is stable.
            ("shortcut", Value::Text(t)) => match t.parse::<op_win::hotkey::Shortcut>() {
                Ok(sc) => self.shortcut = sc.to_string(),
                Err(_) => return Err(bad()),
            },
            _ => return Err(bad()),
        }
        Ok(())
    }

    /// Reads settings. A missing file gives defaults; an unreadable or
    /// invalid file gives defaults plus the error, so the app still starts.
    pub fn load(dir: &DataDir) -> (AppSettings, Option<String>) {
        match std::fs::read_to_string(dir.settings_file()) {
            Ok(text) => match toml::from_str::<AppSettings>(&text) {
                Ok(s) => (s, None),
                Err(e) => (AppSettings::default(), Some(format!("settings.toml: {e}"))),
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (AppSettings::default(), None),
            Err(e) => (AppSettings::default(), Some(format!("settings.toml: {e}"))),
        }
    }

    /// Writes settings atomically (temp file, then rename).
    pub fn save(&self, dir: &DataDir) -> Result<(), String> {
        std::fs::create_dir_all(dir.root()).map_err(|e| e.to_string())?;
        let text = toml::to_string_pretty(self).map_err(|e| e.to_string())?;
        let path = dir.settings_file();
        let tmp = path.with_extension("toml.tmp");
        std::fs::write(&tmp, text).map_err(|e| e.to_string())?;
        std::fs::rename(&tmp, &path).map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> DataDir {
        let p = std::env::temp_dir().join(format!("oxidepanel-test-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        DataDir::at(p)
    }

    #[test]
    fn missing_file_gives_defaults() {
        let dir = temp_dir("missing");
        let (s, err) = AppSettings::load(&dir);
        assert_eq!(s, AppSettings::default());
        assert!(err.is_none());
    }

    #[test]
    fn save_then_load_round_trips() {
        let dir = temp_dir("roundtrip");
        let s = AppSettings {
            theme: "Graphite".into(),
            mode: ColorMode::Dark,
            accent: "#c42b1c".into(),
            density: Some(Density::Compact),
            font_family: Some("Bahnschrift".into()),
            font_size: Some(15.0),
            translucent: false,
            keep_running: true,
            global_shortcut: true,
            shortcut: "Ctrl+Shift+J".into(),
            close_hides: true,
            tour_seen: true,
        };
        s.save(&dir).unwrap();
        let (back, err) = AppSettings::load(&dir);
        std::fs::remove_dir_all(dir.root()).unwrap();
        assert!(err.is_none());
        assert_eq!(back, s);
    }

    #[test]
    fn corrupt_file_falls_back_with_error() {
        let dir = temp_dir("corrupt");
        std::fs::create_dir_all(dir.root()).unwrap();
        std::fs::write(dir.settings_file(), "theme = [").unwrap();
        let (s, err) = AppSettings::load(&dir);
        std::fs::remove_dir_all(dir.root()).unwrap();
        assert_eq!(s, AppSettings::default());
        assert!(err.is_some());
    }

    #[test]
    fn partial_file_keeps_defaults_for_the_rest() {
        let s: AppSettings = toml::from_str("mode = \"dark\"").unwrap();
        assert_eq!(s.mode, ColorMode::Dark);
        assert_eq!(s.theme, DEFAULT_THEME);
        assert!(s.translucent);
        assert!(!s.tour_seen, "a file from before the tour");
    }

    #[test]
    fn a_file_without_a_shortcut_gets_the_default_and_a_saved_one_is_kept() {
        // Nothing saved about the shortcut: today's default.
        let s: AppSettings = toml::from_str("keep_running = true").unwrap();
        assert_eq!(s.shortcut, "Ctrl+Shift+Space");
        assert!(!s.global_shortcut, "the global shortcut stays off");
        // A saved shortcut stays as it is, including the former default.
        for saved in ["Ctrl+Alt+Space", "Ctrl+Shift+J"] {
            let s: AppSettings = toml::from_str(&format!("shortcut = \"{saved}\"")).unwrap();
            assert_eq!(s.shortcut, saved);
        }
    }

    #[test]
    fn get_set_round_trip_every_key() {
        let mut s = AppSettings::default();
        let changed = AppSettings {
            theme: "Console".into(),
            mode: ColorMode::Light,
            accent: "#123456".into(),
            density: Some(Density::Comfortable),
            font_family: Some("Consolas".into()),
            font_size: Some(16.0),
            translucent: false,
            keep_running: true,
            global_shortcut: true,
            shortcut: "Ctrl+Alt+Shift+F9".into(),
            close_hides: true,
            tour_seen: false,
        };
        for key in KEYS {
            s.set(key, &changed.get(key).unwrap()).unwrap();
        }
        assert_eq!(s, changed);
        for key in KEYS {
            s.set(key, &AppSettings::default().get(key).unwrap())
                .unwrap();
        }
        assert_eq!(s, AppSettings::default());
    }

    #[test]
    fn set_rejects_bad_values() {
        let mut s = AppSettings::default();
        assert!(s.set("mode", &Value::Text("purple".into())).is_err());
        assert!(s.set("accent", &Value::Text("red".into())).is_err());
        assert!(s.set("font_size", &Value::Int(99)).is_err());
        assert!(s.set("nope", &Value::Bool(true)).is_err());
        assert!(s.set("translucent", &Value::Int(1)).is_err());
        assert!(s.set("keep_running", &Value::Text("yes".into())).is_err());
        // A shortcut that does not parse, or is not allowed, is refused.
        for bad in [
            "",
            "Ctrl+Alt",
            "Win+I",
            "Alt+Tab",
            "Ctrl+K",
            "Ctrl+Alt+Banana",
        ] {
            assert!(
                s.set("shortcut", &Value::Text(bad.into())).is_err(),
                "{bad}"
            );
        }
        assert_eq!(s, AppSettings::default());
    }

    #[test]
    fn background_settings_are_off_by_default_and_old_files_do_not_turn_them_on() {
        let d = AppSettings::default();
        assert!(!d.keep_running && !d.global_shortcut && !d.close_hides);
        assert_eq!(d.shortcut, "Ctrl+Shift+Space");
        // The placeholder flag of earlier versions is ignored.
        let s: AppSettings = toml::from_str("background_mode = true").unwrap();
        assert!(!s.keep_running);
        // A shortcut is stored in its canonical form.
        let mut s = AppSettings::default();
        s.set("shortcut", &Value::Text("shift+ctrl+j".into()))
            .unwrap();
        assert_eq!(s.shortcut, "Ctrl+Shift+J");
    }

    /// The stored-only placeholder of earlier versions: an old file that
    /// holds it still loads, keeps its other values, and saving drops it.
    #[test]
    fn an_old_replace_control_panel_key_is_ignored() {
        let dir = temp_dir("old-replace-cp");
        std::fs::create_dir_all(dir.root()).unwrap();
        std::fs::write(
            dir.settings_file(),
            "theme = \"Graphite\"\nreplace_control_panel = true\n",
        )
        .unwrap();
        let (s, err) = AppSettings::load(&dir);
        assert!(err.is_none(), "{err:?}");
        assert_eq!(s.theme, "Graphite");
        s.save(&dir).unwrap();
        let text = std::fs::read_to_string(dir.settings_file()).unwrap();
        std::fs::remove_dir_all(dir.root()).unwrap();
        assert!(!text.contains("replace_control_panel"), "{text}");
    }

    #[test]
    fn accent_parsing() {
        assert_eq!(parse_accent("system"), Some(None));
        assert_eq!(parse_accent("#0078d4"), Some(Some(0x0078d4)));
        assert_eq!(parse_accent("#0078d"), None);
        assert_eq!(parse_accent("blue"), None);
    }
}
