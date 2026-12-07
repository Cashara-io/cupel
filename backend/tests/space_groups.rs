//! `OIDC_SPACE_GROUPS` (#278): the provider's groups put people into the organisation's shared spaces, end to end
//! through the real router and the mock provider. Who is added, who is never touched, what leaving a group
//! takes back, and the "unset means unchanged" case.

mod common;
#[path = "common/oidc_keys.rs"]
mod keys;

#[path = "common/oidc_idp.rs"]
mod idp;

use eunomia_backend::models_user::User;
use eunomia_backend::rid;
use eunomia_backend::vaults::service as vaults;
use idp::*;

fn bob_in(app: &App, groups: Value) {
    app.idp.behave(Behavior { sub: "bob-sub".into(), email: Some("bob@example.test".into()), extra: vec![("groups".into(), groups)], ..Default::default() });
}

async fn app_spaces() -> App {
    app_custom(AuthMode::Oidc, |o| o.space_groups = vec!["systems".into()]).await
}

async fn user(app: &App, email: &str) -> User {
    models_user::user_by_email(&app.state.control, email).await.unwrap().unwrap_or_else(|| panic!("no {email}"))
}

/// Alice (the install's first account, signed in, so her organisation exists) and bob (a plain member, in no groups).
async fn world(app: &App) -> (User, String, String) {
    let alice_cookie = expect_signed_in(&app.sign_in().await);
    bob_in(app, json!([]));
    let bob_cookie = expect_signed_in(&app.sign_in().await);
    (user(app, "alice@example.test").await, alice_cookie, bob_cookie)
}

async fn shared(app: &App, owner: &User, name: &str) -> String {
    let db = common::org_db(&app.state, owner).await;
    common::sys(vaults::create_vault(&db, &app.state.control, &owner.id, name, "org")).await.unwrap().id
}

/// `(space name, role, status, source)` for every shared space the person is in or invited to, sorted.
async fn held(app: &App, who: &User) -> Vec<(String, String, String, Option<String>)> {
    let db = common::org_db(&app.state, who).await;
    let mut res = db.test_raw().query("SELECT vault.name AS name, vault.kind AS kind, role, status, source FROM vault_member WHERE user = $u AND vault.kind = 'org'").bind(("u", who.id.clone())).await.unwrap();
    let rows: Vec<Value> = res.take(0).unwrap();
    let mut out: Vec<_> = rows.iter().map(|r| (r["name"].as_str().unwrap_or("").to_string(), r["role"].as_str().unwrap().to_string(), r["status"].as_str().unwrap().to_string(), r["source"].as_str().map(String::from))).collect();
    out.sort();
    out
}

/// What bob holds in shared spaces (`held` leaves personal spaces out).
async fn bob_shared(app: &App) -> Vec<(String, String, String, Option<String>)> {
    let bob = user(app, "bob@example.test").await;
    held(app, &bob).await
}

async fn events(app: &App) -> Vec<Value> {
    let mut res = app
        .state
        .control
        .test_raw()
        .query("SELECT action, outcome, actor_kind, actor_id, target, detail FROM audit_event WHERE action IN ['vault.group_add', 'vault.group_remove'] ORDER BY created_at")
        .await
        .unwrap();
    res.take(0).unwrap()
}

fn sorted<T: Ord>(mut v: Vec<T>) -> Vec<T> {
    v.sort();
    v
}

fn member_of(name: &str, source: Option<&str>) -> (String, String, String, Option<String>) {
    (name.to_string(), "member".to_string(), "active".to_string(), source.map(String::from))
}

