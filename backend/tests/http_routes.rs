//! HTTP route tests against the real router and an in-memory SurrealDB.

mod common;

use axum::http::StatusCode;
use common::{http, TestApp, PASSWORD};
use serde_json::json;

#[tokio::test]
async fn signup_then_login_issues_a_session_cookie() {
    let state = common::bare_state().await;
    let router = eunomia_backend::app(state);
    let creds = json!({"email": "new@example.com", "password": PASSWORD});

    let ((status, body), cookie) = http(&router, "POST", "/api/auth/register", Some(creds.clone()), None, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["email"], "new@example.com");
    assert!(cookie.unwrap().starts_with("eunomia_session="));

    let ((status, _), _) = http(&router, "POST", "/api/auth/register", Some(creds.clone()), None, None).await;
    assert_eq!(status, StatusCode::CONFLICT);

    let bad = json!({"email": "new@example.com", "password": "wrong-password"});
    let ((status, _), _) = http(&router, "POST", "/api/auth/login", Some(bad), None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let ((status, body), cookie) = http(&router, "POST", "/api/auth/login", Some(creds), None, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["onboarded"], false);
    let session = cookie.unwrap();
    let session = session.split(';').next().unwrap().to_string();

    let ((status, body), _) = http(&router, "GET", "/api/auth/me", None, None, Some(&session)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["email"], "new@example.com");
}

/// Issue #76: on a default install a second person signs up (even with the first one's password),
/// gets their own personal vault in the install's org, and the first user is unaffected.
#[tokio::test]
async fn a_second_user_can_sign_up_on_a_default_install() {
    let state = common::bare_state().await;
    let router = eunomia_backend::app(state.clone());
    let signup = |email: &str| json!({"email": email, "password": PASSWORD});
    let ((status, first), _) = http(&router, "POST", "/api/auth/register", Some(signup("root@example.com")), None, None).await;
    assert_eq!(status, StatusCode::OK, "{first}");
    let ((status, second), cookie) = http(&router, "POST", "/api/auth/register", Some(signup("second@example.com")), None, None).await;
    assert_eq!(status, StatusCode::OK, "{second}");
    let session = cookie.unwrap().split(';').next().unwrap().to_string();
    let ((status, vaults), _) = http(&router, "GET", "/api/vaults", None, None, Some(&session)).await;
    assert_eq!(status, StatusCode::OK, "{vaults}");
    let personal: Vec<_> = vaults["results"].as_array().unwrap().iter().filter(|v| v["kind"] == "personal").collect();
    assert_eq!(personal.len(), 1, "the second user has exactly their own personal vault: {vaults}");
    let ((status, _), _) = http(&router, "POST", "/api/auth/login", Some(signup("root@example.com")), None, None).await;
    assert_eq!(status, StatusCode::OK);
}

/// #269: the skills-as-resources switch is an owner's, in the browser; a token is refused, a bad id or body
/// is a client error, and the setting reads back on the vault.
#[tokio::test]
async fn the_skills_as_resources_switch_is_a_browser_owners() {
    let app = TestApp::new().await;
    let team = app.tool("vault_create", json!({"name": "Team", "kind": "org"})).await["id"].as_str().unwrap().to_string();
    let path = format!("/api/vaults/{team}/skills-as-resources");
    let (status, _) = app.http("POST", &path, Some(json!({"on": true})), true).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "a token is refused");
    let (status, _) = app.http("POST", &path, Some(json!({"on": true})), false).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, body) = app.http_session("POST", &path, Some(json!({"on": "yes"}))).await;
    assert!(status.is_client_error(), "{status} {body}");
    let (status, _) = app.http_session("POST", "/api/vaults/not-a-vault/skills-as-resources", Some(json!({"on": true}))).await;
    assert!(status.is_client_error(), "{status}");
    let (status, body) = app.http_session("POST", &path, Some(json!({"on": true}))).await;
    assert_eq!((status, body["on"].as_bool()), (StatusCode::OK, Some(true)), "{body}");
    let (_, vaults) = app.http("GET", "/api/vaults", None, true).await;
    assert!(vaults["results"].as_array().unwrap().iter().any(|v| v["id"] == team.as_str() && v["skills_as_resources"] == true), "{vaults}");
}

