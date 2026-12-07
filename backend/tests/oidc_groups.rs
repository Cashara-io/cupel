//! `OIDC_ADMIN_GROUPS` (#277): the provider's groups decide who is an instance admin, end to end through the real
//! router and the mock provider. Every refusal and the "unset means unchanged" case are here.

mod common;
#[path = "common/oidc_keys.rs"]
mod keys;

#[path = "common/oidc_idp.rs"]
mod idp;

use idp::*;

fn groups_of(g: Value) -> Behavior {
    Behavior { sub: "bob-sub".into(), email: Some("bob@example.test".into()), extra: vec![("groups".into(), g)], ..Default::default() }
}

fn bob_with(app: &App, g: Value) {
    app.idp.behave(groups_of(g));
}

async fn app_admin_groups() -> App {
    app_custom(AuthMode::Oidc, |o| o.admin_groups = vec!["infrastructure".into(), "lead".into()]).await
}

/// Alice (the install's first account, an admin) and bob (a plain member who signed in once, in no groups).
async fn world(app: &App) -> (String, String) {
    let alice = expect_signed_in(&app.sign_in().await);
    bob_with(app, json!([]));
    let bob = expect_signed_in(&app.sign_in().await);
    (alice, bob)
}

async fn bob_row(app: &App) -> (bool, Option<String>, Option<bool>) {
    let user = models_user::user_by_email(&app.state.control, "bob@example.test").await.unwrap().unwrap();
    let mut res = app.state.control.test_raw().query("SELECT admin, admin_source FROM user WHERE id = $id").bind(("id", user.id.clone())).await.unwrap();
    let rows: Vec<Value> = res.take(0).unwrap();
    let is_admin = eunomia_backend::authz::is_admin(&app.state.control, &user).await.unwrap();
    (is_admin, rows[0]["admin_source"].as_str().map(String::from), rows[0]["admin"].as_bool())
}

async fn admin_events(app: &App) -> Vec<Value> {
    let mut res = app
        .state
        .control
        .test_raw()
        .query("SELECT action, outcome, actor_kind, actor_id, detail FROM audit_event WHERE action IN ['admin.grant', 'admin.revoke'] ORDER BY created_at")
        .await
        .unwrap();
    res.take(0).unwrap()
}

#[tokio::test]
async fn a_listed_group_makes_an_admin_and_leaving_it_takes_the_flag_back() {
    let app = app_admin_groups().await;
    let (alice, bob) = world(&app).await;
    assert_eq!(bob_row(&app).await, (false, None, None), "in no group: a plain member");

    bob_with(&app, json!(["students", "infrastructure"]));
    expect_signed_in(&app.sign_in().await);
    assert_eq!(bob_row(&app).await, (true, Some("group".into()), Some(true)));
    // the admin screens agree, and say why
    let (_, me) = app.get_as(&bob, "/api/auth/me").await;
    assert_eq!(me["is_admin"], true, "{me}");
    let (_, people) = app.get_as(&alice, "/api/admin/people").await;
    let row = people["people"].as_array().unwrap().iter().find(|p| p["email"] == "bob@example.test").unwrap();
    assert_eq!((row["admin"].as_str(), row["role"].as_str()), (Some("group"), Some("admin")), "{row}");

    // the ledger names the rule as the actor and the group
    let events = admin_events(&app).await;
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!((events[0]["action"].as_str(), events[0]["outcome"].as_str(), events[0]["actor_kind"].as_str()), (Some("admin.grant"), Some("ok"), Some("system")));
    assert_eq!(events[0]["actor_id"], "oidc-admin-groups");
    assert!(events[0]["detail"].as_str().unwrap().contains("group=infrastructure"), "{events:?}");

    // signing in again in the same groups changes and records nothing
    expect_signed_in(&app.sign_in().await);
    assert_eq!(admin_events(&app).await.len(), 1);

    // leaves every listed group: the flag goes
    bob_with(&app, json!(["students"]));
    expect_signed_in(&app.sign_in().await);
    assert_eq!(bob_row(&app).await, (false, None, None));
    let events = admin_events(&app).await;
    assert_eq!(events.len(), 2, "{events:?}");
    assert_eq!((events[1]["action"].as_str(), events[1]["outcome"].as_str()), (Some("admin.revoke"), Some("ok")));
    assert!(events[1]["detail"].as_str().unwrap().contains("group_left"), "{events:?}");
}

