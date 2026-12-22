//! The global shortcut that summons OxidePanel (background mode).
//!
//! Two halves:
//!
//! - **Pure**: [`Shortcut`] (parse, format, validate, map to Win32 codes).
//!   No handles, no OS calls; everything about "which combinations are
//!   allowed" is here and tested.
//! - **The OS**: the [`Hotkeys`] trait, a real implementation
//!   ([`SystemHotkeys`], Windows only) and an in-memory fake
//!   ([`FakeHotkeys`]). The real one owns one thread that sits blocked in
//!   `GetMessageW` and registers the combination with `RegisterHotKey`. With
//!   background mode off nothing in this module is constructed.
//!
//! Rules (see [`Shortcut::new`]): never the Windows key (Windows owns it, and
//! Win+I opens the Settings app, which OxidePanel leaves alone), never a
//! combination Windows itself acts on (Ctrl+Alt+Del, Alt+Tab, ...), and never
//! a bare Ctrl+letter or Alt+letter, which every app uses.

use std::collections::HashSet;
use std::fmt;
use std::str::FromStr;
use std::sync::{Arc, Mutex};

#[cfg(windows)]
mod real;

#[cfg(windows)]
pub use real::SystemHotkeys;

/// Modifier keys of a shortcut.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Modifiers {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    /// The Windows key. Never allowed in a [`Shortcut`]; it exists so a
    /// recorded Win+I can be named and refused.
    pub win: bool,
}

impl Modifiers {
    pub const CTRL: Modifiers = Modifiers {
        ctrl: true,
        alt: false,
        shift: false,
        win: false,
    };
    pub const ALT: Modifiers = Modifiers {
        ctrl: false,
        alt: true,
        shift: false,
        win: false,
    };

    /// How many of Ctrl, Alt, Shift are held.
    fn count_non_win(self) -> usize {
        usize::from(self.ctrl) + usize::from(self.alt) + usize::from(self.shift)
    }

    /// `MOD_*` bits for `RegisterHotKey` (without `MOD_NOREPEAT`).
    pub fn win32_bits(self) -> u32 {
        u32::from(self.alt) | (u32::from(self.ctrl) << 1) | (u32::from(self.shift) << 2)
    }
}

/// The non-modifier key of a shortcut.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Key {
    /// `'A'..='Z'`.
    Letter(char),
    /// `'0'..='9'`.
    Digit(char),
    /// F1 to F24.
    Function(u8),
    Space,
    Enter,
    Tab,
    Escape,
    Backspace,
    Insert,
    Delete,
    Home,
    End,
    PageUp,
    PageDown,
    Up,
    Down,
    Left,
    Right,
}

impl Key {
    /// A key from its name as typed or as GPUI reports it: `"a"`, `"7"`,
    /// `"f5"`, `"space"`, `"pageup"`, `"Page Up"`. Case-insensitive. `None`
    /// for anything else (including modifier names).
    pub fn from_name(name: &str) -> Option<Key> {
        let n: String = name
            .chars()
            .filter(|c| !matches!(c, ' ' | '_' | '-'))
            .collect::<String>()
            .to_ascii_lowercase();
        let mut chars = n.chars();
        if let (Some(c), None) = (chars.next(), chars.next()) {
            return match c {
                'a'..='z' => Some(Key::Letter(c.to_ascii_uppercase())),
                '0'..='9' => Some(Key::Digit(c)),
                _ => None,
            };
        }
        if let Some(num) = n.strip_prefix('f')
            && let Ok(f) = num.parse::<u8>()
            && (1..=24).contains(&f)
            && num.bytes().all(|b| b.is_ascii_digit())
        {
            return Some(Key::Function(f));
        }
        Some(match n.as_str() {
            "space" | "spacebar" => Key::Space,
            "enter" | "return" => Key::Enter,
            "tab" => Key::Tab,
            "escape" | "esc" => Key::Escape,
            "backspace" => Key::Backspace,
            "insert" | "ins" => Key::Insert,
            "delete" | "del" => Key::Delete,
            "home" => Key::Home,
            "end" => Key::End,
            "pageup" | "pgup" => Key::PageUp,
            "pagedown" | "pgdn" | "pgdown" => Key::PageDown,
            "up" | "uparrow" => Key::Up,
            "down" | "downarrow" => Key::Down,
            "left" | "leftarrow" => Key::Left,
            "right" | "rightarrow" => Key::Right,
            _ => return None,
        })
    }

