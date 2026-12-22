//! Installed apps: classic programs, Windows Installer products and
//! Store (MSIX) packages in one list.
//!
//! - **Read:** [`AppsRead`]. [`AppsRead::list_programs`] reads the uninstall
//!   registry keys in every hive and view (about 200 ms, in parallel by
//!   hive); [`AppsRead::list_packages`] asks the package manager (a second
//!   or two) and is called after it so a page paints early. Merge with
//!   [`merge_apps`]. Sizes and icons are loaded lazily per visible row.
//! - **Filter:** [`is_listed`] approximates what Windows' own list shows
//!   (no system components, no updates, no hotfixes).
//! - **Write:** [`AppsWrite::uninstall`] is irreversible and never goes in
//!   the undo journal. It turns the entry into an [`UninstallPlan`] (see
//!   [`plan_uninstall`]): registry-supplied command lines are parsed
//!   defensively, never handed to a shell, and only a closed set of shapes
//!   is executed. Uninstallers run in the user's context and show their own
//!   elevation prompt; they do not go through the elevated helper.
//! - **Fake:** [`FakeApps`] lists a fixture and records requested uninstalls.

mod fake;
#[cfg(windows)]
mod real;
mod uninstall;

pub use fake::FakeApps;
#[cfg(windows)]
pub use real::SystemApps;
pub use uninstall::{
    PlanError, UninstallPlan, is_product_code, parse_command_line, plan_uninstall,
};

use crate::Error;
use crate::startup::{RegView, Scope};
use std::collections::HashMap;

/// What an installed app is, for uninstalling and display.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AppKind {
    /// A classic program with its own uninstaller.
    Win32,
    /// A Windows Installer (MSI) product.
    Msi,
    /// A Store / MSIX package.
    Msix,
}

impl AppKind {
    pub fn label(self) -> &'static str {
        match self {
            AppKind::Win32 => "Desktop app",
            AppKind::Msi => "Windows Installer",
            AppKind::Msix => "Store app",
        }
    }
}

/// Stable identity of an installed app.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum AppId {
    /// A classic uninstall key.
    Win32 {
        scope: Scope,
        view: RegView,
        /// The key name under `Uninstall`.
        key: String,
    },
    /// A Windows Installer product; `code` is `{GUID}`, also the key name.
    Msi { scope: Scope, code: String },
    /// A Store package by full name.
    Msix { full_name: String },
}

/// A calendar date, shown as `YYYY-MM-DD` (sorts as text).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct YmdDate {
    pub year: u16,
    pub month: u8,
    pub day: u8,
}

impl YmdDate {
    /// `None` unless this is a real date between 1980 and 2200.
    pub fn new(year: u16, month: u8, day: u8) -> Option<YmdDate> {
        let leap =
            (year.is_multiple_of(4) && !year.is_multiple_of(100)) || year.is_multiple_of(400);
        let dim = match month {
            1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
            4 | 6 | 9 | 11 => 30,
            2 if leap => 29,
            2 => 28,
            _ => return None,
        };
        ((1980..=2200).contains(&year) && (1..=dim).contains(&day)).then_some(YmdDate {
            year,
            month,
            day,
        })
    }

    /// Parses the registry's `InstallDate`: `YYYYMMDD`, or `YYYY-MM-DD`.
    pub fn parse(s: &str) -> Option<YmdDate> {
        let s = s.trim();
        let digits: String = if s.len() == 10 && s.as_bytes().get(4) == Some(&b'-') {
            s.chars().filter(|c| *c != '-').collect()
        } else {
            s.to_string()
        };
        if digits.len() != 8 || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        YmdDate::new(
            digits[..4].parse().ok()?,
            digits[4..6].parse().ok()?,
            digits[6..].parse().ok()?,
        )
    }

    /// From a FILETIME tick count (100 ns since 1601-01-01 UTC).
    pub fn from_filetime(ticks: u64) -> Option<YmdDate> {
        let secs = (ticks / 10_000_000).checked_sub(11_644_473_600)?;
        let days = (secs / 86_400) as i64;
        // Civil-from-days (Howard Hinnant's algorithm).
        let z = days + 719_468;
        let era = z.div_euclid(146_097);
        let doe = z.rem_euclid(146_097);
        let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
        let y = yoe + era * 400;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let d = doy - (153 * mp + 2) / 5 + 1;
        let m = if mp < 10 { mp + 3 } else { mp - 9 };
        let y = if m <= 2 { y + 1 } else { y };
        YmdDate::new(y as u16, m as u8, d as u8)
    }
}

impl std::fmt::Display for YmdDate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:04}-{:02}-{:02}", self.year, self.month, self.day)
    }
}

