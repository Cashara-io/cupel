//! Embedding providers whose models are not natively 1536-dimensional: Cupel asks every endpoint for
//! the index's length through `dimensions`, and asks again without it where the field is refused.

mod common;

use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};

use common::TestApp;
use eunomia_backend::embeddings::service as embeddings;
use serde_json::{json, Value};

fn unit(len: usize, seed: usize) -> Vec<f32> {
    let mut v = vec![0.0_f32; len];
    v[seed % len] = 1.0;
    v
}

#[derive(Clone, Copy)]
enum Stub {
    /// Natively 3072 numbers a vector; `dimensions` shortens them (Gemini, Qwen3-Embedding, text-embedding-3-large).
    Shortens,
    /// Natively 1536 numbers and refuses the `dimensions` field with a 400.
    Refuses,
}

/// An OpenAI-compatible `/v1/embeddings`: its base URL and how many requests carried `dimensions`
/// and how many did not.
async fn stub(kind: Stub) -> (String, Arc<AtomicUsize>, Arc<AtomicUsize>) {
    use axum::{extract::State, http::StatusCode, routing::post, Json, Router};
    type Counts = (Arc<AtomicUsize>, Arc<AtomicUsize>, Stub);
    async fn embed(State((with, without, kind)): State<Counts>, Json(body): Json<Value>) -> (StatusCode, Json<Value>) {
        let asked = body.get("dimensions").and_then(Value::as_u64);
        if asked.is_some() { &with } else { &without }.fetch_add(1, Ordering::SeqCst);
        let len = match (kind, asked) {
            (Stub::Refuses, Some(_)) => {
                return (StatusCode::BAD_REQUEST, Json(json!({"error": {"message": "Unrecognized request argument supplied: dimensions"}})));
            }
            (Stub::Refuses, None) => embeddings::dim(),
            (Stub::Shortens, Some(d)) => d as usize,
            (Stub::Shortens, None) => 3072,
        };
        let n = body["input"].as_array().map(Vec::len).unwrap_or(1);
        let data: Vec<Value> = (0..n).map(|i| json!({"index": i, "embedding": unit(len, i)})).collect();
        (StatusCode::OK, Json(json!({ "data": data })))
    }
    let with = Arc::new(AtomicUsize::new(0));
    let without = Arc::new(AtomicUsize::new(0));
    let router = Router::new().route("/v1/embeddings", post(embed)).with_state((with.clone(), without.clone(), kind));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (format!("http://{addr}/v1"), with, without)
}

async fn app(base: &str, model: &str) -> TestApp {
    let mut settings = common::test_settings();
    settings.openai_api_key = Some("sk-test".into());
    let app = TestApp::with_settings(settings).await;
    let owner = eunomia_backend::rid::key_string(&app.user.id.key).unwrap();
    let id = eunomia_backend::rid::RecordIdExt::to_string(&app.user.id);
    let sql = format!("UPSERT app_settings:`{owner}` SET owner = {id}, openai_base_url = '{base}', embedding_model = '{model}'");
    app.db().await.test_raw().query(sql).await.unwrap().check().unwrap();
    app
}

async fn write_and_embed(app: &TestApp, text: &str) -> usize {
    let out = app.tool("memory_write", json!({"subject_name": "Ada Lovelace", "subject_kind": "person", "text": text})).await;
    assert!(out.get("error").is_none(), "{out}");
    let db = app.db().await;
    eunomia_backend::authz::as_system(embeddings::embed_memory_backlog(&db, &app.state.settings, &app.user.id, 100)).await.unwrap()
}

#[tokio::test]
async fn a_model_longer_than_the_index_is_asked_for_1536_numbers() {
    let (base, with, without) = stub(Stub::Shortens).await;
    let app = app(&base, "qwen/qwen3-embedding-8b").await;
    assert_eq!(write_and_embed(&app, "Wrote the first published program").await, 1);
    assert!(with.load(Ordering::SeqCst) >= 1);
    assert_eq!(without.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn an_endpoint_that_refuses_dimensions_is_asked_again_without_it_and_not_asked_with_it_again() {
    let (base, with, without) = stub(Stub::Refuses).await;
    let app = app(&base, "some-fixed-1536-model").await;
    assert_eq!(write_and_embed(&app, "Wrote the first published program").await, 1);
    let refused = with.load(Ordering::SeqCst);
    assert!(refused >= 1, "the first request asks for dimensions");
    assert!(without.load(Ordering::SeqCst) >= 1, "and the retry does not");

    assert_eq!(write_and_embed(&app, "Worked with Charles Babbage on the Analytical Engine").await, 1);
    assert_eq!(with.load(Ordering::SeqCst), refused, "an endpoint that refused is not asked with dimensions again");
}

#[tokio::test]
async fn recall_says_when_search_by_meaning_is_off() {
    // no key and no endpoint: words and links only
    let plain = TestApp::with_settings(common::test_settings()).await;
    let out = plain.tool("memory_write", json!({"subject_name": "Ada Lovelace", "subject_kind": "person", "text": "Wrote the first published program"})).await;
    assert!(out.get("error").is_none(), "{out}");
    let out = plain.tool("recall", json!({"query": "who wrote a program?"})).await;
    assert_eq!(out["semantic"], "off", "{out}");
    assert!(out["semantic_note"].as_str().unwrap().contains("words and links only"));

    // with an embedding endpoint the field is absent
    let (base, _, _) = stub(Stub::Shortens).await;
    let embedded = app(&base, "qwen/qwen3-embedding-8b").await;
    let out = embedded.tool("recall", json!({"query": "who wrote a program?"})).await;
    assert!(out.get("semantic").is_none(), "{out}");
}
