//! Adding someone to a shared space directly (#278, option 3): `POST /api/vaults/{id}/direct-members` and the
//! `vault_add_member` tool. Who may, who may not, every refusal, what it leaves in the audit log, and that another
//! organisation's spaces and people cannot be reached or probed.

mod common;

use axum::http::StatusCode;
use common::{TestApp, PASSWORD};
use eunomia_backend::models_user::create_api_token_with;
use eunomia_backend::rid::RecordIdExt;
use eunomia_backend::scopes;
use serde_json::{json, Value};

async fn login(app: &TestApp, email: &str) -> String {
    let (_, set_cookie) = common::http(&app.router, "POST", "/api/auth/login", Some(json!({ "email": email, "password": PASSWORD })), None, None).await;
    set_cookie.expect("login sets a cookie").split(';').next().unwrap().to_string()
}

async fn call(app: &TestApp, cookie: &str, method: &str, path: &str, body: Option<Value>) -> (StatusCode, Value) {
    common::http(&app.router, method, path, body, None, Some(cookie)).await.0
}

async fn add(app: &TestApp, cookie: &str, vault: &str, email: &str, role: Option<&str>) -> (StatusCode, Value) {
    let mut body = json!({ "email": email });
    if let Some(r) = role {
        body["role"] = json!(r);
    }
    call(app, cookie, "POST", &format!("/api/vaults/{vault}/direct-members"), Some(body)).await
}

fn code(v: &Value) -> Option<&str> {
    v["code"].as_str()
}

/// A shared space the first account owns.
async fn shared_space(app: &TestApp, name: &str) -> String {
    let v = app.tool("vault_create", json!({ "name": name, "kind": "org" })).await;
    v["id"].as_str().unwrap().to_string()
}

