//! Who may create an account: the setting an admin changes in Settings, the environment's starting value, and the pin.
//!
//! `SIGNUP` (`open` | `invite` | `closed`, default `open`) and `SIGNUP_ALLOWLIST` are the **starting value**. An
//! instance admin can change them in Settings > People; the choice is stored (`instance_setting:signup` in the control
//! database) and wins from then on. `SIGNUP_LOCKED=1` pins the environment's value instead: the stored one is ignored,
//! the screen shows it locked and the API refuses changes. An unknown `SIGNUP` value closes sign-up (a typo never
//! opens it); any `SIGNUP_LOCKED` value other than false, 0, no or empty pins it.
//!
//! What the policy never does: the first account of an empty install can always register (`routers::auth::signup_allowed`
//! and the OIDC `signup_decision` answer yes before they look at the mode), an organisation invitation is its own
//! permission whatever the mode, and an address in `EUNOMIA_ADMIN_EMAILS` keeps its own rules.
//!
//! The same module answers the second switch, **hide the password form**: a stored flag that only takes effect while
//! single sign-on is configured and the environment does not say `SHOW_PASSWORD_FORM=1`. It hides a form; it turns no
//! password off (that is `AUTH_MODE=oidc`). It can be switched on only by an admin whose own account is linked to the
//! provider, so enabling it can never be the thing that locks the person out, and `/login?password=1` always shows the
//! form.

use serde::Deserialize;
use surrealdb::types::{Datetime, SurrealValue};

use crate::error::AppResult;
use crate::pool::ControlDb;
use crate::store;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Open,
    Invite,
    Closed,
}

impl Mode {
    pub fn as_str(self) -> &'static str {
        match self {
            Mode::Open => "open",
            Mode::Invite => "invite",
            Mode::Closed => "closed",
        }
    }

    /// How the environment reads `SIGNUP`: empty or `open` is open, `invite` is invite, anything else closes.
    pub fn from_env(raw: &str) -> Mode {
        match raw.trim().to_ascii_lowercase().as_str() {
            "" | "open" => Mode::Open,
            "invite" => Mode::Invite,
            _ => Mode::Closed,
        }
    }

    /// The strict form the API accepts.
    pub fn parse(raw: &str) -> Option<Mode> {
        match raw {
            "open" => Some(Mode::Open),
            "invite" => Some(Mode::Invite),
            "closed" => Some(Mode::Closed),
            _ => None,
        }
    }
}

/// What the environment says: the starting value and the pin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnvPolicy {
    pub mode: Mode,
    pub allowlist: Vec<String>,
    pub locked: bool,
}

impl EnvPolicy {
    pub fn from_vars(get: impl Fn(&str) -> Option<String>) -> Self {
        let var = |k: &str| get(k).unwrap_or_default();
        EnvPolicy {
            mode: Mode::from_env(&var("SIGNUP")),
            allowlist: emails(&var("SIGNUP_ALLOWLIST")),
            // a pin that is mistyped must not quietly let the screen change it: only the plain "off" words unpin
            locked: !matches!(var("SIGNUP_LOCKED").trim().to_ascii_lowercase().as_str(), "" | "0" | "false" | "no" | "off"),
        }
    }

    pub fn from_process_env() -> Self {
        Self::from_vars(|k| std::env::var(k).ok())
    }
}

fn emails(list: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for e in list.split(',').map(crate::models_user::normalize_email).filter(|e| !e.is_empty()) {
        if !out.contains(&e) {
            out.push(e);
        }
    }
    out
}

/// What an admin saved in Settings. Every field is absent until it is first changed.
#[derive(Debug, Clone, Default, Deserialize, SurrealValue)]
pub struct Stored {
    #[serde(default)]
    #[surreal(default)]
    pub signup_mode: Option<String>,
    #[serde(default)]
    #[surreal(default)]
    pub signup_allowlist: Option<Vec<String>>,
    #[serde(default)]
    #[surreal(default)]
    pub hide_password_form: Option<bool>,
    #[serde(default)]
    #[surreal(default)]
    pub updated_at: Option<Datetime>,
    /// Email of the admin who last changed it.
    #[serde(default)]
    #[surreal(default)]
    pub updated_by: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// The environment's `SIGNUP` (nobody has changed it in Settings, or it is pinned).
    Environment,
    /// An admin's choice in Settings.
    Settings,
}