/// #273: `export.zip` is a GET that needs the admin scope (not memory:read), an owner and a real id.
#[tokio::test]
async fn the_export_route_needs_the_admin_scope_and_a_vault_that_is_there() {
    use eunomia_backend::models_user::create_api_token_with;
    use eunomia_backend::scopes;
    let app = TestApp::new().await;
    let team = app.tool("vault_create", json!({"name": "Team", "kind": "org"})).await["id"].as_str().unwrap().to_string();
    let path = format!("/api/vaults/{team}/export.zip");
    let (status, _) = app.http("GET", &path, None, false).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    // read and write memory, but not vaults:admin: refused by the gate before the handler runs
    let reader = create_api_token_with(app.control(), &app.user.id, "r", &[scopes::MEMORY_READ.to_string(), scopes::MEMORY_WRITE.to_string()], None, None).await.unwrap().token;
    let ((status, body), _) = http(&app.router, "GET", &path, None, Some(&reader), None).await;
    assert_eq!((status, body["code"].as_str()), (StatusCode::FORBIDDEN, Some("auth.scope")), "{body}");
    // the same token still reads the space's other GET routes
    let ((status, _), _) = http(&app.router, "GET", &format!("/api/vaults/{team}/members"), None, Some(&reader), None).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = app.http("GET", &path, None, true).await;
    assert_eq!(status, StatusCode::OK);
    let (status, body) = app.http("GET", "/api/vaults/not-a-vault/export.zip", None, true).await;
    assert_eq!((status, body["code"].as_str()), (StatusCode::NOT_FOUND, Some("vault.not_found")), "{body}");
    let (status, _) = app.http("POST", &path, None, true).await;
    assert!(status == StatusCode::METHOD_NOT_ALLOWED || status == StatusCode::NOT_FOUND, "{status}");
}

#[tokio::test]
async fn protected_routes_return_401_without_auth() {
    let app = TestApp::new().await;
    for (method, path) in [("GET", "/api/auth/me"), ("GET", "/api/vaults"), ("GET", "/api/vaults/vault:x/health"), ("GET", "/api/vaults/vault:x/dreams"), ("POST", "/api/vaults/vault:x/dreams/dream_run:x/undo"), ("POST", "/api/tools/vault_list")] {
        let (status, _) = app.http(method, path, None, false).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{method} {path}");
    }
    let (status, body) = app.http("GET", "/healthz", None, false).await;
    assert_eq!((status, body["status"].as_str()), (StatusCode::OK, Some("ok")));
}

#[tokio::test]
async fn vault_routes_list_and_create() {
    let app = TestApp::new().await;
    let (status, body) = app.http("GET", "/api/vaults", None, true).await;
    assert_eq!(status, StatusCode::OK);
    let vaults = body.as_array().or(body["results"].as_array()).expect("vault list");
    assert_eq!(vaults.len(), 1);
    assert_eq!(vaults[0]["kind"], "personal");

    let (status, created) = app.http("POST", "/api/vaults", Some(json!({"name": "Team"})), true).await;
    assert_eq!(status, StatusCode::OK, "{created}");
    assert_eq!(created["name"], "Team");

    let (_, body) = app.http("GET", "/api/vaults", None, true).await;
    let n = body.as_array().or(body["results"].as_array()).unwrap().len();
    assert_eq!(n, 2);
}

#[tokio::test]
async fn tool_route_runs_a_registry_tool() {
    let app = TestApp::new().await;
    let (status, body) = app.http("POST", "/api/tools/docs", Some(json!({})), true).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body["docs"].as_array().is_some_and(|d| !d.is_empty()));
    let (status, _) = app.http("POST", "/api/tools/not_a_tool", Some(json!({})), true).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