#[tokio::test]
async fn unset_means_groups_change_nothing() {
    // no OIDC_ADMIN_GROUPS: a groups claim is ignored, nothing is asked for and nothing is recorded
    let app = app(AuthMode::Oidc).await;
    let (_alice, _bob) = world(&app).await;
    bob_with(&app, json!(["infrastructure", "lead"]));
    expect_signed_in(&app.sign_in().await);
    assert_eq!(bob_row(&app).await, (false, None, None));
    assert!(admin_events(&app).await.is_empty());
    assert_eq!(app.idp.inner.lock().unwrap().last_scope.as_deref(), Some("openid email profile"), "no groups scope unless a setting needs it");
}

#[tokio::test]
async fn a_hand_set_flag_is_never_touched_and_a_hand_grant_on_a_group_grant_survives_leaving() {
    let app = app_admin_groups().await;
    let (alice, _bob) = world(&app).await;
    let bob_id = models_user::user_by_email(&app.state.control, "bob@example.test").await.unwrap().unwrap().id.to_string();
    let path = format!("/api/admin/people/{bob_id}/admin");

    // made an admin by hand: no group sync takes it away, in or out of the groups
    let (status, _) = http(&app.router, "PUT", &path, Some(json!({"admin": true})), None, Some(&alice)).await.0;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(bob_row(&app).await, (true, Some("hand".into()), Some(true)));
    bob_with(&app, json!(["students"]));
    expect_signed_in(&app.sign_in().await);
    assert_eq!(bob_row(&app).await, (true, Some("hand".into()), Some(true)), "left alone");
    // joining a group puts a layer on top; leaving it again leaves the hand grant
    bob_with(&app, json!(["lead"]));
    expect_signed_in(&app.sign_in().await);
    assert_eq!(bob_row(&app).await, (true, Some("both".into()), Some(true)));
    bob_with(&app, json!([]));
    expect_signed_in(&app.sign_in().await);
    assert_eq!(bob_row(&app).await, (true, Some("hand".into()), Some(true)), "the hand grant survives");
    assert!(admin_events(&app).await.len() == 1, "only the hand grant was ever recorded as a change: {:?}", admin_events(&app).await);

    // the other order: a group grant first, then a hand grant on top
    http(&app.router, "PUT", &path, Some(json!({"admin": false})), None, Some(&alice)).await;
    assert_eq!(bob_row(&app).await, (false, None, None));
    bob_with(&app, json!(["lead"]));
    expect_signed_in(&app.sign_in().await);
    assert_eq!(bob_row(&app).await.1.as_deref(), Some("group"));
    let (status, _) = http(&app.router, "PUT", &path, Some(json!({"admin": true})), None, Some(&alice)).await.0;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(bob_row(&app).await.1.as_deref(), Some("both"));
    bob_with(&app, json!([]));
    expect_signed_in(&app.sign_in().await);
    assert_eq!(bob_row(&app).await, (true, Some("hand".into()), Some(true)));
}

#[tokio::test]
async fn people_cannot_take_a_group_flag_away_by_hand_but_can_remove_their_own_layer() {
    let app = app_admin_groups().await;
    let (alice, _bob) = world(&app).await;
    let bob_id = models_user::user_by_email(&app.state.control, "bob@example.test").await.unwrap().unwrap().id.to_string();
    let path = format!("/api/admin/people/{bob_id}/admin");
    bob_with(&app, json!(["lead"]));
    expect_signed_in(&app.sign_in().await);
    // a group-only admin: the toggle would be undone at their next sign-in, so it says so instead
    let (status, body) = http(&app.router, "PUT", &path, Some(json!({"admin": false})), None, Some(&alice)).await.0;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(body["detail"].as_str().unwrap_or_default().contains("group"), "{body}");
    assert_eq!(bob_row(&app).await.1.as_deref(), Some("group"));
    // with a hand grant on top, taking it away leaves the group's
    http(&app.router, "PUT", &path, Some(json!({"admin": true})), None, Some(&alice)).await;
    assert_eq!(bob_row(&app).await.1.as_deref(), Some("both"));
    let (status, _) = http(&app.router, "PUT", &path, Some(json!({"admin": false})), None, Some(&alice)).await.0;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(bob_row(&app).await, (true, Some("group".into()), Some(true)));
}

