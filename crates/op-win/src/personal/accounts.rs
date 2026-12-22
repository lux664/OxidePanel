//! A read-only overview of the local user accounts. Changing accounts is
//! destructive and needs an administrator, so the page links to Windows.

use crate::Error;

/// One local account.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Account {
    /// The sign-in name.
    pub name: String,
    /// The full name, if one is set.
    pub full_name: String,
    pub enabled: bool,
    pub locked_out: bool,
    /// A member of the local Administrators group.
    pub is_admin: bool,
    /// A built-in account (administrator, guest, default account, ...),
    /// recognised by its RID being below 1000.
    pub built_in: bool,
    /// The account this process runs as.
    pub is_current: bool,
}

impl Account {
    /// The name to show: the full name when there is one.
    pub fn display_name(&self) -> &str {
        if self.full_name.trim().is_empty() {
            &self.name
        } else {
            &self.full_name
        }
    }

    /// "Administrator" or "Standard user".
    pub fn kind(&self) -> &'static str {
        if self.is_admin {
            "Administrator"
        } else {
            "Standard user"
        }
    }

    /// Whether the page lists it by default: enabled accounts, and never a
    /// disabled built-in one.
    pub fn is_listed(&self) -> bool {
        self.enabled
    }
}

/// The signed-in user's own token.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CurrentUser {
    pub name: String,
    /// The process is elevated (it never is: OxidePanel runs unelevated).
    pub elevated: bool,
    /// The user is in the Administrators group. A UAC-filtered token reports
    /// not elevated but is still an administrator: do not use
    /// `IsUserAnAdmin` for this.
    pub is_admin: bool,
}

/// Reads local accounts. Blocking; call off the UI thread.
pub trait AccountsRead: Send + Sync {
    /// Every local account, enabled ones first, then by name.
    fn list(&self) -> Result<Vec<Account>, Error>;
    fn current(&self) -> Result<CurrentUser, Error>;
}

/// Orders accounts for display: the current one first, then enabled before
/// disabled, administrators before standard users, then by name.
pub fn sort_accounts(v: &mut [Account]) {
    v.sort_by_key(|a| {
        (
            !a.is_current,
            !a.enabled,
            !a.is_admin,
            a.display_name().to_lowercase(),
        )
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn acct(name: &str, full: &str, enabled: bool, admin: bool, current: bool) -> Account {
        Account {
            name: name.into(),
            full_name: full.into(),
            enabled,
            locked_out: false,
            is_admin: admin,
            built_in: false,
            is_current: current,
        }
    }

    #[test]
    fn display_name_prefers_the_full_name() {
        assert_eq!(
            acct("jd", "Jo Doe", true, false, false).display_name(),
            "Jo Doe"
        );
        assert_eq!(acct("jd", "  ", true, false, false).display_name(), "jd");
    }

    #[test]
    fn sorts_current_first_then_enabled_then_admins() {
        let mut v = vec![
            acct("zed", "", false, true, false),
            acct("kim", "", true, false, false),
            acct("amy", "", true, true, false),
            acct("me", "", true, false, true),
        ];
        sort_accounts(&mut v);
        let names: Vec<&str> = v.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(names, ["me", "amy", "kim", "zed"]);
        assert_eq!(v[1].kind(), "Administrator");
        assert_eq!(v[2].kind(), "Standard user");
        assert!(!v[3].is_listed());
    }
}