async fn members(app: &TestApp, cookie: &str, vault: &str) -> Vec<(String, String)> {
    let (status, body) = call(app, cookie, "GET", &format!("/api/vaults/{vault}/members"), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let mut out: Vec<(String, String)> = body["results"].as_array().unwrap().iter().map(|m| (m["email"].as_str().unwrap().to_string(), m["role"].as_str().unwrap().to_string())).collect();
    out.sort();
    out
}

#[tokio::test]
async fn an_owner_adds_an_existing_colleague_who_is_a_member_at_once() {
    let app = TestApp::new().await;
    let owner = app.session_cookie().await;
    let bob = common::register(&app.state, "bob@example.com").await;
    let space = shared_space(&app, "Systems").await;

    let (status, body) = add(&app, &owner, &space, "Bob@Example.com", None).await;
    assert_eq!((status, body["email"].as_str(), body["role"].as_str()), (StatusCode::OK, Some("bob@example.com"), Some("member")), "{body}");
    assert_eq!(members(&app, &owner, &space).await, [("bob@example.com".to_string(), "member".to_string()), ("tester@example.com".to_string(), "owner".to_string())]);

    // bob sees and uses it without accepting anything
    let bob_cookie = login(&app, &bob.email).await;
    let (_, mine) = call(&app, &bob_cookie, "GET", "/api/vaults", None).await;
    assert!(mine["results"].as_array().unwrap().iter().any(|v| v["id"] == space.as_str() && v["role"] == "member"), "{mine}");
    let (_, invites) = call(&app, &bob_cookie, "GET", "/api/vaults/invitations", None).await;
    assert!(invites["results"].as_array().unwrap().is_empty(), "no invitation was made: {invites}");
    // a member can read the space's people but not add anyone
    assert_eq!(members(&app, &bob_cookie, &space).await.len(), 2);

    // the audit log says what happened, in words
    let (_, page) = call(&app, &owner, "GET", "/api/admin/audit?category=spaces", None).await;
    let summaries: Vec<&str> = page["results"].as_array().unwrap().iter().map(|r| r["summary"].as_str().unwrap()).collect();
    assert!(summaries.contains(&"Added bob@example.com to Systems"), "{summaries:?}");

    // an owner may choose the owner role
    let carol = common::register(&app.state, "carol@example.com").await;
    let (status, body) = add(&app, &owner, &space, &carol.email, Some("owner")).await;
    assert_eq!((status, body["role"].as_str()), (StatusCode::OK, Some("owner")), "{body}");
}

#[tokio::test]
async fn every_refusal_leaves_the_space_as_it_was() {
    let app = TestApp::new().await;
    let owner = app.session_cookie().await;
    let bob = common::register(&app.state, "bob@example.com").await;
    let dan = common::register(&app.state, "dan@example.com").await;
    let space = shared_space(&app, "Systems").await;
    let personal = app.tool("vault_list", json!({})).await["results"].as_array().unwrap().iter().find(|v| v["kind"] == "personal").unwrap()["id"].as_str().unwrap().to_string();
    let before = members(&app, &owner, &space).await;

    // a personal space is private
    let (status, body) = add(&app, &owner, &personal, &bob.email, None).await;
    assert_eq!((status, code(&body)), (StatusCode::BAD_REQUEST, Some("validation.invalid")), "{body}");
    assert!(body["detail"].to_string().contains("personal"), "{body}");
    assert_eq!(members(&app, &owner, &personal).await.len(), 1);

    // no such account, an address in another organisation looks the same, a role that does not exist
    let (status, body) = add(&app, &owner, &space, "nobody@example.com", None).await;
    assert_eq!((status, code(&body)), (StatusCode::BAD_REQUEST, Some("validation.invalid")), "{body}");
    let (status, _) = add(&app, &owner, &space, &bob.email, Some("admin")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = add(&app, &owner, &space, &bob.email, Some("")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // already a member, already invited
    let (status, _) = add(&app, &owner, &space, "tester@example.com", None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "the owner is already in");
    let (status, _) = call(&app, &owner, "POST", &format!("/api/vaults/{space}/members"), Some(json!({ "email": dan.email }))).await;
    assert_eq!(status, StatusCode::OK);
    let (status, body) = add(&app, &owner, &space, &dan.email, None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(body["detail"].to_string().contains("pending invite"), "an invitation is not silently turned into a membership: {body}");
    assert_eq!(members(&app, &owner, &space).await.iter().filter(|(e, _)| e == "dan@example.com").count(), 0, "still only invited: the members list shows who has joined");

    // a suspended account cannot be added
    let (status, _) = call(&app, &owner, "PUT", &format!("/api/admin/people/{}/suspended", bob.id.to_string()), Some(json!({ "suspended": true }))).await;
    assert_eq!(status, StatusCode::OK);
    let (status, body) = add(&app, &owner, &space, &bob.email, None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(body["detail"].to_string().contains("suspended"), "{body}");

    // a space that does not exist
    let (status, body) = add(&app, &owner, "vault:doesnotexist", "dan@example.com", None).await;
    assert!(matches!(status, StatusCode::NOT_FOUND | StatusCode::FORBIDDEN), "{status} {body}");
    let (status, _) = add(&app, &owner, "not-a-vault", "dan@example.com", None).await;
    assert!(matches!(status, StatusCode::BAD_REQUEST | StatusCode::NOT_FOUND), "{status}");
    // no credential
    let ((status, _), _) = common::http(&app.router, "POST", &format!("/api/vaults/{space}/direct-members"), Some(json!({ "email": "dan@example.com" })), None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let now: Vec<_> = members(&app, &owner, &space).await.into_iter().filter(|(e, _)| e != "dan@example.com").collect();
    assert_eq!(now, before, "nothing was added by any of those");
}

#[tokio::test]
async fn a_plain_member_cannot_add_anyone_and_neither_can_a_stranger() {
    let app = TestApp::new().await;
    let owner = app.session_cookie().await;
    let bob = common::register(&app.state, "bob@example.com").await;
    let carol = common::register(&app.state, "carol@example.com").await;
    let dan = common::register(&app.state, "dan@example.com").await;
    let space = shared_space(&app, "Systems").await;
    assert_eq!(add(&app, &owner, &space, &bob.email, None).await.0, StatusCode::OK);

    // bob is a member, not an owner and not an admin of the organisation
    let bob_cookie = login(&app, &bob.email).await;
    let (status, body) = add(&app, &bob_cookie, &space, &dan.email, None).await;
    assert_eq!((status, code(&body)), (StatusCode::FORBIDDEN, Some("vault.forbidden")), "{body}");
    // carol is in the organisation but not in the space
    let carol_cookie = login(&app, &carol.email).await;
    let (status, body) = add(&app, &carol_cookie, &space, &dan.email, None).await;
    assert_eq!((status, code(&body)), (StatusCode::FORBIDDEN, Some("vault.forbidden")), "{body}");
    // and neither can put themselves in
    let (status, _) = add(&app, &carol_cookie, &space, &carol.email, None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(members(&app, &owner, &space).await.len(), 2, "still the owner and bob");

    // the refusals are audited without naming the space or the person they asked about
    let (_, page) = call(&app, &carol_cookie, "GET", "/api/admin/audit?category=spaces", None).await;
    assert_eq!(page["results"].as_array().map_or(0, Vec::len), 0, "a plain member can't read the log at all: {page}");
    let rows: Vec<Value> = app.control().test_raw().query("SELECT target, detail, outcome FROM audit_event WHERE action = 'vault.add_member' AND outcome != 'ok'").await.unwrap().take(0).unwrap();
    assert!(rows.len() >= 3, "{rows:?}");
    for r in &rows {
        assert_eq!(r["target"], eunomia_backend::vaults::service::HIDDEN_SPACE, "{r}");
        assert!(!r["detail"].as_str().unwrap_or("").contains("dan@"), "{r}");
    }
}

#[tokio::test]
async fn an_organisation_admin_adds_members_but_not_owners_and_not_themselves() {
    let app = TestApp::new().await;
    let owner = app.session_cookie().await;
    let admin = common::register(&app.state, "admin@example.com").await;
    let dan = common::register(&app.state, "dan@example.com").await;
    let space = shared_space(&app, "Systems").await;
    let (status, _) = call(&app, &owner, "PUT", &format!("/api/admin/people/{}/admin", admin.id.to_string()), Some(json!({ "admin": true }))).await;
    assert_eq!(status, StatusCode::OK);
    let admin_cookie = login(&app, &admin.email).await;

    // the admin is not in the space and can still add a member to it
    let (status, body) = add(&app, &admin_cookie, &space, &dan.email, None).await;
    assert_eq!((status, body["role"].as_str()), (StatusCode::OK, Some("member")), "{body}");
    // but an owner is made by an owner
    let erin = common::register(&app.state, "erin@example.com").await;
    let (status, body) = add(&app, &admin_cookie, &space, &erin.email, Some("owner")).await;
    assert_eq!((status, code(&body)), (StatusCode::FORBIDDEN, Some("vault.forbidden")), "{body}");
    // and an admin does not give themselves a space they were not given
    let (status, body) = add(&app, &admin_cookie, &space, &admin.email, None).await;
    assert_eq!((status, code(&body)), (StatusCode::FORBIDDEN, Some("vault.forbidden")), "{body}");
    // the admin can't tell a personal space from one that does not exist
    let personal = app.tool("vault_list", json!({})).await["results"].as_array().unwrap().iter().find(|v| v["kind"] == "personal").unwrap()["id"].as_str().unwrap().to_string();
    let (s1, b1) = add(&app, &admin_cookie, &personal, &dan.email, None).await;
    let (s2, b2) = add(&app, &admin_cookie, "vault:doesnotexist", &dan.email, None).await;
    assert_eq!((s1, code(&b1)), (s2, code(&b2)), "{b1} / {b2}");
    assert_eq!(s1, StatusCode::NOT_FOUND);
    assert_eq!(members(&app, &owner, &personal).await.len(), 1, "someone's personal space is never entered");
    assert!(members(&app, &owner, &space).await.iter().all(|(e, _)| e != "erin@example.com" && e != "admin@example.com"));
}

#[tokio::test]
async fn a_token_needs_the_vaults_admin_scope_and_the_vault_it_is_bound_to() {
    let app = TestApp::new().await;
    let owner = app.session_cookie().await;
    let bob = common::register(&app.state, "bob@example.com").await;
    let space = shared_space(&app, "Systems").await;
    let other = shared_space(&app, "Other").await;
    let body = Some(json!({ "email": bob.email }));
    let path = format!("/api/vaults/{space}/direct-members");

    for (scopes_given, vault, expect) in [
        (vec![scopes::MEMORY_READ, scopes::MEMORY_WRITE], None, StatusCode::FORBIDDEN),
        (vec![scopes::VAULTS_ADMIN], Some(other.as_str()), StatusCode::FORBIDDEN),
    ] {
        let given: Vec<String> = scopes_given.iter().map(|s| s.to_string()).collect();
        let vault = vault.map(|v| eunomia_backend::rid::parse(v).unwrap());
        let token = create_api_token_with(app.control(), &app.user.id, "t", &given, vault.as_ref(), None).await.unwrap().token;
        let ((status, answer), _) = common::http(&app.router, "POST", &path, body.clone(), Some(&token), None).await;
        assert_eq!((status, code(&answer)), (expect, Some("auth.scope")), "{scopes_given:?} {answer}");
    }
    assert_eq!(members(&app, &owner, &space).await.len(), 1, "neither token added anyone");

    // the right scope on the right vault works, and so does the tool with the same rules
    let all: Vec<String> = [scopes::VAULTS_ADMIN, scopes::MEMORY_READ].iter().map(|s| s.to_string()).collect();
    let bound = eunomia_backend::rid::parse(&space).unwrap();
    let token = create_api_token_with(app.control(), &app.user.id, "t", &all, Some(&bound), None).await.unwrap().token;
    let ((status, answer), _) = common::http(&app.router, "POST", &path, body, Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let ((status, answer), _) = common::http(&app.router, "POST", "/api/tools/vault_add_member", Some(json!({ "vault_id": other, "email": bob.email })), Some(&token), None).await;
    assert!(status == StatusCode::FORBIDDEN || code(&answer) == Some("auth.scope"), "{status} {answer}");
}

/// A tool call that must be refused: the message the caller sees.
async fn tool_refused(app: &TestApp, args: Value) -> String {
    match Box::pin(eunomia_backend::authz::as_system(eunomia_backend::tools::registry::call(&app.state, &app.user, "vault_add_member", args))).await {
        // a refusal reaches the caller as a tool value, `{ "error", "code" }`
        Ok(v) if v["error"].is_string() => v["error"].as_str().unwrap().to_string(),
        Ok(v) => panic!("should have been refused: {v}"),
        Err(e) => e.message,
    }
}

#[tokio::test]
async fn the_tool_does_the_same_and_refuses_the_same() {
    let app = TestApp::new().await;
    let bob = common::register(&app.state, "bob@example.com").await;
    let space = shared_space(&app, "Systems").await;
    let ok = app.tool("vault_add_member", json!({ "vault_id": space, "email": bob.email })).await;
    assert_eq!((ok["email"].as_str(), ok["role"].as_str()), (Some("bob@example.com"), Some("member")), "{ok}");
    let again = tool_refused(&app, json!({ "vault_id": space, "email": bob.email })).await;
    assert!(again.contains("already a member"), "{again}");
    let personal = app.tool("vault_list", json!({})).await["results"].as_array().unwrap().iter().find(|v| v["kind"] == "personal").unwrap()["id"].as_str().unwrap().to_string();
    let refused = tool_refused(&app, json!({ "vault_id": personal, "email": bob.email })).await;
    assert!(refused.contains("personal"), "{refused}");
    let _ = tool_refused(&app, json!({ "vault_id": space })).await;
}

#[tokio::test]
async fn another_organisations_spaces_and_people_cannot_be_reached_or_probed() {
    // two organisations, each its own database: the second account's signup made its own
    let app = TestApp::new().await;
    let alpha = app.session_cookie().await;
    let beta_user = common::register_personal(&app.state, "beta@example.com").await;
    let beta = login(&app, &beta_user.email).await;
    let alpha_space = shared_space(&app, "Alpha systems").await;
    let beta_space = {
        let (status, v) = call(&app, &beta, "POST", "/api/vaults", Some(json!({ "name": "Beta systems", "kind": "org" }))).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        v["id"].as_str().unwrap().to_string()
    };
    let beta_peer = common::register_personal(&app.state, "beta2@example.com").await;

    // alpha's owner names a beta account: it reads exactly like an account that does not exist
    let (s1, b1) = add(&app, &alpha, &alpha_space, &beta_user.email, None).await;
    let (s2, b2) = add(&app, &alpha, &alpha_space, "nobody-at-all@example.com", None).await;
    assert_eq!((s1, code(&b1), b1["detail"].as_str().map(|e| e.replace("beta@example.com", "X"))), (s2, code(&b2), b2["detail"].as_str().map(|e| e.replace("nobody-at-all@example.com", "X"))));
    // alpha's owner reaches for beta's space: the same answer as a space that does not exist
    let (s1, b1) = add(&app, &alpha, &beta_space, "tester@example.com", None).await;
    let (s2, b2) = add(&app, &alpha, "vault:doesnotexist", "tester@example.com", None).await;
    assert_eq!((s1, code(&b1)), (s2, code(&b2)), "{b1} / {b2}");
    // beta's owner, likewise, cannot add alpha's account to beta's space (nor tell it exists)
    let (s1, b1) = add(&app, &beta, &beta_space, "tester@example.com", None).await;
    assert_eq!((s1, code(&b1)), (StatusCode::BAD_REQUEST, Some("validation.invalid")), "{b1}");
    // beta's own colleagues work (they are in beta's organisation only if joined there: a separate account is its own organisation, so refused)
    let (s, b) = add(&app, &beta, &beta_space, &beta_peer.email, None).await;
    assert_eq!((s, code(&b)), (StatusCode::BAD_REQUEST, Some("validation.invalid")), "{b}");
    // nothing moved in either space
    assert_eq!(members(&app, &alpha, &alpha_space).await.len(), 1);
    assert_eq!(members(&app, &beta, &beta_space).await.len(), 1);
}