    fn is_valid(self) -> bool {
        match self {
            Key::Letter(c) => c.is_ascii_uppercase(),
            Key::Digit(c) => c.is_ascii_digit(),
            Key::Function(n) => (1..=24).contains(&n),
            _ => true,
        }
    }

    /// The Win32 virtual-key code.
    pub fn vk(self) -> u32 {
        match self {
            Key::Letter(c) | Key::Digit(c) => u32::from(c),
            Key::Function(n) => 0x70 + u32::from(n) - 1,
            Key::Space => 0x20,
            Key::Enter => 0x0D,
            Key::Tab => 0x09,
            Key::Escape => 0x1B,
            Key::Backspace => 0x08,
            Key::Insert => 0x2D,
            Key::Delete => 0x2E,
            Key::Home => 0x24,
            Key::End => 0x23,
            Key::PageUp => 0x21,
            Key::PageDown => 0x22,
            Key::Left => 0x25,
            Key::Up => 0x26,
            Key::Right => 0x27,
            Key::Down => 0x28,
        }
    }
}

impl fmt::Display for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Key::Letter(c) | Key::Digit(c) => write!(f, "{c}"),
            Key::Function(n) => write!(f, "F{n}"),
            Key::Space => f.write_str("Space"),
            Key::Enter => f.write_str("Enter"),
            Key::Tab => f.write_str("Tab"),
            Key::Escape => f.write_str("Esc"),
            Key::Backspace => f.write_str("Backspace"),
            Key::Insert => f.write_str("Insert"),
            Key::Delete => f.write_str("Delete"),
            Key::Home => f.write_str("Home"),
            Key::End => f.write_str("End"),
            Key::PageUp => f.write_str("Page Up"),
            Key::PageDown => f.write_str("Page Down"),
            Key::Up => f.write_str("Up"),
            Key::Down => f.write_str("Down"),
            Key::Left => f.write_str("Left"),
            Key::Right => f.write_str("Right"),
        }
    }
}

/// Why a combination cannot be a global shortcut.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ShortcutError {
    /// Nothing, or only modifiers.
    NoKey,
    /// A key name that is not known.
    UnknownKey(String),
    /// The same modifier twice in a typed shortcut.
    RepeatedModifier(String),
    /// The Windows key. `win_i`: the combination was Win+I.
    WindowsKey { win_i: bool },
    /// Fewer modifiers than a global shortcut needs.
    TooFewModifiers { function_key: bool },
    /// A combination Windows acts on itself.
    Reserved(&'static str),
    /// Ctrl+Alt with a letter or digit: that is AltGr on many keyboard
    /// layouts, and taking it would stop people typing characters like `€`.
    AltGr,
    /// A key outside the supported set (only from hand-built values).
    BadKey,
}