/// The uninstall data an entry carries, as the registry gave it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UninstallInfo {
    pub uninstall_string: Option<String>,
    pub quiet_uninstall_string: Option<String>,
    /// `NoRemove = 1`: the vendor says it cannot be uninstalled.
    pub no_remove: bool,
}

/// One installed app as shown in the list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppEntry {
    pub id: AppId,
    pub kind: AppKind,
    pub scope: Scope,
    pub name: String,
    pub version: Option<String>,
    pub publisher: Option<String>,
    pub install_date: Option<YmdDate>,
    /// True when `install_date` is the registry key's last-write time, not
    /// a date the installer recorded.
    pub install_date_approximate: bool,
    /// `EstimatedSize` in KiB, as the installer wrote it (often stale).
    pub size_kib: Option<u64>,
    pub install_location: Option<String>,
    /// `DisplayIcon` as stored (`"path",index`, may contain `%VAR%`).
    pub icon_ref: Option<String>,
    pub uninstall: UninstallInfo,
}

impl AppEntry {
    /// Whether an uninstall can be attempted at all.
    pub fn can_uninstall(&self) -> bool {
        if self.uninstall.no_remove {
            return false;
        }
        match self.kind {
            AppKind::Msix => true,
            AppKind::Msi => true,
            AppKind::Win32 => self.uninstall.uninstall_string.is_some(),
        }
    }

    /// The size in bytes, if known.
    pub fn size_bytes(&self) -> Option<u64> {
        self.size_kib.map(|k| k.saturating_mul(1024))
    }
}

// --- Raw registry shape ----------------------------------------------------

/// One uninstall key's values.
#[derive(Clone, Debug, Default)]
pub struct RawUninstall {
    pub scope: Option<Scope>,
    pub view: Option<RegView>,
    pub key_name: String,
    pub display_name: Option<String>,
    pub display_version: Option<String>,
    pub publisher: Option<String>,
    pub install_date: Option<String>,
    pub estimated_size_kib: Option<u32>,
    pub install_location: Option<String>,
    pub display_icon: Option<String>,
    pub uninstall_string: Option<String>,
    pub quiet_uninstall_string: Option<String>,
    pub system_component: bool,
    pub parent_key_name: Option<String>,
    pub release_type: Option<String>,
    pub windows_installer: bool,
    pub no_remove: bool,
    /// The key's last-write time as a FILETIME tick count.
    pub key_last_write: Option<u64>,
}

/// Release types that mark an update rather than an app.
const UPDATE_RELEASE_TYPES: &[&str] = &[
    "update",
    "hotfix",
    "security update",
    "update rollup",
    "service pack",
];

/// Whether a key is an app Windows' list would show: a name, not a system
/// component, not an update of another product.
pub fn is_listed(r: &RawUninstall) -> bool {
    if r.display_name
        .as_deref()
        .is_none_or(|n| n.trim().is_empty())
    {
        return false;
    }
    if r.system_component {
        return false;
    }
    if r.parent_key_name
        .as_deref()
        .is_some_and(|p| !p.trim().is_empty())
    {
        return false;
    }
    if let Some(rt) = r.release_type.as_deref() {
        let rt = rt.trim().to_ascii_lowercase();
        if UPDATE_RELEASE_TYPES.contains(&rt.as_str()) {
            return false;
        }
    }
    true
}