#[tokio::test]
async fn a_listed_group_adds_the_person_to_every_shared_space_and_never_a_personal_one() {
    let app = app_spaces().await;
    let (alice, _alice_cookie, bob_cookie) = world(&app).await;
    shared(&app, &alice, "Systems").await;
    shared(&app, &alice, "Finance").await;
    assert!(bob_shared(&app).await.is_empty(), "in no group: nothing");

    bob_in(&app, json!(["students", "systems"]));
    expect_signed_in(&app.sign_in().await);
    assert_eq!(bob_shared(&app).await, [member_of("Finance", Some("group")), member_of("Systems", Some("group"))]);
    // alice's personal space was never offered to anyone
    let alice_held = held(&app, &alice).await;
    assert!(alice_held.iter().all(|(_, role, ..)| role == "owner"), "{alice_held:?}");
    let db = common::org_db(&app.state, &alice).await;
    let mut res = db.test_raw().query("SELECT count() FROM vault_member WHERE vault.kind = 'personal' GROUP ALL").await.unwrap();
    let rows: Vec<Value> = res.take(0).unwrap();
    assert_eq!(rows[0]["count"], 2, "one owner each for alice's and bob's personal space, nobody else: {rows:?}");

    // he sees them and uses them as a member: the spaces list, no invitation to answer
    let ((_, list), _) = common::http(&app.router, "GET", "/api/vaults", None, None, Some(&bob_cookie)).await;
    let names: Vec<&str> = list["results"].as_array().unwrap().iter().map(|v| v["name"].as_str().unwrap()).collect();
    assert!(names.contains(&"Systems") && names.contains(&"Finance"), "{list}");
    let ((_, invites), _) = common::http(&app.router, "GET", "/api/vaults/invitations", None, None, Some(&bob_cookie)).await;
    assert!(invites["results"].as_array().unwrap().is_empty(), "{invites}");

    // the ledger names the rule as the actor, the person and the group
    let ev = events(&app).await;
    assert_eq!(ev.len(), 2, "{ev:?}");
    for e in &ev {
        assert_eq!((e["action"].as_str(), e["outcome"].as_str(), e["actor_kind"].as_str(), e["actor_id"].as_str()), (Some("vault.group_add"), Some("ok"), Some("system"), Some("oidc-space-groups")), "{e}");
        let detail = e["detail"].as_str().unwrap();
        assert!(detail.contains("email=bob@example.test") && detail.contains("role=member") && detail.contains("group=systems"), "{e}");
    }

    // signing in again in the same group changes and records nothing
    expect_signed_in(&app.sign_in().await);
    assert_eq!(events(&app).await.len(), 2);

    // a space made since reaches him at his next sign-in, not before
    shared(&app, &alice, "Later").await;
    assert_eq!(bob_shared(&app).await.len(), 2);
    expect_signed_in(&app.sign_in().await);
    assert_eq!(bob_shared(&app).await.len(), 3);
}

#[tokio::test]
async fn leaving_the_group_takes_back_only_what_the_group_gave() {
    let app = app_spaces().await;
    let (alice, _alice_cookie, _bob) = world(&app).await;
    let by_group = shared(&app, &alice, "By group").await;
    let invited = shared(&app, &alice, "Invited").await;
    let by_hand = shared(&app, &alice, "By hand").await;
    let promoted = shared(&app, &alice, "Promoted").await;
    let db = common::org_db(&app.state, &alice).await;
    let control = &app.state.control;
    let bob = user(&app, "bob@example.test").await;

    // an invitation he accepted, one by hand and one left pending, all before any group holds him
    let invited_id = rid::parse(&invited).unwrap();
    common::sys(vaults::invite_member(&db, control, &alice.id, &invited_id, "bob@example.test", "member")).await.unwrap();
    common::sys(vaults::accept_invitation(&db, control, &bob.id, &invited_id)).await.unwrap();
    common::sys(vaults::add_member(&db, control, &alice, &rid::parse(&by_hand).unwrap(), "bob@example.test", "member")).await.unwrap();
    let pending = shared(&app, &alice, "Pending").await;
    common::sys(vaults::invite_member(&db, control, &alice.id, &rid::parse(&pending).unwrap(), "bob@example.test", "member")).await.unwrap();

    bob_in(&app, json!(["systems"]));
    expect_signed_in(&app.sign_in().await);
    let pending_row = ("Pending".to_string(), "member".to_string(), "pending".to_string(), None);
    assert_eq!(
        bob_shared(&app).await,
        sorted(vec![member_of("By group", Some("group")), member_of("By hand", None), member_of("Invited", None), member_of("Promoted", Some("group")), pending_row.clone()]),
        "the hand, invited and pending ones are exactly as they were; a pending invitation is left for him to answer"
    );

    // alice promotes him in one group-given space: that is now her decision, not the group's
    common::sys(vaults::set_member_role(&db, control, &alice.id, &rid::parse(&promoted).unwrap(), "bob@example.test", "owner")).await.unwrap();
    assert!(bob_shared(&app).await.contains(&("Promoted".into(), "owner".into(), "active".into(), None)), "the promotion cleared the group mark");

    // he leaves the group
    bob_in(&app, json!(["students"]));
    expect_signed_in(&app.sign_in().await);
    assert_eq!(
        bob_shared(&app).await,
        sorted(vec![member_of("By hand", None), member_of("Invited", None), pending_row, ("Promoted".to_string(), "owner".to_string(), "active".to_string(), None)]),
        "only the plain group membership went"
    );
    let ev = events(&app).await;
    let removed: Vec<&Value> = ev.iter().filter(|e| e["action"] == "vault.group_remove").collect();
    assert_eq!(removed.len(), 1, "{ev:?}");
    assert_eq!((removed[0]["actor_id"].as_str(), removed[0]["outcome"].as_str()), (Some("oidc-space-groups"), Some("ok")));
    assert_eq!(removed[0]["target"].as_str(), Some(by_group.as_str()));
    assert!(removed[0]["detail"].as_str().unwrap().contains("email=bob@example.test"));

    // he is a plain member of nothing the group gave, and rejoining the group brings it back
    bob_in(&app, json!(["systems"]));
    expect_signed_in(&app.sign_in().await);
    assert!(bob_shared(&app).await.contains(&member_of("By group", Some("group"))));
}