impl ShortcutError {
    /// A sentence for the settings page.
    pub fn message(&self) -> String {
        match self {
            ShortcutError::NoKey => "Press a key together with Ctrl, Alt or Shift.".into(),
            ShortcutError::UnknownKey(k) => format!("“{k}” is not a key OxidePanel can use."),
            ShortcutError::RepeatedModifier(m) => format!("{m} appears twice."),
            ShortcutError::WindowsKey { win_i: true } => {
                "Win+I opens the Windows Settings app, which OxidePanel leaves alone. \
                 Pick a combination without the Windows key."
                    .into()
            }
            ShortcutError::WindowsKey { win_i: false } => {
                "Windows keeps shortcuts that use the Windows key. Pick one with Ctrl, Alt \
                 and Shift."
                    .into()
            }
            ShortcutError::TooFewModifiers { function_key: true } => {
                "Use at least two of Ctrl, Alt and Shift with a function key: one modifier \
                 would take things like Shift+F10 and Ctrl+F4 from every app."
                    .into()
            }
            ShortcutError::TooFewModifiers {
                function_key: false,
            } => "Use at least two of Ctrl, Alt and Shift, so the shortcut does not clash with \
                  the apps you type in."
                .into(),
            ShortcutError::AltGr => "Ctrl+Alt with a letter or digit is AltGr on many keyboards, \
                 so it would stop you typing some characters. Use Ctrl+Shift or Alt+Shift, or \
                 a key such as Space or a function key."
                .into(),
            ShortcutError::Reserved(what) => {
                format!("{what} is used by Windows itself. Pick another combination.")
            }
            ShortcutError::BadKey => "That key cannot be used.".into(),
        }
    }
}

impl fmt::Display for ShortcutError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message())
    }
}

impl std::error::Error for ShortcutError {}

/// A global shortcut: modifiers plus one key, valid by construction.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Shortcut {
    mods: Modifiers,
    key: Key,
}

impl Shortcut {
    /// The default: Ctrl+Shift+Space. (Ctrl+Alt+Space was the first default;
    /// the Claude desktop app holds it, and Ctrl+Alt with a letter is out
    /// because of AltGr.)
    pub const DEFAULT: Shortcut = Shortcut {
        mods: Modifiers {
            ctrl: true,
            alt: false,
            shift: true,
            win: false,
        },
        key: Key::Space,
    };

    /// Checks `mods` and `key` against the rules and builds the shortcut.
    pub fn new(mods: Modifiers, key: Key) -> Result<Shortcut, ShortcutError> {
        if !key.is_valid() {
            return Err(ShortcutError::BadKey);
        }
        if mods.win {
            let win_i = key == Key::Letter('I');
            return Err(ShortcutError::WindowsKey { win_i });
        }
        if let Some(what) = reserved(mods, key) {
            return Err(ShortcutError::Reserved(what));
        }
        let function_key = matches!(key, Key::Function(_));
        // Two modifiers always: with one, a function key still takes things
        // like Shift+F10 (context menu) and Ctrl+F4 (close tab) from every app.
        if mods.count_non_win() < 2 {
            return Err(ShortcutError::TooFewModifiers { function_key });
        }
        if mods.ctrl && mods.alt && matches!(key, Key::Letter(_) | Key::Digit(_)) {
            return Err(ShortcutError::AltGr);
        }
        Ok(Shortcut { mods, key })
    }

    pub fn modifiers(&self) -> Modifiers {
        self.mods
    }

    pub fn key(&self) -> Key {
        self.key
    }

    /// `MOD_*` bits for `RegisterHotKey`, without `MOD_NOREPEAT`.
    pub fn win32_modifiers(&self) -> u32 {
        self.mods.win32_bits()
    }

    /// The Win32 virtual-key code.
    pub fn vk(&self) -> u32 {
        self.key.vk()
    }
}

impl Default for Shortcut {
    fn default() -> Self {
        Shortcut::DEFAULT
    }
}

/// Combinations Windows acts on itself (and so never delivers to a hotkey,
/// or only by shadowing something people rely on).
fn reserved(mods: Modifiers, key: Key) -> Option<&'static str> {
    let (c, a, s) = (mods.ctrl, mods.alt, mods.shift);
    match key {
        Key::Delete if c && a => Some("Ctrl+Alt+Delete"),
        Key::Escape if c && s => Some("Ctrl+Shift+Esc"),
        Key::Escape if c && !a && !s => Some("Ctrl+Esc"),
        Key::Escape if a => Some("Alt+Esc"),
        Key::Tab if a => Some("Alt+Tab"),
        Key::Function(4) if a => Some("Alt+F4"),
        // The documentation of `RegisterHotKey`: F12 belongs to debuggers.
        Key::Function(12) => Some("F12"),
        Key::Space if a && !c && !s => Some("Alt+Space"),
        _ => None,
    }
}