#[tokio::test]
async fn a_string_or_an_array_of_strings_is_read_and_other_items_are_ignored() {
    let app = app_admin_groups().await;
    world(&app).await;
    for (groups, why) in [(json!("lead"), "a single string is a group"), (json!(["x", "lead", 7, null, {"a": 1}]), "non-strings in the array are ignored")] {
        bob_with(&app, groups);
        expect_signed_in(&app.sign_in().await);
        assert!(bob_row(&app).await.0, "{why}");
        // out of the groups again, so the next case starts from no flag
        bob_with(&app, json!([]));
        expect_signed_in(&app.sign_in().await);
        assert!(!bob_row(&app).await.0);
    }
}

/// Each of these must leave a person who is in no admin group without the flag. (One account, one sign-in per
/// case, kept under the sign-in rate limit: nothing needs resetting because nothing is ever granted.)
#[tokio::test]
async fn anything_but_an_exact_group_name_grants_nothing() {
    let app = app_admin_groups().await;
    world(&app).await;
    let cases = [
        (json!(["Lead"]), "case-sensitive"),
        (json!([" lead"]), "exact"),
        (json!(["lead2", "infra", "infrastructure.old"]), "no prefix or substring match"),
        (json!("lead,infrastructure"), "a comma-joined string is one group name, not a list"),
        (json!(7), "a number is no group"),
        (json!({"lead": true}), "an object is no group"),
        (json!([["lead"]]), "nested arrays are ignored"),
        (Value::Null, "null is no group"),
        (json!(["x".repeat(300)]), "a very long name is dropped"),
    ];
    for (groups, why) in cases {
        bob_with(&app, groups);
        expect_signed_in(&app.sign_in().await);
        assert_eq!(bob_row(&app).await, (false, None, None), "{why}");
    }
}

#[tokio::test]
async fn a_custom_claim_name_is_used_and_the_default_one_is_then_ignored() {
    let app = app_custom(AuthMode::Oidc, |o| {
        o.admin_groups = vec!["lead".into()];
        o.groups_claim = "https://club.example/roles".into();
    })
    .await;
    world(&app).await;
    app.idp.behave(Behavior { extra: vec![("groups".into(), json!(["lead"]))], ..groups_of(json!([])) });
    expect_signed_in(&app.sign_in().await);
    assert!(!bob_row(&app).await.0, "the default claim name is not read when another is configured");
    app.idp.behave(Behavior { extra: vec![("https://club.example/roles".into(), json!(["lead"]))], ..groups_of(json!([])) });
    expect_signed_in(&app.sign_in().await);
    assert_eq!(bob_row(&app).await, (true, Some("group".into()), Some(true)));
}

#[tokio::test]
async fn groups_come_from_userinfo_when_the_id_token_has_none() {
    let app = app_admin_groups().await;
    world(&app).await;
    // no claim in the token at all
    app.idp.behave(Behavior { sub: "bob-sub".into(), email: Some("bob@example.test".into()), ..Default::default() });
    app.idp.inner.lock().unwrap().userinfo = Some(json!({"sub": "bob-sub", "groups": ["infrastructure"]}));
    expect_signed_in(&app.sign_in().await);
    assert_eq!(bob_row(&app).await.1.as_deref(), Some("group"));
    // userinfo for someone else is not read: the groups are then unknown and nothing changes
    app.idp.inner.lock().unwrap().userinfo = Some(json!({"sub": "mallory-sub", "groups": []}));
    expect_signed_in(&app.sign_in().await);
    assert_eq!(bob_row(&app).await.1.as_deref(), Some("group"), "unknown groups remove nothing");
    // userinfo that says nothing means in no groups
    app.idp.inner.lock().unwrap().userinfo = Some(json!({"sub": "bob-sub"}));
    expect_signed_in(&app.sign_in().await);
    assert_eq!(bob_row(&app).await, (false, None, None));
}

#[tokio::test]
async fn an_overage_pointer_means_unknown_so_nothing_changes() {
    let app = app_admin_groups().await;
    world(&app).await;
    bob_with(&app, json!(["lead"]));
    expect_signed_in(&app.sign_in().await);
    assert_eq!(bob_row(&app).await.1.as_deref(), Some("group"));
    // Entra sends `_claim_names` instead of a list that is too long: not "in no groups"
    app.idp.behave(Behavior { sub: "bob-sub".into(), email: Some("bob@example.test".into()), extra: vec![("_claim_names".into(), json!({"groups": "src1"}))], ..Default::default() });
    app.idp.inner.lock().unwrap().userinfo = None;
    expect_signed_in(&app.sign_in().await);
    assert_eq!(bob_row(&app).await.1.as_deref(), Some("group"), "kept");
}