#[tokio::test]
async fn unset_means_groups_change_nothing() {
    // no OIDC_SPACE_GROUPS: a groups claim is ignored, nothing is asked for and nothing is recorded
    let app = app(AuthMode::Oidc).await;
    let (alice, _alice_cookie, _bob) = world(&app).await;
    shared(&app, &alice, "Systems").await;
    bob_in(&app, json!(["systems", "everyone"]));
    expect_signed_in(&app.sign_in().await);
    assert!(bob_shared(&app).await.is_empty());
    assert!(events(&app).await.is_empty());
    assert_eq!(app.idp.inner.lock().unwrap().last_scope.as_deref(), Some("openid email profile"), "no groups scope unless a setting needs it");
}

#[tokio::test]
async fn unlisted_or_unknown_groups_change_nothing_and_an_absent_claim_means_none() {
    let app = app_spaces().await;
    let (alice, _alice_cookie, _bob) = world(&app).await;
    shared(&app, &alice, "Systems").await;
    // other groups, and a name that only looks like the listed one: the match is exact and case-sensitive
    for g in [json!(["everyone", "engineering"]), json!(["Systems", "systems "]), json!(["system"])] {
        bob_in(&app, g);
        expect_signed_in(&app.sign_in().await);
        assert!(bob_shared(&app).await.is_empty());
    }
    assert!(events(&app).await.is_empty());

    // in the group once, then the provider sends an overage pointer instead of the list (Entra, too many groups):
    // that is "unknown", not "in no groups", so nothing the group gave is taken back
    bob_in(&app, json!(["systems"]));
    expect_signed_in(&app.sign_in().await);
    assert_eq!(bob_shared(&app).await.len(), 1);
    app.idp.behave(Behavior { sub: "bob-sub".into(), email: Some("bob@example.test".into()), extra: vec![("_claim_names".into(), json!({"groups": "src1"}))], ..Default::default() });
    expect_signed_in(&app.sign_in().await);
    assert_eq!(bob_shared(&app).await.len(), 1, "an unknown reading removes nothing");
    // no claim in the ID token and a userinfo answer that can't be trusted (the mock's default names no subject) is
    // unknown too
    app.idp.behave(Behavior { sub: "bob-sub".into(), email: Some("bob@example.test".into()), ..Default::default() });
    expect_signed_in(&app.sign_in().await);
    assert_eq!(bob_shared(&app).await.len(), 1);
    assert_eq!(events(&app).await.len(), 1, "only the one add");

    // no claim in the ID token, and userinfo answers for him without one either: he is in no groups
    app.idp.inner.lock().unwrap().userinfo = Some(json!({ "sub": "bob-sub" }));
    expect_signed_in(&app.sign_in().await);
    assert!(bob_shared(&app).await.is_empty(), "an absent claim means in no groups");
    assert_eq!(events(&app).await.len(), 2, "the add and its removal");
}

#[tokio::test]
async fn a_suspended_account_gets_nothing_and_another_organisations_spaces_are_never_touched() {
    let app = app_spaces().await;
    let (alice, alice_cookie, _bob) = world(&app).await;
    shared(&app, &alice, "Systems").await;
    // another organisation on the same install, with a shared space of its own
    let carol = common::register_personal(&app.state, "carol@elsewhere.test").await;
    let carol_db = common::org_db(&app.state, &carol).await;
    common::sys(vaults::create_vault(&carol_db, &app.state.control, &carol.id, "Elsewhere", "org")).await.unwrap();
    let bob = user(&app, "bob@example.test").await;

    // suspended before he signs in again: no sign-in, so no group is applied
    let path = format!("/api/admin/people/{}/suspended", bob.id.to_string());
    let ((status, _), _) = common::http(&app.router, "PUT", &path, Some(json!({ "suspended": true })), None, Some(&alice_cookie)).await;
    assert_eq!(status, StatusCode::OK);
    bob_in(&app, json!(["systems"]));
    let landed = app.sign_in().await;
    assert!(landed.session.is_none(), "a suspended account does not sign in");
    assert!(held(&app, &bob).await.is_empty());
    let ((status, _), _) = common::http(&app.router, "PUT", &path, Some(json!({ "suspended": false })), None, Some(&alice_cookie)).await;
    assert_eq!(status, StatusCode::OK);

    // restored and in the group: his own organisation's spaces only
    expect_signed_in(&app.sign_in().await);
    assert_eq!(bob_shared(&app).await, [member_of("Systems", Some("group"))]);
    let mut res = carol_db.test_raw().query("SELECT count() FROM vault_member WHERE vault.name = 'Elsewhere' GROUP ALL").await.unwrap();
    let rows: Vec<Value> = res.take(0).unwrap();
    assert_eq!(rows[0]["count"], 1, "only carol is in her space: {rows:?}");
    assert!(held(&app, &bob).await.iter().all(|(name, ..)| name != "Elsewhere"));
}