impl fmt::Display for Shortcut {
    /// `Ctrl+Alt+Shift+Key`, always in that order, e.g. `Ctrl+Shift+Space`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.mods.ctrl {
            f.write_str("Ctrl+")?;
        }
        if self.mods.alt {
            f.write_str("Alt+")?;
        }
        if self.mods.shift {
            f.write_str("Shift+")?;
        }
        write!(f, "{}", self.key)
    }
}

impl FromStr for Shortcut {
    type Err = ShortcutError;

    /// Parses `"Ctrl+Shift+Space"`: case-insensitive, any order, spaces around
    /// `+` allowed, `Control` and `Ctl` accepted. The key is the last part.
    fn from_str(s: &str) -> Result<Shortcut, ShortcutError> {
        let mut mods = Modifiers::default();
        let mut key: Option<Key> = None;
        let parts: Vec<&str> = s.split('+').map(str::trim).collect();
        if parts.iter().all(|p| p.is_empty()) {
            return Err(ShortcutError::NoKey);
        }
        for (i, part) in parts.iter().enumerate() {
            let lower = part.to_ascii_lowercase();
            let slot = match lower.as_str() {
                "ctrl" | "control" | "ctl" => Some((&mut mods.ctrl, "Ctrl")),
                "alt" => Some((&mut mods.alt, "Alt")),
                "shift" => Some((&mut mods.shift, "Shift")),
                "win" | "windows" | "super" | "meta" => Some((&mut mods.win, "Win")),
                _ => None,
            };
            match slot {
                Some((flag, name)) => {
                    if *flag {
                        return Err(ShortcutError::RepeatedModifier(name.into()));
                    }
                    *flag = true;
                }
                None => {
                    // Only the last part may be the key.
                    if i + 1 != parts.len() || key.is_some() {
                        return Err(ShortcutError::UnknownKey((*part).to_string()));
                    }
                    if part.is_empty() {
                        return Err(ShortcutError::NoKey);
                    }
                    key = Some(
                        Key::from_name(part)
                            .ok_or_else(|| ShortcutError::UnknownKey((*part).to_string()))?,
                    );
                }
            }
        }
        let key = key.ok_or(ShortcutError::NoKey)?;
        Shortcut::new(mods, key)
    }
}

/// Why a shortcut could not be registered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HotkeyError {
    /// The combination is not allowed (see [`ShortcutError`]).
    Invalid(ShortcutError),
    /// Another program already holds the combination.
    InUse,
    /// The OS refused for another reason, or the hotkey thread is gone.
    Failed(String),
}

impl fmt::Display for HotkeyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            HotkeyError::Invalid(e) => write!(f, "{e}"),
            HotkeyError::InUse => f.write_str("another program already uses this shortcut"),
            HotkeyError::Failed(d) => write!(f, "could not register the shortcut: {d}"),
        }
    }
}

impl std::error::Error for HotkeyError {}

/// Called on the hotkey thread each time the registered shortcut is pressed.
/// Keep it short: it must only forward the event.
pub type OnPress = Arc<dyn Fn() + Send + Sync>;

/// The one global hotkey of the app. Blocking calls: run them off the UI
/// thread. Dropping the implementation unregisters the hotkey.
pub trait Hotkeys: Send + Sync {
    /// Makes `shortcut` the registered hotkey; `None` unregisters. The new
    /// one is registered before the old one is released, and on any error
    /// the previous registration is untouched.
    fn set(&self, shortcut: Option<Shortcut>) -> Result<(), HotkeyError>;
}