impl Source {
    pub fn as_str(self) -> &'static str {
        match self {
            Source::Environment => "environment",
            Source::Settings => "settings",
        }
    }
}

/// The sign-up policy in force.
#[derive(Debug, Clone)]
pub struct Policy {
    pub mode: Mode,
    /// Normalized addresses; they decide anything only while `mode` is `Invite`.
    pub allowlist: Vec<String>,
    /// `SIGNUP_LOCKED`: the environment pins it.
    pub locked: bool,
    pub source: Source,
    /// The `SIGNUP` the environment starts from, whether or not it is in force.
    pub env_mode: Mode,
    /// The stored "hide the password form" choice (it takes effect only with single sign-on, see [`password_form_hidden`]).
    pub hide_password_form: bool,
    pub updated_at: Option<Datetime>,
    pub updated_by: Option<String>,
}

impl Policy {
    /// The allowlist as `routers::auth::signup_allowed` takes it.
    pub fn allowlist_csv(&self) -> String {
        self.allowlist.join(",")
    }
}

/// Environment plus what is stored. Pure, so every combination is a unit test.
pub fn resolve(env: &EnvPolicy, stored: &Stored) -> Policy {
    let stored_mode = stored.signup_mode.as_deref().and_then(Mode::parse);
    let in_force = !env.locked && stored_mode.is_some();
    let (mode, allowlist, source) = match stored_mode {
        Some(m) if in_force => {
            // an allowlist never saved keeps the environment's, so choosing `invite` first does not empty it
            let list = stored.signup_allowlist.clone().unwrap_or_else(|| env.allowlist.clone());
            (m, list, Source::Settings)
        }
        _ => (env.mode, env.allowlist.clone(), Source::Environment),
    };
    Policy {
        mode,
        allowlist,
        locked: env.locked,
        source,
        env_mode: env.mode,
        hide_password_form: stored.hide_password_form.unwrap_or(false),
        updated_at: stored.updated_at,
        updated_by: stored.updated_by.clone(),
    }
}

pub async fn read_stored(control: &ControlDb) -> AppResult<Stored> {
    let row: Option<Stored> = store::control::INSTANCE_SIGNUP_GET.on(control).await?.take(0)?;
    Ok(row.unwrap_or_default())
}

/// The sign-up policy in force right now.
pub async fn policy(control: &ControlDb) -> AppResult<Policy> {
    Ok(resolve(&EnvPolicy::from_process_env(), &read_stored(control).await?))
}

/// `SHOW_PASSWORD_FORM=1`: the operator's way to show the password form again, whatever Settings says.
pub fn password_form_forced() -> bool {
    std::env::var("SHOW_PASSWORD_FORM").is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on"))
}

/// Whether the login and register pages leave the password form out. Never without single sign-on to use instead,
/// and never while `SHOW_PASSWORD_FORM` is set.
pub fn password_form_hidden(policy: &Policy, sso_configured: bool) -> bool {
    policy.hide_password_form && sso_configured && !password_form_forced()
}

/// What the address bar of the login page may say about a rule: kept here so the API and the docs name one thing.
pub const PASSWORD_QUERY: &str = "password=1";

