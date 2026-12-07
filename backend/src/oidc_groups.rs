//! What a provider sign-in does with the person's groups (`routers/oidc.rs` calls [`apply`] after it has mapped the
//! verified identity to an account). Off unless `OIDC_ADMIN_GROUPS` is set: with it unset nothing here reads a
//! claim, writes a flag or records an event.
//!
//! **Instance admin (`OIDC_ADMIN_GROUPS`).** On every sign-in the `user.admin` flag follows the groups:
//! granted while the person is in a listed group, taken back when they are in none. `user.admin_source`
//! (`migrations/control/0018`) records how the flag was granted, so the sync only ever removes what it granted:
//!
//! | admin_source | meaning                                  | leaves the groups  | joins a group |
//! |--------------|------------------------------------------|--------------------|---------------|
//! | none / hand  | made an admin in Settings > People       | untouched          | `both`        |
//! | group        | granted by a group                       | flag removed       | untouched     |
//! | both         | by hand, and a group grants it as well   | becomes `hand`     | untouched     |
//!
//! Never touched: the first account and listed operators (always admins already), a suspended account, and the
//! last remaining admin of the organisation: that removal is skipped, logged and audited. A sign-in whose
//! groups are not known (the provider sent a pointer instead of the list, or userinfo could not be read) changes
//! nothing; one whose claim is simply absent means "in no groups", which is how providers say it.
//! Every change is audited like a manual one (`admin.grant`, `admin.revoke`), by `system` actor `oidc-admin-groups`,
//! naming the group.

use serde::Deserialize;
use surrealdb::types::{Datetime, SurrealValue};

use crate::audit::{self, Event};
use crate::authz::Actor;
use crate::models_user::User;
use crate::oidc::{GroupsClaim, OidcConfig};
use crate::rid::RecordIdExt;
use crate::state::AppState;
use crate::store;

/// The actor the ledger names for what a group rule did.
pub fn actor() -> Actor {
    Actor { kind: "system", id: "oidc-admin-groups".into() }
}

/// What the sync does to one account's admin flag.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Nothing,
    /// Write the flag with this `admin_source`.
    Grant(&'static str),
    /// Take a group-granted flag away.
    Revoke,
    /// Keep the flag, drop the group layer: `both` becomes `hand`.
    DropLayer,
}

/// The one decision, from whether the person is in an admin group and how their flag stands.
pub fn decide(in_group: bool, admin: Option<bool>, source: Option<&str>) -> Step {
    let flagged = admin == Some(true);
    match (in_group, flagged, source) {
        // in a group, flagged, and a group already holds it up
        (true, true, Some("group" | "both")) => Step::Nothing,
        // flagged by hand (or before sources were recorded): the group layer goes on top, so leaving the group keeps it
        (true, true, _) => Step::Grant("both"),
        (true, false, _) => Step::Grant("group"),
        (false, true, Some("group")) => Step::Revoke,
        (false, _, Some("both")) => Step::DropLayer,
        (false, ..) => Step::Nothing,
    }
}

/// The groups of `groups` that `admin_groups` lists, exact and case-sensitive.
pub fn matched<'a>(admin_groups: &'a [String], groups: &[String]) -> Vec<&'a str> {
    admin_groups.iter().filter(|g| groups.iter().any(|x| x == *g)).map(String::as_str).collect()
}

#[derive(Debug, Deserialize, SurrealValue)]
struct AdminState {
    #[serde(default)]
    #[surreal(default)]
    admin: Option<bool>,
    #[serde(default)]
    #[surreal(default)]
    admin_source: Option<String>,
    #[serde(default)]
    #[surreal(default)]
    suspended_at: Option<Datetime>,
    #[serde(default)]
    #[surreal(default)]
    email_lc: Option<String>,
}

/// Applies the group rules to the account that just signed in. Never fails the sign-in: a problem is logged and the
/// account stays as it was.
pub async fn apply(state: &AppState, cfg: &OidcConfig, user: &User, groups: &GroupsClaim) {
    if !cfg.groups_wanted() {
        return;
    }
    let Some(known) = groups.known() else {
        tracing::info!("the provider did not send the person's groups (too many to list inline, or userinfo could not be read): group rules skipped for this sign-in");
        return;
    };
    if !cfg.admin_groups.is_empty()
        && let Err(e) = sync_admin(state, cfg, user, known).await
    {
        tracing::warn!(error = %e.message, "OIDC admin group sync failed; the admin flag was left as it was");
    }
}

fn operators() -> Vec<String> {
    std::env::var("EUNOMIA_ADMIN_EMAILS").unwrap_or_default().split(',').map(crate::models_user::normalize_email).filter(|e| !e.is_empty()).collect()
}