/// An in-memory [`Hotkeys`] for tests: a registry, a way to press the
/// shortcut, and a way to make another "program" hold a combination. Clones
/// share state, so a test keeps a handle after boxing one.
#[derive(Clone)]
pub struct FakeHotkeys {
    inner: Arc<Mutex<FakeState>>,
    on_press: OnPress,
}

#[derive(Default)]
struct FakeState {
    current: Option<Shortcut>,
    held_elsewhere: HashSet<Shortcut>,
    calls: Vec<Option<Shortcut>>,
    fail_with: Option<HotkeyError>,
}

impl FakeHotkeys {
    pub fn new(on_press: OnPress) -> FakeHotkeys {
        FakeHotkeys {
            inner: Arc::default(),
            on_press,
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, FakeState> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The registered shortcut.
    pub fn current(&self) -> Option<Shortcut> {
        self.state().current
    }

    /// Every `set` call, in order (successful or not).
    pub fn calls(&self) -> Vec<Option<Shortcut>> {
        self.state().calls.clone()
    }

    /// Makes another program hold `shortcut`: registering it fails with
    /// [`HotkeyError::InUse`].
    pub fn hold_elsewhere(&self, shortcut: Shortcut) {
        self.state().held_elsewhere.insert(shortcut);
    }

    /// The other program lets go of `shortcut`.
    pub fn release_elsewhere(&self, shortcut: Shortcut) {
        self.state().held_elsewhere.remove(&shortcut);
    }

    /// Makes every `set` fail with `error` until cleared with `None`.
    pub fn fail_with(&self, error: Option<HotkeyError>) {
        self.state().fail_with = error;
    }

    /// Simulates the user pressing the registered shortcut: calls the press
    /// callback, if a shortcut is registered. Returns whether it fired.
    pub fn press(&self) -> bool {
        let registered = self.state().current.is_some();
        if registered {
            (self.on_press)();
        }
        registered
    }
}

impl Hotkeys for FakeHotkeys {
    fn set(&self, shortcut: Option<Shortcut>) -> Result<(), HotkeyError> {
        let mut s = self.state();
        s.calls.push(shortcut);
        if let Some(e) = s.fail_with.clone() {
            return Err(e);
        }
        if let Some(sc) = shortcut {
            if s.held_elsewhere.contains(&sc) && s.current != Some(sc) {
                return Err(HotkeyError::InUse);
            }
            // Re-validate: a hand-built value never gets past here.
            Shortcut::new(sc.modifiers(), sc.key()).map_err(HotkeyError::Invalid)?;
        }
        s.current = shortcut;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sc(s: &str) -> Shortcut {
        s.parse().unwrap()
    }

    #[test]
    fn default_is_ctrl_alt_space() {
        assert_eq!(Shortcut::DEFAULT.to_string(), "Ctrl+Shift+Space");
        assert_eq!(sc("Ctrl+Shift+Space"), Shortcut::DEFAULT);
        assert_eq!(Shortcut::default(), Shortcut::DEFAULT);
    }

    #[test]
    fn formats_in_a_fixed_order() {
        assert_eq!(sc("shift+alt+ctrl+home").to_string(), "Ctrl+Alt+Shift+Home");
        assert_eq!(sc("Ctrl+Shift+F5").to_string(), "Ctrl+Shift+F5");
        assert_eq!(sc("ctrl+shift+pageup").to_string(), "Ctrl+Shift+Page Up");
        assert_eq!(sc("ctrl+shift+7").to_string(), "Ctrl+Shift+7");
    }

    #[test]
    fn parsing_is_forgiving_and_round_trips() {
        assert_eq!(sc(" control + SHIFT + space "), Shortcut::DEFAULT);
        assert_eq!(sc("ctl+shift+Spacebar"), Shortcut::DEFAULT);
        for text in [
            "Ctrl+Shift+Space",
            "Ctrl+Alt+Space",
            "Ctrl+Shift+J",
            "Alt+Shift+F11",
            "Ctrl+Alt+Page Down",
            "Ctrl+Alt+Home",
            "Ctrl+Shift+0",
            "Ctrl+Alt+Left",
        ] {
            let s = sc(text);
            assert_eq!(s.to_string(), text);
            assert_eq!(sc(&s.to_string()), s);
        }
    }

    #[test]
    fn parsing_rejects_nonsense() {
        assert_eq!("".parse::<Shortcut>(), Err(ShortcutError::NoKey));
        assert_eq!("+".parse::<Shortcut>(), Err(ShortcutError::NoKey));
        assert_eq!("Ctrl+Alt".parse::<Shortcut>(), Err(ShortcutError::NoKey));
        assert_eq!("Ctrl+Alt+".parse::<Shortcut>(), Err(ShortcutError::NoKey));
        assert!(matches!(
            "Ctrl+Alt+Banana".parse::<Shortcut>(),
            Err(ShortcutError::UnknownKey(_))
        ));
        assert!(matches!(
            "Ctrl+Ctrl+K".parse::<Shortcut>(),
            Err(ShortcutError::RepeatedModifier(_))
        ));
        // A key before the end of the string.
        assert!(matches!(
            "K+Ctrl+Alt".parse::<Shortcut>(),
            Err(ShortcutError::UnknownKey(_))
        ));
        assert!(matches!(
            "Ctrl+Alt+F25".parse::<Shortcut>(),
            Err(ShortcutError::UnknownKey(_))
        ));
        assert!(matches!(
            "Ctrl+Alt+F0".parse::<Shortcut>(),
            Err(ShortcutError::UnknownKey(_))
        ));
        assert!(matches!(
            "Ctrl+Alt+;".parse::<Shortcut>(),
            Err(ShortcutError::UnknownKey(_))
        ));
    }

    #[test]
    fn the_windows_key_is_refused_and_win_i_is_named() {
        assert_eq!(
            "Win+I".parse::<Shortcut>(),
            Err(ShortcutError::WindowsKey { win_i: true })
        );
        assert_eq!(
            "Ctrl+Win+I".parse::<Shortcut>(),
            Err(ShortcutError::WindowsKey { win_i: true })
        );
        assert_eq!(
            "Win+Shift+S".parse::<Shortcut>(),
            Err(ShortcutError::WindowsKey { win_i: false })
        );
        assert_eq!(
            "Win+Ctrl+Shift+K".parse::<Shortcut>(),
            Err(ShortcutError::WindowsKey { win_i: false })
        );
        let msg = ShortcutError::WindowsKey { win_i: true }.message();
        assert!(msg.contains("Settings"), "{msg}");
    }

    #[test]
    fn reserved_combinations_are_refused() {
        for (text, name) in [
            ("Ctrl+Alt+Delete", "Ctrl+Alt+Delete"),
            ("Ctrl+Shift+Esc", "Ctrl+Shift+Esc"),
            ("Alt+Tab", "Alt+Tab"),
            ("Ctrl+Alt+Tab", "Alt+Tab"),
            ("Alt+Shift+Tab", "Alt+Tab"),
            ("Alt+F4", "Alt+F4"),
            ("Alt+Esc", "Alt+Esc"),
            ("Alt+Space", "Alt+Space"),
            ("Ctrl+Esc", "Ctrl+Esc"),
        ] {
            assert_eq!(
                text.parse::<Shortcut>(),
                Err(ShortcutError::Reserved(name)),
                "{text}"
            );
        }
        // The default is not reserved, and Alt+Space needs the extra Ctrl.
        assert!("Ctrl+Shift+Space".parse::<Shortcut>().is_ok());
        assert!("Ctrl+Alt+Space".parse::<Shortcut>().is_ok());
    }

    #[test]
    fn too_few_modifiers_are_refused() {
        // Typing keys with one modifier clash with every app.
        for text in ["Ctrl+K", "Alt+K", "Shift+K", "Ctrl+Space", "Alt+Enter"] {
            assert_eq!(
                text.parse::<Shortcut>(),
                Err(ShortcutError::TooFewModifiers {
                    function_key: false
                }),
                "{text}"
            );
        }
        // A function key needs two as well (Shift+F10, Ctrl+F4 belong to apps).
        for text in ["Ctrl+F5", "Shift+F10", "Ctrl+F4"] {
            assert_eq!(
                text.parse::<Shortcut>(),
                Err(ShortcutError::TooFewModifiers { function_key: true }),
                "{text}"
            );
        }
        assert!("Ctrl+Shift+F5".parse::<Shortcut>().is_ok());
        // ...and not none.
        assert_eq!(
            Shortcut::new(Modifiers::default(), Key::Function(5)),
            Err(ShortcutError::TooFewModifiers { function_key: true })
        );
        assert_eq!(
            Shortcut::new(Modifiers::default(), Key::Space),
            Err(ShortcutError::TooFewModifiers {
                function_key: false
            })
        );
    }

    #[test]
    fn f12_and_altgr_combinations_are_refused() {
        for text in ["Ctrl+Shift+F12", "Alt+Shift+F12", "Ctrl+Alt+F12"] {
            assert_eq!(
                text.parse::<Shortcut>(),
                Err(ShortcutError::Reserved("F12")),
                "{text}"
            );
        }
        // Ctrl+Alt is AltGr: letters and digits would stop typing characters.
        for text in ["Ctrl+Alt+E", "Ctrl+Alt+Shift+Q", "Ctrl+Alt+7"] {
            assert_eq!(
                text.parse::<Shortcut>(),
                Err(ShortcutError::AltGr),
                "{text}"
            );
        }
        // Space, navigation and function keys are not typed with AltGr.
        for text in [
            "Ctrl+Alt+Space",
            "Ctrl+Alt+Home",
            "Ctrl+Alt+F5",
            "Ctrl+Shift+E",
        ] {
            assert!(text.parse::<Shortcut>().is_ok(), "{text}");
        }
    }

    #[test]
    fn hand_built_bad_keys_are_refused() {
        let m = Modifiers {
            ctrl: true,
            alt: true,
            ..Modifiers::default()
        };
        assert_eq!(
            Shortcut::new(m, Key::Letter('!')),
            Err(ShortcutError::BadKey)
        );
        assert_eq!(
            Shortcut::new(m, Key::Letter('k')),
            Err(ShortcutError::BadKey)
        );
        assert_eq!(
            Shortcut::new(m, Key::Function(0)),
            Err(ShortcutError::BadKey)
        );
        assert_eq!(
            Shortcut::new(m, Key::Function(25)),
            Err(ShortcutError::BadKey)
        );
        assert_eq!(
            Shortcut::new(m, Key::Digit('x')),
            Err(ShortcutError::BadKey)
        );
    }

    #[test]
    fn every_message_is_a_sentence() {
        for e in [
            ShortcutError::NoKey,
            ShortcutError::UnknownKey("x".into()),
            ShortcutError::RepeatedModifier("Ctrl".into()),
            ShortcutError::WindowsKey { win_i: false },
            ShortcutError::TooFewModifiers { function_key: true },
            ShortcutError::TooFewModifiers {
                function_key: false,
            },
            ShortcutError::Reserved("Alt+Tab"),
            ShortcutError::AltGr,
            ShortcutError::BadKey,
        ] {
            let m = e.message();
            assert!(m.ends_with('.'), "{m}");
            assert!(m.len() > 10, "{m}");
        }
    }

    #[test]
    fn key_names_from_the_ui_toolkit_resolve() {
        for (name, key) in [
            ("a", Key::Letter('A')),
            ("Z", Key::Letter('Z')),
            ("5", Key::Digit('5')),
            ("f1", Key::Function(1)),
            ("f24", Key::Function(24)),
            ("space", Key::Space),
            ("enter", Key::Enter),
            ("tab", Key::Tab),
            ("escape", Key::Escape),
            ("backspace", Key::Backspace),
            ("delete", Key::Delete),
            ("insert", Key::Insert),
            ("home", Key::Home),
            ("end", Key::End),
            ("pageup", Key::PageUp),
            ("pagedown", Key::PageDown),
            ("up", Key::Up),
            ("down", Key::Down),
            ("left", Key::Left),
            ("right", Key::Right),
        ] {
            assert_eq!(Key::from_name(name), Some(key), "{name}");
        }
        for not_a_key in [
            "control", "shift", "alt", "platform", "function", "", "ab", "f2x", "f25",
        ] {
            assert_eq!(Key::from_name(not_a_key), None, "{not_a_key}");
        }
    }

    #[test]
    fn win32_codes() {
        let s = Shortcut::DEFAULT;
        // MOD_ALT = 1, MOD_CONTROL = 2, MOD_SHIFT = 4.
        assert_eq!(s.win32_modifiers(), 0b110);
        assert_eq!(sc("Ctrl+Alt+Space").win32_modifiers(), 0b11);
        assert_eq!(s.vk(), 0x20);
        assert_eq!(sc("Ctrl+Alt+Shift+Home").win32_modifiers(), 0b111);
        assert_eq!(sc("Ctrl+Shift+K").win32_modifiers(), 0b110);
        assert_eq!(sc("Ctrl+Shift+K").vk(), 0x4B);
        assert_eq!(sc("Ctrl+Shift+5").vk(), 0x35);
        assert_eq!(sc("Ctrl+Alt+F1").vk(), 0x70);
        assert_eq!(sc("Ctrl+Alt+F24").vk(), 0x87);
        assert_eq!(sc("Ctrl+Alt+Left").vk(), 0x25);
        assert_eq!(sc("Ctrl+Alt+Page Up").vk(), 0x21);
    }

    fn fake() -> (FakeHotkeys, Arc<std::sync::atomic::AtomicUsize>) {
        let n = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let n2 = n.clone();
        let f = FakeHotkeys::new(Arc::new(move || {
            n2.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }));
        (f, n)
    }

    #[test]
    fn the_fake_registers_replaces_and_presses() {
        let (f, presses) = fake();
        assert!(!f.press(), "nothing registered, nothing fires");
        f.set(Some(Shortcut::DEFAULT)).unwrap();
        assert_eq!(f.current(), Some(Shortcut::DEFAULT));
        assert!(f.press());
        assert_eq!(presses.load(std::sync::atomic::Ordering::SeqCst), 1);
        let other = sc("Ctrl+Shift+J");
        f.set(Some(other)).unwrap();
        assert_eq!(f.current(), Some(other));
        f.set(None).unwrap();
        assert_eq!(f.current(), None);
        assert_eq!(f.calls(), vec![Some(Shortcut::DEFAULT), Some(other), None]);
    }

    #[test]
    fn a_held_combination_fails_and_keeps_the_previous_one() {
        let (f, _) = fake();
        f.set(Some(Shortcut::DEFAULT)).unwrap();
        let taken = sc("Ctrl+Shift+J");
        f.hold_elsewhere(taken);
        assert_eq!(f.set(Some(taken)), Err(HotkeyError::InUse));
        assert_eq!(f.current(), Some(Shortcut::DEFAULT));
        // Registering what we already hold again is fine.
        f.set(Some(Shortcut::DEFAULT)).unwrap();
    }

    #[test]
    fn the_fake_can_fail_on_demand() {
        let (f, _) = fake();
        f.fail_with(Some(HotkeyError::Failed("gone".into())));
        assert!(matches!(
            f.set(Some(Shortcut::DEFAULT)),
            Err(HotkeyError::Failed(_))
        ));
        assert_eq!(f.current(), None);
        f.fail_with(None);
        f.set(Some(Shortcut::DEFAULT)).unwrap();
    }
}