#[tokio::test]
async fn the_last_admin_is_never_removed() {
    let app = app_admin_groups().await;
    let (_alice, _bob) = world(&app).await;
    bob_with(&app, json!(["lead"]));
    expect_signed_in(&app.sign_in().await);
    assert_eq!(bob_row(&app).await.1.as_deref(), Some("group"));
    // the first account (an admin whatever its flag) is suspended: bob is now the only admin left
    app.state.control.test_raw().query("UPDATE user SET suspended_at = time::now() WHERE email_lc = 'alice@example.test'").await.unwrap();
    bob_with(&app, json!([]));
    expect_signed_in(&app.sign_in().await);
    assert_eq!(bob_row(&app).await, (true, Some("group".into()), Some(true)), "kept: nobody else is left to administer");
    let events = admin_events(&app).await;
    let skipped = events.last().unwrap();
    assert_eq!((skipped["action"].as_str(), skipped["outcome"].as_str()), (Some("admin.revoke"), Some("validation.invalid")), "{events:?}");
    assert!(skipped["detail"].as_str().unwrap().contains("why=last_admin"), "{skipped}");
    // once another admin exists the removal goes through at the next sign-in
    app.state.control.test_raw().query("UPDATE user SET suspended_at = NONE WHERE email_lc = 'alice@example.test'").await.unwrap();
    expect_signed_in(&app.sign_in().await);
    assert_eq!(bob_row(&app).await, (false, None, None));
}

#[tokio::test]
async fn a_new_account_in_a_group_is_an_admin_from_its_first_sign_in() {
    let app = app_admin_groups().await;
    expect_signed_in(&app.sign_in().await);
    bob_with(&app, json!(["lead"]));
    expect_signed_in(&app.sign_in().await);
    assert_eq!(bob_row(&app).await, (true, Some("group".into()), Some(true)));
}

#[tokio::test]
async fn groups_of_an_unlinked_identity_decide_nothing() {
    // bob already has a password account; a provider sign-in for his address asks before linking, and the groups
    // that identity carries are not applied to an account it does not own yet
    let app = app_custom(AuthMode::Both, |o| o.admin_groups = vec!["lead".into()]).await;
    expect_signed_in(&app.sign_in().await);
    models_user::register_user_with(&app.state, "bob@example.test", PASSWORD, true).await.unwrap();
    bob_with(&app, json!(["lead"]));
    let landed = app.sign_in().await;
    assert!(landed.link.is_some(), "asked to link first: {}", landed.location);
    assert_eq!(bob_row(&app).await, (false, None, None));
    assert!(admin_events(&app).await.is_empty());
}

#[tokio::test]
async fn groups_scope_is_requested_only_when_a_setting_needs_it() {
    let app = app_admin_groups().await;
    expect_signed_in(&app.sign_in().await);
    // the default scopes come from `AuthConfig::from_vars`; the test settings fix them, so check the parsed form
    let cfg = |pairs: &[(&str, &str)]| {
        let pairs: Vec<(String, String)> = pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        eunomia_backend::oidc::AuthConfig::from_vars(move |k| pairs.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone()))
    };
    let base = [("AUTH_MODE", "oidc"), ("OIDC_ISSUER", "https://idp.example"), ("OIDC_CLIENT_ID", "x")];
    let with = |extra: &[(&str, &str)]| cfg(&[&base[..], extra].concat());
    assert_eq!(with(&[]).unwrap().oidc.unwrap().scopes, "openid email profile");
    let o = with(&[("OIDC_ADMIN_GROUPS", "infrastructure, lead ,")]).unwrap().oidc.unwrap();
    assert_eq!(o.scopes, "openid email profile groups");
    assert_eq!(o.admin_groups, vec!["infrastructure".to_string(), "lead".to_string()]);
    assert_eq!(o.groups_claim, "groups");
    // an explicit scope list is used as written
    assert_eq!(with(&[("OIDC_ADMIN_GROUPS", "lead"), ("OIDC_SCOPES", "openid email")]).unwrap().oidc.unwrap().scopes, "openid email");
    assert_eq!(with(&[("OIDC_ADMIN_GROUPS", "lead"), ("OIDC_GROUPS_CLAIM", "roles")]).unwrap().oidc.unwrap().groups_claim, "roles");
    // a setting that names no group is an error, never "nobody"
    assert!(with(&[("OIDC_ADMIN_GROUPS", " , ")]).is_err());
    assert!(with(&[("OIDC_ADMIN_GROUPS", &"g".repeat(300))]).is_err());
}