/// One request returning (status, headers, parsed body), for header-level assertions.
async fn raw(
    app: &TestApp,
    path: &str,
    extra: &[(&str, &str)],
    bearer: bool,
) -> (StatusCode, axum::http::HeaderMap, serde_json::Value) {
    use http_body_util::BodyExt;
    use tower::ServiceExt;
    let mut req = axum::http::Request::builder().method("GET").uri(path);
    if bearer {
        req = req.header("authorization", format!("Bearer {}", app.token));
    }
    for (k, v) in extra {
        req = req.header(*k, *v);
    }
    let resp = app.router.clone().oneshot(req.body(axum::body::Body::empty()).unwrap()).await.unwrap();
    let (status, headers) = (resp.status(), resp.headers().clone());
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    (status, headers, serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null))
}

fn is_trace_id(s: &str) -> bool {
    s.len() == 32 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

#[tokio::test]
async fn not_found_is_problem_json_with_code_and_matching_trace_id() {
    let app = TestApp::new().await;
    let (status, headers, body) = raw(&app, "/api/vaults/not-a-vault/members", &[], true).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(headers["content-type"], "application/problem+json");
    assert_eq!(body["code"], "vault.not_found");
    assert_eq!(body["type"], "about:blank");
    assert_eq!(body["status"], 404);
    assert!(body["title"].is_string() && body["detail"].is_string());
    let trace_id = body["trace_id"].as_str().unwrap();
    assert!(is_trace_id(trace_id), "{trace_id}");
    assert_eq!(headers["x-trace-id"], trace_id);
}

#[tokio::test]
async fn unauthorized_has_its_code_and_every_response_has_a_trace_id_header() {
    let app = TestApp::new().await;
    let (status, headers, body) = raw(&app, "/api/auth/me", &[], false).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["code"], "auth.unauthorized");
    assert_eq!(headers["x-trace-id"], body["trace_id"].as_str().unwrap());

    let (status, headers, _) = raw(&app, "/healthz", &[], false).await;
    assert_eq!(status, StatusCode::OK);
    assert!(is_trace_id(headers["x-trace-id"].to_str().unwrap()));
}

#[tokio::test]
async fn incoming_traceparent_trace_id_is_echoed() {
    let app = TestApp::new().await;
    let tp = "00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01";
    let (_, headers, body) = raw(&app, "/api/auth/me", &[("traceparent", tp)], false).await;
    assert_eq!(headers["x-trace-id"], "0af7651916cd43dd8448eb211c80319c");
    assert_eq!(body["trace_id"], "0af7651916cd43dd8448eb211c80319c");

    // a malformed header starts a new trace instead of being echoed
    let (_, headers, _) = raw(&app, "/healthz", &[("traceparent", "garbage")], false).await;
    assert!(is_trace_id(headers["x-trace-id"].to_str().unwrap()));
}

#[tokio::test]
async fn cors_allows_traceparent_and_exposes_trace_id() {
    use tower::ServiceExt;
    let app = TestApp::new().await;
    let req = axum::http::Request::builder()
        .method("OPTIONS")
        .uri("/api/vaults")
        .header("origin", "http://localhost:3000")
        .header("access-control-request-method", "GET")
        .header("access-control-request-headers", "traceparent")
        .body(axum::body::Body::empty())
        .unwrap();
    let resp = app.router.clone().oneshot(req).await.unwrap();
    assert!(resp.headers()["access-control-allow-headers"].to_str().unwrap().contains("traceparent"));

    let (_, headers, _) = raw(&app, "/healthz", &[("origin", "http://localhost:3000")], false).await;
    assert!(headers["access-control-expose-headers"].to_str().unwrap().contains("x-trace-id"));
}

#[tokio::test]
async fn tool_errors_carry_code_and_trace_id() {
    let app = TestApp::new().await;
    let v = app.tool("entities_get", json!({ "entity_id": "not a record id" })).await;
    assert!(v["error"].is_string());
    assert_eq!(v["code"], "validation.invalid");
    assert!(is_trace_id(v["trace_id"].as_str().unwrap()));
}