fn non_empty(s: &Option<String>) -> Option<String> {
    s.as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// Builds entries from raw keys: applies [`is_listed`], collapses the same
/// app seen through several registry views (by name and version, preferring
/// machine native, then machine 32-bit, then per-user), and sorts by name.
pub fn build_entries(raw: Vec<RawUninstall>) -> Vec<AppEntry> {
    fn rank(r: &RawUninstall) -> u8 {
        match (r.scope, r.view) {
            (Some(Scope::Machine), Some(RegView::Native)) => 0,
            (Some(Scope::Machine), _) => 1,
            _ => 2,
        }
    }
    let mut kept: Vec<RawUninstall> = raw.into_iter().filter(is_listed).collect();
    kept.sort_by_key(rank);
    let mut seen: HashMap<(String, String), ()> = HashMap::new();
    let mut out = Vec::new();
    for r in kept {
        let name = r.display_name.as_deref().unwrap_or("").trim().to_string();
        let version = non_empty(&r.display_version);
        let dedupe = (
            name.to_lowercase(),
            version.clone().unwrap_or_default().to_lowercase(),
        );
        if seen.insert(dedupe, ()).is_some() {
            continue;
        }
        let scope = r.scope.unwrap_or(Scope::Machine);
        let view = r.view.unwrap_or(RegView::Native);
        let (id, kind) = if r.windows_installer && is_product_code(&r.key_name) {
            (
                AppId::Msi {
                    scope,
                    code: r.key_name.clone(),
                },
                AppKind::Msi,
            )
        } else {
            (
                AppId::Win32 {
                    scope,
                    view,
                    key: r.key_name.clone(),
                },
                AppKind::Win32,
            )
        };
        let recorded = r.install_date.as_deref().and_then(YmdDate::parse);
        let (install_date, approximate) = match recorded {
            Some(d) => (Some(d), false),
            None => (r.key_last_write.and_then(YmdDate::from_filetime), true),
        };
        out.push(AppEntry {
            id,
            kind,
            scope,
            name,
            version,
            publisher: non_empty(&r.publisher),
            install_date,
            install_date_approximate: approximate && install_date.is_some(),
            size_kib: r.estimated_size_kib.filter(|s| *s > 0).map(u64::from),
            install_location: non_empty(&r.install_location),
            icon_ref: non_empty(&r.display_icon),
            uninstall: UninstallInfo {
                uninstall_string: non_empty(&r.uninstall_string),
                quiet_uninstall_string: non_empty(&r.quiet_uninstall_string),
                no_remove: r.no_remove,
            },
        });
    }
    sort_entries(&mut out);
    out
}

/// Sorts by name (case-insensitive), then version, for a stable list.
pub fn sort_entries(entries: &mut [AppEntry]) {
    entries.sort_by_cached_key(|e| (e.name.to_lowercase(), e.version.clone().unwrap_or_default()));
}

/// Combines two lists (programs and packages) into one sorted list.
pub fn merge_apps(mut a: Vec<AppEntry>, b: Vec<AppEntry>) -> Vec<AppEntry> {
    a.extend(b);
    sort_entries(&mut a);
    a
}

// --- Store packages --------------------------------------------------------

/// How a package is signed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SignatureKind {
    None,
    Developer,
    Enterprise,
    Store,
    /// Part of Windows: cannot be removed.
    System,
}

impl SignatureKind {
    /// From `PackageSignatureKind`.
    pub fn from_raw(raw: i32) -> SignatureKind {
        match raw {
            1 => SignatureKind::Developer,
            2 => SignatureKind::Enterprise,
            3 => SignatureKind::Store,
            4 => SignatureKind::System,
            _ => SignatureKind::None,
        }
    }
}

/// What the package manager says about one package.
#[derive(Clone, Debug)]
pub struct RawPackage {
    pub full_name: String,
    pub display_name: String,
    /// The package's own name, used when it has no display name.
    pub package_name: String,
    pub version: String,
    pub publisher: String,
    pub install_date: Option<YmdDate>,
    pub install_location: Option<String>,
    pub is_framework: bool,
    pub is_resource: bool,
    pub is_bundle: bool,
    pub signature: SignatureKind,
}

/// Entries for the Store packages worth showing: no frameworks, resource
/// packages or bundles, and (unless `include_system`) nothing signed as part
/// of Windows.
pub fn package_entries(raw: Vec<RawPackage>, include_system: bool) -> Vec<AppEntry> {
    let mut out: Vec<AppEntry> = raw
        .into_iter()
        .filter(|p| !p.is_framework && !p.is_resource && !p.is_bundle)
        .filter(|p| include_system || p.signature != SignatureKind::System)
        .map(|p| {
            let name = if p.display_name.trim().is_empty() {
                p.package_name.clone()
            } else {
                p.display_name.trim().to_string()
            };
            AppEntry {
                id: AppId::Msix {
                    full_name: p.full_name,
                },
                kind: AppKind::Msix,
                scope: Scope::User,
                name,
                version: Some(p.version).filter(|v| !v.is_empty()),
                publisher: Some(p.publisher).filter(|v| !v.trim().is_empty()),
                install_date: p.install_date,
                install_date_approximate: false,
                size_kib: None,
                install_location: p.install_location.filter(|l| !l.is_empty()),
                icon_ref: None,
                uninstall: UninstallInfo {
                    // System packages cannot be removed even when shown.
                    no_remove: p.signature == SignatureKind::System,
                    ..UninstallInfo::default()
                },
            }
        })
        .collect();
    sort_entries(&mut out);
    out
}

// --- Filtering and lazy details --------------------------------------------

/// Whether an app matches a filter typed in the search box: every word must
/// appear in the name, publisher or version (case-insensitive).
pub fn matches_filter(e: &AppEntry, filter: &str) -> bool {
    let hay = format!(
        "{} {} {}",
        e.name,
        e.publisher.as_deref().unwrap_or(""),
        e.version.as_deref().unwrap_or("")
    )
    .to_lowercase();
    filter
        .split_whitespace()
        .all(|w| hay.contains(&w.to_lowercase()))
}

