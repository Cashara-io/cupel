//! Real supersede write path, in-memory database and loopback HTTP stubs only.
mod common;

use common::TestApp;
use eunomia_backend::rid::RecordIdExt;
use eunomia_backend::{ai, config::Settings, entities::supersede, rid};
use eunomia_backend::ai::decide::{Config, Label};
use eunomia_backend::sources::mock::{route, serve, Mock, Route};
use serde_json::{json, Value};
use surrealdb::types::RecordId;

// Synthetic fixture values, never real credentials.
const DECISION_KEY: &str = "decision-fixture";
const CHAT_KEY: &str = "chat-fixture";

fn config(provider: &str, key: &str, base: &str) -> Config {
    Config::from_vars(|name| match name {
        "EUNOMIA_DECISION_PROVIDER" => Some(provider.into()),
        "EUNOMIA_DECISION_API_KEY" => Some(key.into()),
        "EUNOMIA_DECISION_BASE_URL" => Some(base.into()),
        _ => None,
    }).unwrap()
}

fn path(provider: &str) -> &'static str {
    if provider == "openai" { "/v1/decisions" } else { "/v1/systemone" }
}

fn reply(provider: &str, label: &str, confidence: f64) -> Value {
    let answer = json!({"type": "choice", "name": "label", "choice": label, "confidence": confidence});
    if provider == "openai" {
        let mut answer = answer;
        answer["probabilities"] = json!([{"value": "superseded", "probability": 0.95}, {"value": "retained", "probability": 0.05}]);
        json!({"model": "gpt-6-luna", "answers": [answer], "usage": {"input_tokens": 120, "output_tokens": 12}})
    } else {
        let mut answer = answer;
        answer.as_object_mut().unwrap().remove("name");
        answer["probabilities"] = json!({"superseded": 0.95, "retained": 0.05});
        json!({"model": "jev-latest", "answers": {"label": answer}, "usage": {"input_tokens": 120, "output_tokens": 12}})
    }
}

async fn chat_stub() -> Mock {
    serve(vec![
        route("POST", "/embeddings", json!({"data": [{"index": 0, "embedding": vec![0.01; 1536]}]})),
        route("POST", "/chat/completions", json!({"choices": [{"message": {"content": "{\"superseded\": [{\"fact\": 1, \"by\": 2}]}"}}]})),
    ]).await
}

struct Facts {
    app: TestApp,
    settings: Settings,
    subject: RecordId,
    earlier: RecordId,
    later: RecordId,
}

async fn facts(chat: &Mock, decisions: Config) -> Facts {
    // Plant facts before enabling a model, so memory_write spawns no model work.
    let app = TestApp::with_settings(Settings { surreal_url: "mem://".into(), ..common::test_settings() }).await;
    let first = app.tool("memory_write", json!({"subject_name": "Alice", "subject_kind": "person", "text": "Alice lives in Paris"})).await;
    let second = app.tool("memory_write", json!({"subject_name": "Alice", "subject_kind": "person", "text": "Alice lives in Berlin"})).await;
    let subject = rid::parse(first["entity"]["id"].as_str().unwrap()).unwrap();
    let earlier = rid::parse(first["memory"]["id"].as_str().unwrap()).unwrap();
    let later = rid::parse(second["memory"]["id"].as_str().unwrap()).unwrap();
    let settings = Settings {
        openai_api_key: Some(CHAT_KEY.into()), openai_base_url: chat.base.clone(),
        openai_chat_model: "existing-chat-model".into(), decisions,
        ..app.state.settings.clone()
    };
    Facts { app, settings, subject, earlier, later }
}

impl Facts {
    async fn check(&self) -> Vec<RecordId> {
        let db = self.app.db().await;
        common::sys(supersede::check(&db, &self.settings, &self.app.user.id, &self.subject, std::slice::from_ref(&self.later))).await.unwrap()
    }
}

async fn assert_chat_fallback(provider: &str, response: Route) {
    let decision = serve(vec![response]).await;
    let chat = chat_stub().await;
    let f = facts(&chat, config(provider, DECISION_KEY, &format!("{}/v1", decision.base))).await;
    assert_eq!(f.check().await, vec![f.earlier.clone()]);
    let requests = chat.requests();
    let calls: Vec<_> = requests.iter().filter(|r| r.path == "/chat/completions").collect();
    assert_eq!(calls.len(), 1);
    assert_eq!(serde_json::from_str::<Value>(&calls[0].body).unwrap()["model"], "existing-chat-model");
    assert!(requests.iter().all(|r| r.header("authorization") == format!("Bearer {CHAT_KEY}")));
    assert_eq!(decision.requests().len(), 1);
}