pub async fn save(control: &ControlDb, mode: Option<Mode>, allowlist: Option<&[String]>, hide_password_form: Option<bool>, by: &surrealdb::types::RecordId) -> AppResult<()> {
    store::control::INSTANCE_SIGNUP_SET
        .on(control)
        .bind(("mode", mode.map(|m| m.as_str().to_string())))
        .bind(("allowlist", allowlist.map(<[String]>::to_vec)))
        .bind(("hide", hide_password_form))
        .bind(("by", by.clone()))
        .await?
        .check()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(pairs: &[(&str, &str)]) -> EnvPolicy {
        EnvPolicy::from_vars(|k| pairs.iter().find(|(n, _)| *n == k).map(|(_, v)| v.to_string()))
    }

    fn stored(mode: Option<&str>, list: Option<&[&str]>, hide: Option<bool>) -> Stored {
        Stored { signup_mode: mode.map(String::from), signup_allowlist: list.map(|l| l.iter().map(|s| s.to_string()).collect()), hide_password_form: hide, ..Default::default() }
    }

    #[test]
    fn the_environment_is_the_starting_value() {
        let p = resolve(&env(&[]), &Stored::default());
        assert_eq!((p.mode, p.source, p.locked), (Mode::Open, Source::Environment, false), "unset SIGNUP is open, as it always was");
        let p = resolve(&env(&[("SIGNUP", "invite"), ("SIGNUP_ALLOWLIST", " A@x.com, b@x.com,A@X.com")]), &Stored::default());
        assert_eq!((p.mode, p.allowlist.clone()), (Mode::Invite, vec!["a@x.com".to_string(), "b@x.com".to_string()]));
        assert_eq!(resolve(&env(&[("SIGNUP", "Closed ")]), &Stored::default()).mode, Mode::Closed);
        assert_eq!(resolve(&env(&[("SIGNUP", "clsoed")]), &Stored::default()).mode, Mode::Closed, "a typo closes");
    }

    #[test]
    fn a_saved_choice_wins_over_the_starting_value() {
        let e = env(&[("SIGNUP", "open")]);
        let p = resolve(&e, &stored(Some("closed"), None, None));
        assert_eq!((p.mode, p.source, p.env_mode), (Mode::Closed, Source::Settings, Mode::Open));
        let p = resolve(&e, &stored(Some("invite"), Some(&["new@x.com"]), None));
        assert_eq!((p.mode, p.allowlist), (Mode::Invite, vec!["new@x.com".to_string()]));
        // a mode saved with no list keeps the environment's list
        let e = env(&[("SIGNUP", "closed"), ("SIGNUP_ALLOWLIST", "env@x.com")]);
        assert_eq!(resolve(&e, &stored(Some("invite"), None, None)).allowlist, vec!["env@x.com".to_string()]);
        // an unreadable saved mode is no choice at all
        assert_eq!(resolve(&e, &stored(Some("sometimes"), None, None)).source, Source::Environment);
    }

    #[test]
    fn the_pin_ignores_what_is_saved_and_a_mistyped_pin_still_pins() {
        for v in ["1", "true", "YES", "on", "pinned", "locked", "2"] {
            let p = resolve(&env(&[("SIGNUP", "closed"), ("SIGNUP_LOCKED", v)]), &stored(Some("open"), None, None));
            assert_eq!((p.mode, p.locked, p.source), (Mode::Closed, true, Source::Environment), "{v}");
        }
        for v in ["", "0", "false", "No", "off", " "] {
            let p = resolve(&env(&[("SIGNUP", "closed"), ("SIGNUP_LOCKED", v)]), &stored(Some("open"), None, None));
            assert_eq!((p.mode, p.locked), (Mode::Open, false), "{v:?}");
        }
    }

    #[test]
    fn the_password_form_hides_only_with_single_sign_on_and_no_override() {
        let hidden = resolve(&env(&[]), &stored(None, None, Some(true)));
        assert!(password_form_hidden(&hidden, true));
        assert!(!password_form_hidden(&hidden, false), "no provider configured: the form stays");
        assert!(!password_form_hidden(&resolve(&env(&[]), &Stored::default()), true), "off unless chosen");
    }

    #[test]
    fn modes_parse_strictly_for_the_api() {
        assert_eq!(Mode::parse("open"), Some(Mode::Open));
        for bad in ["", "OPEN", " open", "yes", "close", "invite-only"] {
            assert_eq!(Mode::parse(bad), None, "{bad:?}");
        }
    }
}