/// Formats a size for a table: `12.3 MB`, or `-` when unknown.
pub fn format_size(bytes: Option<u64>) -> String {
    let Some(b) = bytes else {
        return "-".into();
    };
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = b as f64;
    let mut i = 0;
    while v >= 1024.0 && i < UNITS.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{b} B")
    } else if v >= 100.0 {
        format!("{v:.0} {}", UNITS[i])
    } else {
        format!("{v:.1} {}", UNITS[i])
    }
}

/// Where an icon comes from: a file and an icon index (negative: a
/// resource id).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IconRef {
    pub path: String,
    pub index: i32,
}

/// Parses a `DisplayIcon` value: `"C:\a b\x.exe",0`, `C:\x.exe,-12`,
/// `C:\x.ico`. Returns `None` for an empty value. Environment variables are
/// left for the caller to expand.
pub fn parse_icon_ref(s: &str) -> Option<IconRef> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    let (path, rest) = if let Some(inner) = s.strip_prefix('"') {
        let end = inner.find('"')?;
        (
            &inner[..end],
            inner[end + 1..].trim_start_matches(',').trim(),
        )
    } else if let Some((p, i)) = s.rsplit_once(',') {
        if i.trim().parse::<i32>().is_ok() {
            (p, i.trim())
        } else {
            (s, "")
        }
    } else {
        (s, "")
    };
    let path = path.trim();
    if path.is_empty() {
        return None;
    }
    Some(IconRef {
        path: path.to_string(),
        index: rest.parse().unwrap_or(0),
    })
}

/// A decoded icon: 32-bit RGBA, top-down.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppIcon {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Adds up file sizes under `dir`, looking at no more than `max_entries`
/// directory entries. Returns `None` when the directory cannot be read;
/// the sum covers what was reached when the cap is hit.
pub fn directory_size(dir: &std::path::Path, max_entries: usize) -> Option<u64> {
    let mut total = 0u64;
    let mut seen = 0usize;
    let mut stack = vec![dir.to_path_buf()];
    let mut first = true;
    while let Some(d) = stack.pop() {
        let rd = match std::fs::read_dir(&d) {
            Ok(rd) => rd,
            Err(_) if first => return None,
            Err(_) => continue,
        };
        first = false;
        for e in rd.flatten() {
            seen += 1;
            if seen > max_entries {
                return Some(total);
            }
            let Ok(ft) = e.file_type() else { continue };
            if ft.is_symlink() {
                continue;
            }
            if ft.is_dir() {
                stack.push(e.path());
            } else if let Ok(md) = e.metadata() {
                total += md.len();
            }
        }
    }
    Some(total)
}

// --- Traits ----------------------------------------------------------------

/// Reads installed apps. Blocking; call off the UI thread.
pub trait AppsRead: Send + Sync {
    /// Classic and MSI programs from the uninstall keys.
    fn list_programs(&self) -> Result<Vec<AppEntry>, Error>;
    /// Store (MSIX) packages; slower. `include_system` keeps packages signed
    /// as part of Windows.
    fn list_packages(&self, include_system: bool) -> Result<Vec<AppEntry>, Error>;
    /// The folder size in bytes for apps without an `EstimatedSize`, found
    /// by scanning `install_location`. Slow: call for visible rows only.
    fn measure_size(&self, entry: &AppEntry) -> Result<Option<u64>, Error>;
    /// The app's icon, if it has one that can be extracted.
    fn icon(&self, entry: &AppEntry) -> Result<Option<AppIcon>, Error>;
}

/// What an uninstall did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UninstallOutcome {
    /// The uninstaller was started; whether it finishes, and whether the
    /// user cancels it, is up to the uninstaller.
    Launched,
    /// The package manager removed the package.
    Removed,
}

/// Why an uninstall did not start.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UninstallError {
    /// The entry cannot be turned into a safe command.
    Plan(PlanError),
    /// Windows refused or failed.
    Failed(Error),
    /// The vendor or Windows marks it as not removable.
    NotRemovable(String),
}

impl std::fmt::Display for UninstallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            UninstallError::Plan(p) => p.fmt(f),
            UninstallError::Failed(e) => e.fmt(f),
            UninstallError::NotRemovable(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for UninstallError {}

impl From<PlanError> for UninstallError {
    fn from(e: PlanError) -> Self {
        UninstallError::Plan(e)
    }
}

/// Removes apps. **Irreversible**: the page confirms first, and the real
/// implementation is never run in development or tests.
pub trait AppsWrite: Send + Sync {
    /// `silent` prefers the entry's quiet uninstall command when it has one.
    fn uninstall(&self, entry: &AppEntry, silent: bool)
    -> Result<UninstallOutcome, UninstallError>;
}

#[cfg(test)]
mod tests;