async fn sync_admin(state: &AppState, cfg: &OidcConfig, user: &User, groups: &[String]) -> crate::error::AppResult<()> {
    let db = &state.control;
    let Some(row) = store::control::USER_ADMIN_STATE.on(db).bind(("id", user.id.clone())).await?.take::<Vec<AdminState>>(0)?.into_iter().next() else {
        return Ok(());
    };
    // an operator or the first account is an admin whatever the flag says; a suspended account is an operator's to settle
    if row.suspended_at.is_some() || crate::authz::is_instance_operator(db, user).await? {
        return Ok(());
    }
    let hit = matched(&cfg.admin_groups, groups);
    let step = decide(!hit.is_empty(), row.admin, row.admin_source.as_deref());
    let target = user.id.to_string();
    let rec = |action: &'static str, outcome: &str, detail: String| {
        let outcome = outcome.to_string();
        let target = target.clone();
        async move { audit::record(db, Event { user: Some(&user.id), actor: &actor(), action, target: &target, outcome: &outcome, detail: &detail }).await }
    };
    match step {
        Step::Nothing => {}
        Step::Grant(to) => {
            let applied = !store::control::USER_ADMIN_GROUP_GRANT
                .on(db)
                .bind(("id", user.id.clone()))
                .bind(("admin", row.admin))
                .bind(("from", row.admin_source.clone()))
                .bind(("to", to.to_string()))
                .await?
                .take::<Vec<serde_json::Value>>(0)?
                .is_empty();
            // a group on top of a hand grant changes no one's rights: no event
            if applied && row.admin != Some(true) {
                rec("admin.grant", "ok", format!("email={} group={}", user.email, hit.join(", "))).await;
            }
        }
        Step::DropLayer => {
            store::control::USER_ADMIN_GROUP_DROP_LAYER.on(db).bind(("id", user.id.clone())).await?.check()?;
        }
        Step::Revoke => {
            let creator = crate::capsules::first_user(db).await?;
            let done = crate::tx::with_retry(|| async {
                let mut res = store::control::USER_ADMIN_GROUP_REVOKE
                    .on(db)
                    .bind(("id", user.id.clone()))
                    .bind(("org", user.org.record()))
                    .bind(("creator", creator.clone()))
                    .bind(("operators", operators()))
                    .await?
                    .check()?;
                res.take::<Vec<serde_json::Value>>(store::control::USER_ADMIN_GROUP_REVOKE.slot)
            })
            .await;
            match done {
                Ok(rows) if !rows.is_empty() => rec("admin.revoke", "ok", format!("email={} group_left=true", user.email)).await,
                Ok(_) => {}
                Err(e) if e.to_string().contains("last_admin") => {
                    tracing::warn!("the group rules would take admin rights from the last admin of the organisation; skipped");
                    rec("admin.revoke", "validation.invalid", format!("email={} why=last_admin", user.email)).await;
                }
                Err(e) => return Err(e.into()),
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_flag_follows_the_groups_and_keeps_a_hand_grant() {
        use Step::*;
        // joins a group
        assert_eq!(decide(true, None, None), Grant("group"));
        assert_eq!(decide(true, Some(true), Some("hand")), Grant("both"), "a group on top of a hand grant");
        assert_eq!(decide(true, Some(true), None), Grant("both"), "an admin from before sources were recorded is a hand grant");
        assert_eq!(decide(true, Some(true), Some("group")), Nothing);
        assert_eq!(decide(true, Some(true), Some("both")), Nothing);
        // leaves the groups
        assert_eq!(decide(false, Some(true), Some("group")), Revoke);
        assert_eq!(decide(false, Some(true), Some("both")), DropLayer, "the hand grant stays");
        assert_eq!(decide(false, Some(true), Some("hand")), Nothing, "a hand-set flag is never touched");
        assert_eq!(decide(false, Some(true), None), Nothing, "an old hand-set flag is never touched");
        assert_eq!(decide(false, None, None), Nothing);
    }

    #[test]
    fn groups_match_exactly() {
        let admin = vec!["infrastructure".to_string(), "lead".to_string()];
        let has = |g: &[&str]| matched(&admin, &g.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert_eq!(has(&["lead", "x"]), vec!["lead"]);
        assert!(has(&["Lead"]).is_empty(), "case matters");
        assert!(has(&["infrastructure "]).is_empty(), "no trimming of what the provider sent");
        assert!(has(&["infra"]).is_empty(), "no prefix match");
        assert!(has(&[]).is_empty());
    }
}
