//! A connection that says how long it waits (`/mcp?deadline_ms=…`), and the version handshake a
//! newer client starts with.

mod common;

use std::time::Duration;

use axum::{body::Body, http::{Request, StatusCode}, routing::post, Json, Router};
use common::TestApp;
use eunomia_backend::embeddings::service as embeddings;
use eunomia_backend::tools::registry::SLOW_TOOLS;
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tokio::sync::mpsc;
use tower::ServiceExt;

const NO_TIME: &str = "No time left to write an answer within this connection's deadline.";

async fn rpc(router: Router, token: String, query: &str, method: &str, params: Value) -> (StatusCode, Value) {
    let body = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params });
    let req = Request::builder()
        .method("POST")
        .uri(format!("/mcp{query}"))
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let res = Box::pin(router.oneshot(req)).await.unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

/// A tool call over MCP: whether it failed, and its result value.
async fn call(app: &TestApp, query: &str, name: &str, arguments: Value) -> (bool, Value) {
    let params = json!({ "name": name, "arguments": arguments });
    let (status, body) = Box::pin(rpc(app.router.clone(), app.token.clone(), query, "tools/call", params)).await;
    assert_eq!(status, StatusCode::OK, "{name}: {body}");
    let text = body["result"]["content"][0]["text"].as_str().unwrap_or_else(|| panic!("{name}: {body}"));
    (body["result"]["isError"] == true, serde_json::from_str(text).unwrap_or_else(|_| json!(text)))
}

/// An OpenAI-compatible stub whose answer to `reflect` never comes. `asked` hears of each such call.
async fn silent_model() -> (String, mpsc::UnboundedReceiver<()>) {
    let (tx, asked) = mpsc::unbounded_channel();
    let chat = move |Json(body): Json<Value>| {
        let tx = tx.clone();
        async move {
            if body.to_string().contains("Answer the question using ONLY") {
                let _ = tx.send(());
                std::future::pending::<()>().await;
            }
            // anything else a write asks the model (what a new fact replaces)
            Json(json!({ "choices": [{ "message": { "content": "{\"superseded\": []}" } }] }))
        }
    };
    let embed = |Json(body): Json<Value>| async move {
        let n = body["input"].as_array().map_or(1, Vec::len);
        let mut vector = vec![0.0_f32; embeddings::dim()];
        vector[0] = 1.0;
        Json(json!({ "data": (0..n).map(|i| json!({ "index": i, "embedding": vector })).collect::<Vec<_>>() }))
    };
    let router = Router::new().route("/v1/chat/completions", post(chat)).route("/v1/embeddings", post(embed));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (format!("http://{addr}/v1"), asked)
}

#[tokio::test]
async fn reflect_stops_waiting_for_the_model_only_when_the_connection_has_a_deadline() {
    Box::pin(async {
        let (base, mut asked) = silent_model().await;
        let mut settings = common::test_settings();
        settings.openai_api_key = Some("sk-test".into());
        settings.openai_base_url = base;
        settings.openai_chat_model = "test-model".into();
        let app = TestApp::with_settings(settings).await;
        app.tool("memory_write", json!({ "subject_name": "Alice", "subject_kind": "person", "text": "Alice lives in Paris" })).await;
        let question = json!({ "query": "Where does Alice live?" });

        let (failed, out) = call(&app, "?deadline_ms=4500", "reflect", question.clone()).await;
        assert!(!failed, "{out}");
        assert_eq!(out["mode"], "recall_only", "{out}");
        assert_eq!(out["note"], NO_TIME, "{out}");
        assert_eq!(out["answer"], Value::Null);
        assert!(!out["memories"].as_array().unwrap().is_empty(), "{out}");
        while asked.try_recv().is_ok() {}

        // the same call without the parameter is still waiting on the model long after that
        let params = json!({ "name": "reflect", "arguments": question });
        let waiting = tokio::spawn(Box::pin(rpc_owned(app.router.clone(), app.token.clone(), params)));
        asked.recv().await.expect("the model is asked");
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(100)).await;
        for _ in 0..100 {
            tokio::task::yield_now().await;
        }
        assert!(!waiting.is_finished(), "no deadline: the model keeps its own, longer time limit");
        waiting.abort();
        tokio::time::resume();
    })
    .await;
}

async fn rpc_owned(router: Router, token: String, params: Value) -> (StatusCode, Value) {
    rpc(router, token, "", "tools/call", params).await
}

#[tokio::test]
async fn a_short_deadline_refuses_the_slow_tools_before_they_start() {
    Box::pin(async {
        let app = TestApp::new().await;
        let space = app.tool("vault_create", json!({ "name": "Source", "kind": "org" })).await["id"].as_str().unwrap().to_string();
        let spaces = |v: Value| v["results"].as_array().unwrap_or_else(|| panic!("{v}")).len();
        let before = spaces(app.tool("vault_list", json!({})).await);

        for tool in SLOW_TOOLS {
            let (failed, out) = call(&app, "?deadline_ms=4500", tool, json!({ "vault_id": space, "name": "Copy" })).await;
            assert!(failed, "{tool}: {out}");
            let error = out["error"].as_str().unwrap();
            assert!(error.starts_with(&format!("{tool} can take longer than this connection's deadline of 4500 ms")), "{tool}: {error}");
            assert_eq!(out["code"], "validation.invalid", "{tool}");

            let (_, out) = call(&app, "?deadline_ms=90000", tool, json!({ "vault_id": space, "name": "Copy" })).await;
            assert!(!out.to_string().contains("deadline"), "{tool} runs under a long enough deadline: {out}");
        }
        // the one clone that happened is the one under the long deadline
        assert_eq!(spaces(app.tool("vault_list", json!({})).await), before + 1);

        for query in ["?deadline_ms=4500", "?deadline_ms=90000"] {
            let (failed, out) = call(&app, query, "memory_write", json!({ "subject_name": "Alice", "subject_kind": "person", "text": format!("noted at {query}") })).await;
            assert!(!failed, "{query}: {out}");
        }
        let (failed, out) = call(&app, "?deadline_ms=4500", "search", json!({ "query": "Alice" })).await;
        assert!(!failed, "{out}");
    })
    .await;
}

#[tokio::test]
async fn a_deadline_out_of_bounds_is_a_bad_request_and_a_newer_client_is_answered_with_our_newest() {
    Box::pin(async {
        let app = TestApp::new().await;
        for query in ["?deadline_ms=10", "?deadline_ms=abc"] {
            let (status, body) = rpc(app.router.clone(), app.token.clone(), query, "tools/list", json!({})).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{query}: {body}");
        }
        let params = json!({ "protocolVersion": "2026-07-28", "capabilities": {}, "clientInfo": { "name": "newer", "version": "1" } });
        let (status, body) = rpc(app.router.clone(), app.token.clone(), "?deadline_ms=4500&pages=2000", "initialize", params).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["result"]["protocolVersion"], "2025-11-25");
    })
    .await;
}