#[tokio::test]
async fn both_providers_pick_a_label_through_the_real_supersede_write_and_meter_it() {
    for provider in ["openai", "jev"] {
        let decision = serve(vec![route("POST", path(provider), reply(provider, "superseded", 0.95))]).await;
        let chat = chat_stub().await;
        let f = facts(&chat, config(provider, DECISION_KEY, &format!("{}/v1", decision.base))).await;
        assert_eq!(f.check().await, vec![f.earlier.clone()]);
        assert!(chat.requests().iter().all(|r| r.path == "/embeddings" && r.header("authorization") == format!("Bearer {CHAT_KEY}")));
        let requests = decision.requests();
        assert_eq!(requests.len(), 1);
        let request = &requests[0];
        assert_eq!(request.path, path(provider));
        assert_eq!(request.header("authorization"), format!("Bearer {DECISION_KEY}"));
        let body: Value = serde_json::from_str(&request.body).unwrap();
        if provider == "openai" {
            assert_eq!(body["model"], "gpt-6-luna");
            assert!(body["input"].as_str().unwrap().contains("Alice lives in Berlin"));
            assert_eq!(body["questions"][0]["type"], "choice");
            assert_eq!(body["questions"][0]["name"], "label");
            assert_eq!(body["questions"][0]["choices"][0]["value"], "superseded");
        } else {
            assert_eq!(body["model"], "jev-latest");
            assert!(body["state"].as_str().unwrap().contains("Alice lives in Berlin"));
            assert_eq!(body["questions"]["label"]["type"], "choice");
            assert!(body["questions"]["label"]["criteria"]["retained"].is_string());
        }
        f.app.state.pool.ai().flush().await.unwrap();
        let rows: Vec<Value> = f.app.control().test_raw().query("SELECT * FROM ai_usage WHERE purpose = 'supersede'").await.unwrap().take(0).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["source"], "server");
        assert_eq!(rows[0]["calls"], 1);
        assert_eq!(rows[0]["input_tokens"], 120);
        assert_eq!(rows[0]["output_tokens"], 12);
        assert_eq!(rows[0]["estimated_calls"], 0);
        assert!(rows[0]["cost_micros"].as_i64().unwrap() > 0);
    }
}

#[tokio::test]
async fn retained_is_a_success_and_does_not_ask_chat_or_mark_the_fact() {
    let decision = serve(vec![route("POST", "/v1/decisions", reply("openai", "retained", 0.99))]).await;
    let chat = chat_stub().await;
    let f = facts(&chat, config("openai", DECISION_KEY, &format!("{}/v1", decision.base))).await;
    assert!(f.check().await.is_empty());
    assert!(chat.requests().iter().all(|r| r.path == "/embeddings"));
}

#[tokio::test]
async fn off_or_a_blank_key_sends_no_decision_request_and_keeps_chat_behaviour() {
    let decision = serve(vec![]).await;
    for (provider, key) in [("off", DECISION_KEY), ("openai", " "), ("jev", "")] {
        let chat = chat_stub().await;
        let f = facts(&chat, config(provider, key, &decision.base)).await;
        assert_eq!(f.check().await, vec![f.earlier.clone()]);
        assert_eq!(chat.requests().iter().filter(|r| r.path == "/chat/completions").count(), 1);
    }
    assert!(decision.requests().is_empty());
}

#[tokio::test]
async fn errors_uncertainty_unknown_labels_and_bad_replies_use_the_original_chat_path() {
    for provider in ["openai", "jev"] {
        for response in [
            route("POST", path(provider), json!({"error": "unavailable"})).status(503),
            route("POST", path(provider), reply(provider, "superseded", 0.89)),
            route("POST", path(provider), reply(provider, "invented", 0.99)),
            route("POST", path(provider), reply(provider, "superseded", 1.01)),
            route("POST", path(provider), json!({"answers": {}})),
            route("POST", path(provider), json!(null)).raw("not json"),
        ] {
            assert_chat_fallback(provider, response).await;
        }
    }
}

#[tokio::test]
async fn timeout_uses_chat_instead_of_abandoning_the_check() {
    for provider in ["openai", "jev"] {
        assert_chat_fallback(provider, route("POST", path(provider), reply(provider, "superseded", 0.99)).delay(4000)).await;
    }
}

#[tokio::test]
async fn redirects_never_forward_the_decision_key_even_to_the_same_host() {
    let sink = serve(vec![]).await;
    for location in [format!("{}/steal", sink.base), "/steal".into()] {
        assert_chat_fallback("openai", route("POST", "/v1/decisions", json!({})).status(307).header("location", &location)).await;
    }
    assert!(sink.requests().is_empty());
}