#[tokio::test]
async fn vault_list_marks_only_the_callers_default_personal_space() {
    use eunomia_backend::{rid::RecordIdExt, vaults::service as vaults};
    let app = TestApp::new().await;
    let bob = common::register(&app.state, "bob@example.com").await;
    let db = app.db().await;
    let (alice_personal, bob_personal) = common::sys(async {
        let alice_personal = vaults::personal_vault_id(&db, &app.user.id).await.unwrap();
        let bob_personal = vaults::personal_vault_id(&db, &bob.id).await.unwrap();
        vaults::invite_member(&db, app.control(), &bob.id, &bob_personal, &app.user.email, "owner").await.unwrap();
        vaults::accept_invitation(&db, app.control(), &app.user.id, &bob_personal).await.unwrap();
        vaults::create_vault(&db, app.control(), &app.user.id, "Extra personal", "personal").await.unwrap();
        (alice_personal, bob_personal)
    }).await;
    let (status, out) = app.http_session("GET", "/api/vaults", None).await;
    assert_eq!(status, StatusCode::OK, "{out}");
    let rows = out["results"].as_array().unwrap();
    assert_eq!(rows.len(), 3, "{out}");
    for row in rows {
        assert_eq!(row["is_default"], row["id"] == alice_personal.to_string(), "{out}");
    }
    let defaults: Vec<_> = rows.iter().filter(|v| v["is_default"] == true).collect();
    assert_eq!(defaults.len(), 1, "sharing and ownership do not make a vault the default: {out}");
    assert_eq!(defaults[0]["id"], alice_personal.to_string());
    assert!(rows.iter().any(|v| v["id"] == bob_personal.to_string() && v["is_default"] == false), "{out}");
    let (status, entity) = app.http_session("POST", "/api/entities", Some(json!({
        "kind": "person", "name": "Alice's new topic", "vault_id": defaults[0]["id"],
    }))).await;
    assert_eq!(status, StatusCode::OK, "{entity}");
    assert_eq!(entity["vault"], alice_personal.to_string());
    let token = eunomia_backend::models_user::create_api_token_with(
        app.control(), &app.user.id, "shared only", &["memory:read".into()], Some(&bob_personal), None,
    ).await.unwrap().token;
    let ((status, out), _) = http(&app.router, "GET", "/api/vaults", None, Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "{out}");
    assert_eq!(out["results"].as_array().unwrap().len(), 1);
    assert_eq!(out["results"][0]["is_default"], false, "{out}");
}

/// #275: "Rank what I use higher" is read and written through the settings endpoints (default on), and
/// opening an entity over `GET /api/entities/{id}` is a use of it, while a refused read is not.
#[tokio::test]
async fn the_ranking_setting_round_trips_and_the_entity_route_counts_as_opening() {
    let app = TestApp::new().await;
    let (status, body) = app.http("GET", "/api/settings", None, true).await;
    assert_eq!((status, &body["personalise_ranking"]), (StatusCode::OK, &json!(true)), "{body}");

    let written = app.tool("memory_write", json!({"subject_name": "Route Ledger", "subject_kind": "person", "text": "fact"})).await;
    let id = written["entity"]["id"].as_str().unwrap().to_string();
    let count = || async {
        eunomia_backend::heat::test_hooks::settle().await;
        let v: Vec<serde_json::Value> = app.db().await.test_raw().query("SELECT score FROM entity_heat").await.unwrap().take(0).unwrap();
        v.iter().map(|r| r["score"].as_f64().unwrap()).sum::<f64>()
    };
    let before = count().await;
    let (status, _) = app.http("GET", &format!("/api/entities/{id}"), None, true).await;
    assert_eq!(status, StatusCode::OK);
    assert!((count().await - before - 1.0).abs() < 0.01, "opened: +1");
    let (status, _) = app.http("GET", "/api/entities/person:nobody", None, true).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!((count().await - before - 1.0).abs() < 0.01, "a miss adds nothing");

    let (status, body) = app.http("PATCH", "/api/settings", Some(json!({"personalise_ranking": false})), true).await;
    assert_eq!((status, &body["personalise_ranking"]), (StatusCode::OK, &json!(false)), "{body}");
    let (_, body) = app.http("GET", "/api/settings", None, true).await;
    assert_eq!(body["personalise_ranking"], json!(false));
    // another setting's patch leaves it alone
    let (_, body) = app.http("PATCH", "/api/settings", Some(json!({"owner_name": "Ada"})), true).await;
    assert_eq!(body["personalise_ranking"], json!(false));
}
