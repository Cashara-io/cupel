//! Sign-up from Settings (#279): the stored choice, the `SIGNUP` starting value, the `SIGNUP_LOCKED` pin, who may
//! change it, the sign-in page's two switches, and the same gate on a first single sign-on. Every refusal is here,
//! with the "nothing set means unchanged" cases. (nextest runs each test in its own process, so the environment
//! each test sets is its own.)

mod common;
#[path = "common/oidc_keys.rs"]
mod keys;
#[path = "common/oidc_idp.rs"]
mod idp;

use axum::http::StatusCode;
use eunomia_backend::oidc::AuthMode;
use idp::*;
use serde_json::{json, Value};

const SIGNUP: &str = "/api/admin/signup";

fn set_env(k: &str, v: &str) {
    // SAFETY: set at the start of a test, before any request reads it; each test runs in its own process
    unsafe { std::env::set_var(k, v) }
}

async fn put(router: &axum::Router, cookie: &str, body: Value) -> (StatusCode, Value) {
    common::http(router, "PUT", SIGNUP, Some(body), None, Some(cookie)).await.0
}

async fn get(router: &axum::Router, cookie: &str) -> (StatusCode, Value) {
    common::http(router, "GET", SIGNUP, None, None, Some(cookie)).await.0
}

async fn bootstrap(router: &axum::Router) -> Value {
    common::http(router, "GET", "/api/auth/bootstrap", None, None, None).await.0 .1
}

async fn register_status(router: &axum::Router, email: &str) -> StatusCode {
    common::http(router, "POST", "/api/auth/register", Some(json!({ "email": email, "password": common::PASSWORD })), None, None).await.0 .0
}

async fn login_cookie(router: &axum::Router, email: &str) -> String {
    let (_, set_cookie) = common::http(router, "POST", "/api/auth/login", Some(json!({ "email": email, "password": common::PASSWORD })), None, None).await;
    set_cookie.expect("login sets a cookie").split(';').next().unwrap().to_string()
}

#[tokio::test]
async fn nothing_set_changes_nothing() {
    let app = common::TestApp::new().await;
    let b = bootstrap(&app.router).await;
    assert_eq!((b["signup"].as_str(), b["password_form"].as_bool()), (Some("open"), Some(true)), "{b}");
    assert_eq!(register_status(&app.router, "second@example.com").await, StatusCode::OK, "SIGNUP unset is open, as it always was");
    let cookie = app.session_cookie().await;
    let (status, s) = get(&app.router, &cookie).await;
    assert_eq!(status, StatusCode::OK, "{s}");
    assert_eq!((s["mode"].as_str(), s["source"].as_str(), s["locked"].as_bool(), s["hide_password_form"].as_bool()), (Some("open"), Some("environment"), Some(false), Some(false)), "{s}");
}