#[tokio::test]
async fn more_than_two_facts_keeps_the_existing_batch_chat_path() {
    let decision = serve(vec![]).await;
    let chat = chat_stub().await;
    let f = facts(&chat, config("openai", DECISION_KEY, &decision.base)).await;
    f.app.tool("memory_write", json!({"subject_name": "Alice", "subject_kind": "person", "text": "Alice likes tea"})).await;
    chat.set_routes(vec![
        route("POST", "/embeddings", json!({"data": [
            {"index": 0, "embedding": vec![0.01; 1536]}, {"index": 1, "embedding": vec![0.01; 1536]},
        ]})).body("Alice likes tea"),
        route("POST", "/embeddings", json!({"data": [{"index": 0, "embedding": vec![0.01; 1536]}]})),
        route("POST", "/chat/completions", json!({"choices": [{"message": {"content": "{\"superseded\": [{\"fact\": 1, \"by\": 2}]}"}}]})),
    ]);
    assert_eq!(f.check().await, vec![f.earlier.clone()]);
    assert!(decision.requests().is_empty());
    assert_eq!(chat.requests().iter().filter(|r| r.path == "/chat/completions").count(), 1);
}

#[tokio::test]
async fn ai_switch_and_allowance_stop_calls_and_own_providers_skip_the_server_decision_key() {
    let decision = serve(vec![]).await;
    let chat = chat_stub().await;
    let f = facts(&chat, config("openai", DECISION_KEY, &decision.base)).await;
    let db = f.app.db().await;
    for (enabled, allowance, expected) in [(false, None, "ai.disabled"), (true, Some(0_i64), "ai.allowance_used")] {
        f.app.control().test_raw().query("UPSERT $id SET org = $org, enabled = $enabled, allowance_micros = $allowance")
            .bind(("id", RecordId::new("org_ai", f.app.user.org.key()))).bind(("org", f.app.user.org.record()))
            .bind(("enabled", enabled)).bind(("allowance", allowance)).await.unwrap().check().unwrap();
        f.app.state.pool.ai().forget_config(&f.app.user.org);
        let error = common::sys(supersede::check(&db, &f.settings, &f.app.user.id, &f.subject, std::slice::from_ref(&f.later))).await.unwrap_err();
        assert_eq!(error.code.as_str(), expected);
    }
    assert!(chat.requests().is_empty());
    assert!(decision.requests().is_empty());

    // No network needed to obtain a grant. Both personal and organisation routes must decline
    // this server-funded decision key, even when their own chat provider is configured.
    f.app.control().test_raw().query("UPDATE $id SET allowance_micros = NONE, base_url = $base")
        .bind(("id", RecordId::new("org_ai", f.app.user.org.key()))).bind(("base", chat.base.clone())).await.unwrap().check().unwrap();
    f.app.state.pool.ai().forget_config(&f.app.user.org);
    let labels = [Label { name: "retained", description: "keep" }];
    let grant = ai::grant(&db, &f.settings, &f.app.user.id, ai::Purpose::Supersede).await.unwrap();
    assert_eq!(grant.source(), ai::KeySource::Org);
    assert!(grant.decide(&f.settings.decisions, "fact", &labels).await.is_none());
    db.test_raw().query("UPSERT $id SET owner = $owner, openai_base_url = $base")
        .bind(("id", RecordId::new("app_settings", f.app.user.id.key().clone()))).bind(("owner", f.app.user.id.clone())).bind(("base", chat.base.clone() + "/personal"))
        .await.unwrap().check().unwrap();
    let grant = ai::grant(&db, &f.settings, &f.app.user.id, ai::Purpose::Supersede).await.unwrap();
    assert_eq!(grant.source(), ai::KeySource::User);
    assert!(grant.decide(&f.settings.decisions, "fact", &labels).await.is_none());
    assert!(decision.requests().is_empty());
}

#[tokio::test]
async fn a_decision_reservation_that_does_not_fit_falls_back_to_affordable_metered_chat() {
    let decision = serve(vec![]).await;
    let chat = chat_stub().await;
    let mut f = facts(&chat, config("openai", DECISION_KEY, &decision.base)).await;
    f.settings.openai_chat_model = "gpt-4o-mini".into();
    f.app.control().test_raw().query("UPSERT $id SET org = $org, allowance_micros = 10000")
        .bind(("id", RecordId::new("org_ai", f.app.user.org.key()))).bind(("org", f.app.user.org.record()))
        .await.unwrap().check().unwrap();
    f.app.state.pool.ai().forget_config(&f.app.user.org);
    assert_eq!(f.check().await, vec![f.earlier.clone()]);
    assert!(decision.requests().is_empty());
    assert_eq!(chat.requests().iter().filter(|r| r.path == "/chat/completions").count(), 1);
}