#[tokio::test]
async fn an_operator_closes_and_reopens_sign_up_and_it_is_audited() {
    let app = common::TestApp::new().await;
    let cookie = app.session_cookie().await;
    let (status, s) = put(&app.router, &cookie, json!({ "mode": "closed" })).await;
    assert_eq!(status, StatusCode::OK, "{s}");
    assert_eq!((s["mode"].as_str(), s["source"].as_str()), (Some("closed"), Some("settings")));
    assert_eq!(bootstrap(&app.router).await["signup"], "closed");
    assert_eq!(register_status(&app.router, "stranger@example.com").await, StatusCode::FORBIDDEN, "closed means closed");
    // the people page shows the same policy
    let ((_, report), _) = common::http(&app.router, "GET", "/api/admin/people", None, None, Some(&cookie)).await;
    assert_eq!(report["signup"]["mode"], "closed", "{report}");

    let (_, s) = put(&app.router, &cookie, json!({ "mode": "open" })).await;
    assert_eq!(s["mode"], "open");
    assert_eq!(register_status(&app.router, "stranger@example.com").await, StatusCode::OK);

    let ((_, page), _) = common::http(&app.router, "GET", "/api/admin/audit?category=server", None, None, Some(&cookie)).await;
    let summaries: Vec<&str> = page["results"].as_array().unwrap().iter().map(|r| r["summary"].as_str().unwrap()).collect();
    assert_eq!(summaries, ["Opened sign-up so anyone can create an account", "Closed sign-up to everyone without an invitation link"], "{page}");
    // saving what is already in force records nothing
    let (_, _) = put(&app.router, &cookie, json!({ "mode": "open" })).await;
    let ((_, page2), _) = common::http(&app.router, "GET", "/api/admin/audit?category=server", None, None, Some(&cookie)).await;
    assert_eq!(page2["results"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn invite_only_takes_the_allowlist_and_nobody_else() {
    let app = common::TestApp::new().await;
    let cookie = app.session_cookie().await;
    let (status, s) = put(&app.router, &cookie, json!({ "mode": "invite", "allowlist": [" Listed@Example.com ", "listed@example.com", "other@example.com"] })).await;
    assert_eq!(status, StatusCode::OK, "{s}");
    assert_eq!(s["allowlist"], json!(["listed@example.com", "other@example.com"]), "normalised and de-duplicated: {s}");
    assert_eq!(register_status(&app.router, "unlisted@example.com").await, StatusCode::FORBIDDEN);
    assert_eq!(register_status(&app.router, "Listed@example.com").await, StatusCode::OK);
    // changing the list alone keeps the mode; omitting a field keeps it
    let (_, s) = put(&app.router, &cookie, json!({ "allowlist": [] })).await;
    assert_eq!((s["mode"].as_str(), s["allowlist"].clone()), (Some("invite"), json!([])));
    assert_eq!(register_status(&app.router, "other@example.com").await, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn the_environment_value_is_the_start_and_a_saved_choice_wins() {
    set_env("SIGNUP", "closed");
    let app = common::TestApp::new().await;
    let cookie = app.session_cookie().await;
    assert_eq!(bootstrap(&app.router).await["signup"], "closed");
    let (_, s) = put(&app.router, &cookie, json!({ "mode": "open" })).await;
    assert_eq!((s["mode"].as_str(), s["environment_mode"].as_str()), (Some("open"), Some("closed")));
    assert_eq!(register_status(&app.router, "new@example.com").await, StatusCode::OK, "the saved choice beats SIGNUP=closed");
}

#[tokio::test]
async fn the_pin_ignores_a_saved_choice_and_refuses_changes() {
    let app = common::TestApp::new().await;
    let cookie = app.session_cookie().await;
    put(&app.router, &cookie, json!({ "mode": "open" })).await;
    // now the operator pins SIGNUP=closed in the environment
    set_env("SIGNUP", "closed");
    set_env("SIGNUP_LOCKED", "1");
    let (_, s) = get(&app.router, &cookie).await;
    assert_eq!((s["mode"].as_str(), s["locked"].as_bool(), s["source"].as_str()), (Some("closed"), Some(true), Some("environment")), "{s}");
    assert_eq!(bootstrap(&app.router).await["signup"], "closed");
    assert_eq!(register_status(&app.router, "stranger@example.com").await, StatusCode::FORBIDDEN);
    let (status, body) = put(&app.router, &cookie, json!({ "mode": "open" })).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(body.to_string().contains("SIGNUP_LOCKED"), "{body}");
    let (status, _) = put(&app.router, &cookie, json!({ "hide_password_form": false })).await;
    assert_eq!(status, StatusCode::CONFLICT, "the pin refuses every change, not only the mode");
    // taking the pin off brings the saved choice back
    set_env("SIGNUP_LOCKED", "0");
    assert_eq!(get(&app.router, &cookie).await.1["mode"], "open");
}

#[tokio::test]
async fn only_the_server_operator_changes_it_and_only_from_a_browser_session() {
    let app = common::TestApp::new().await;
    let owner = app.session_cookie().await;
    let bob = common::register(&app.state, "bob@example.com").await;
    // a member
    let bob_cookie = login_cookie(&app.router, "bob@example.com").await;
    assert_eq!(get(&app.router, &bob_cookie).await.0, StatusCode::FORBIDDEN);
    assert_eq!(put(&app.router, &bob_cookie, json!({ "mode": "open" })).await.0, StatusCode::FORBIDDEN);
    // an admin granted in the app is not the server's operator
    let path = format!("/api/admin/people/{}/admin", eunomia_backend::rid::RecordIdExt::to_string(&bob.id));
    assert_eq!(put_path(&app.router, &owner, &path, json!({ "admin": true })).await, StatusCode::OK);
    assert_eq!(get(&app.router, &bob_cookie).await.0, StatusCode::FORBIDDEN);
    let (status, _) = put(&app.router, &bob_cookie, json!({ "mode": "open" })).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "an admin granted in Settings may not open the server to the world");
    // an API token, even the operator's, cannot
    let (status, _) = app.http("PUT", SIGNUP, Some(json!({ "mode": "open" })), true).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    // nobody signed in
    assert_eq!(common::http(&app.router, "PUT", SIGNUP, Some(json!({ "mode": "open" })), None, None).await.0 .0, StatusCode::UNAUTHORIZED);
    assert_eq!(common::http(&app.router, "GET", SIGNUP, None, None, None).await.0 .0, StatusCode::UNAUTHORIZED);
    // and nothing changed
    assert_eq!(get(&app.router, &owner).await.1["source"], "environment");
}

async fn put_path(router: &axum::Router, cookie: &str, path: &str, body: Value) -> StatusCode {
    common::http(router, "PUT", path, Some(body), None, Some(cookie)).await.0 .0
}

#[tokio::test]
async fn bad_input_is_refused_and_changes_nothing() {
    let app = common::TestApp::new().await;
    let cookie = app.session_cookie().await;
    for (body, why) in [
        (json!({ "mode": "OPEN" }), "the mode is exactly open, invite or closed"),
        (json!({ "mode": "" }), "an empty mode"),
        (json!({ "mode": "sometimes" }), "an unknown mode"),
        (json!({ "allowlist": ["not an email"] }), "a bad email"),
        (json!({ "allowlist": ["a@b.c", "\u{212a}elvin@example.com"] }), "a look-alike address"),
        (json!({ "mode": 7 }), "a number"),
        (json!({ "allowlist": "a@b.c" }), "a string for the list"),
    ] {
        let (status, body) = put(&app.router, &cookie, body).await;
        assert!(status == StatusCode::BAD_REQUEST || status == StatusCode::UNPROCESSABLE_ENTITY, "{why}: {status} {body}");
    }
    let too_many: Vec<String> = (0..501).map(|i| format!("p{i}@example.com")).collect();
    assert_eq!(put(&app.router, &cookie, json!({ "allowlist": too_many })).await.0, StatusCode::BAD_REQUEST);
    assert_eq!(get(&app.router, &cookie).await.1["source"], "environment", "nothing was saved");
    // an empty change is not an error and records nothing
    assert_eq!(put(&app.router, &cookie, json!({})).await.0, StatusCode::OK);
}

#[tokio::test]
async fn the_password_form_cannot_be_hidden_without_a_provider() {
    let app = common::TestApp::new().await;
    let cookie = app.session_cookie().await;
    let (status, body) = put(&app.router, &cookie, json!({ "hide_password_form": true })).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(body.to_string().contains("single sign-on"), "{body}");
    assert_eq!(bootstrap(&app.router).await["password_form"], true);
}

#[tokio::test]
async fn hiding_the_password_form_needs_your_own_linked_identity_and_can_be_overridden() {
    let app = app(AuthMode::Both).await;
    // the provider's first sign-in is the install's first account, the operator
    app.idp.behave(Behavior { sub: "alice-sub".into(), email: Some("alice@example.test".into()), ..Default::default() });
    let alice = expect_signed_in(&app.sign_in().await);
    // a password account made later, not linked to the provider
    let bob = eunomia_backend::models_user::register_user_with(&app.state, "bob@example.test", common::PASSWORD, true).await.unwrap();
    assert!(bob.id.to_string().starts_with("user:"));
    let (status, body) = put(&app.router, &alice, json!({ "hide_password_form": true })).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!((body["hide_password_form"].as_bool(), body["sso_available"].as_bool()), (Some(true), Some(true)));
    let b = bootstrap(&app.router).await;
    assert_eq!((b["password_form"].as_bool(), b["oidc_provider"].is_string()), (Some(false), true), "{b}");
    // the form is only hidden: the password routes still answer (lock-out proof), and the override shows it again
    assert_eq!(common::http(&app.router, "POST", "/api/auth/login", Some(json!({ "email": "bob@example.test", "password": common::PASSWORD })), None, None).await.0 .0, StatusCode::OK);
    set_env("SHOW_PASSWORD_FORM", "1");
    let b = bootstrap(&app.router).await;
    assert_eq!(b["password_form"], true, "SHOW_PASSWORD_FORM=1 shows the form whatever Settings says: {b}");
    let (_, s) = get(&app.router, &alice).await;
    assert_eq!(s["password_form_forced"], true);
}

#[tokio::test]
async fn an_operator_without_a_linked_identity_cannot_hide_the_form() {
    let app = app(AuthMode::Both).await;
    // the first account is made by password: it has no identity at the provider
    let owner = eunomia_backend::models_user::register_user_with(&app.state, "owner@example.test", common::PASSWORD, true).await.unwrap();
    assert!(owner.id.to_string().starts_with("user:"));
    let cookie = login_cookie(&app.router, "owner@example.test").await;
    let (status, body) = put(&app.router, &cookie, json!({ "hide_password_form": true })).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(body.to_string().contains("not locked out"), "{body}");
    assert_eq!(bootstrap(&app.router).await["password_form"], true);
}

#[tokio::test]
async fn a_first_single_sign_on_meets_the_same_gate() {
    let app = app(AuthMode::Oidc).await;
    app.idp.behave(Behavior { sub: "alice-sub".into(), email: Some("alice@example.test".into()), ..Default::default() });
    let alice = expect_signed_in(&app.sign_in().await);
    let (status, s) = put(&app.router, &alice, json!({ "mode": "closed" })).await;
    assert_eq!(status, StatusCode::OK, "{s}");
    app.idp.behave(Behavior { sub: "bob-sub".into(), email: Some("bob@example.test".into()), ..Default::default() });
    expect_refused(&app.sign_in().await, "signup_closed");
    assert_eq!(app.user_count().await, 1);
    // alice, who has an account, still signs in; invite mode lets the listed address in and nobody else
    app.idp.behave(Behavior { sub: "alice-sub".into(), email: Some("alice@example.test".into()), ..Default::default() });
    expect_signed_in(&app.sign_in().await);
    put(&app.router, &alice, json!({ "mode": "invite", "allowlist": ["bob@example.test"] })).await;
    app.idp.behave(Behavior { sub: "carol-sub".into(), email: Some("carol@example.test".into()), ..Default::default() });
    expect_refused(&app.sign_in().await, "signup_closed");
    app.idp.behave(Behavior { sub: "bob-sub".into(), email: Some("bob@example.test".into()), ..Default::default() });
    expect_signed_in(&app.sign_in().await);
    assert_eq!(app.user_count().await, 2);
}

#[tokio::test]
async fn the_first_account_of_an_empty_server_can_always_register() {
    set_env("SIGNUP", "closed");
    let state = eunomia_backend::state::AppState::build(&common::test_settings(), common::engine_config()).await.expect("state");
    let router = eunomia_backend::app(state.clone());
    let b = bootstrap(&router).await;
    assert_eq!((b["has_users"].as_bool(), b["signup"].as_str()), (Some(false), Some("open")), "an empty server reads open whatever SIGNUP says: {b}");
    assert_eq!(register_status(&router, "first@example.com").await, StatusCode::OK);
    assert_eq!(register_status(&router, "second@example.com").await, StatusCode::FORBIDDEN);
    assert_eq!(bootstrap(&router).await["signup"], "closed");
}
