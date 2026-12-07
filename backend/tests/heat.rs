//! Per-person heat (#275) against a real in-memory SurrealDB: what adds heat and what does not, the
//! ranking factor, decay, the setting and the per-call switch, the conditional write, and every part of
//! the lifecycle (delete, merge, leave, delete a space), plus an org one schema behind.
//!
//! The failure-injection switch is process-wide: run this file under nextest (a process per test), as CI does.

mod common;

use common::TestApp;
use eunomia_backend::heat::test_hooks;
use eunomia_backend::models_user::User;
use eunomia_backend::rid::{self, RecordIdExt};
use eunomia_backend::tools::registry;
use eunomia_backend::vaults::service as vaults;
use serde_json::{json, Value};
use surrealdb::types::RecordId;

async fn call(app: &TestApp, user: &User, name: &str, args: Value) -> Value {
    match common::sys(registry::call(&app.state, user, name, args)).await {
        Ok(v) => v,
        Err(e) => json!({ "error": e.message }),
    }
}

async fn ok(app: &TestApp, user: &User, name: &str, args: Value) -> Value {
    let v = call(app, user, name, args).await;
    assert!(v.get("error").is_none(), "{name}: {v}");
    v
}

/// Writes a fact and returns the entity's id.
async fn write(app: &TestApp, user: &User, subject: &str, text: &str, vault: Option<&str>) -> String {
    let mut args = json!({"subject_name": subject, "subject_kind": "person", "text": text});
    if let Some(v) = vault {
        args["vault_id"] = json!(v);
    }
    ok(app, user, "memory_write", args).await["entity"]["id"].as_str().unwrap().to_string()
}

/// Every heat row: (user, entity, score).
async fn rows(app: &TestApp) -> Vec<(String, String, f64)> {
    test_hooks::settle().await;
    let v: Vec<Value> = app
        .db()
        .await
        .test_raw()
        .query("SELECT <string> user AS user, <string> entity AS entity, score FROM entity_heat ORDER BY entity")
        .await
        .unwrap()
        .take(0)
        .unwrap();
    v.iter().map(|r| (r["user"].as_str().unwrap().into(), r["entity"].as_str().unwrap().into(), r["score"].as_f64().unwrap())).collect()
}

async fn score(app: &TestApp, user: &User, entity: &str) -> Option<f64> {
    rows(app).await.into_iter().find(|(u, e, _)| *u == user.id.to_string() && e == entity).map(|r| r.2)
}

fn ids(out: &Value) -> Vec<String> {
    out["results"].as_array().unwrap().iter().filter_map(|h| h["entity"].as_str().map(str::to_string)).collect()
}

/// A second member of a shared space "Team".
async fn team(app: &TestApp) -> (User, String) {
    let bob = common::register(&app.state, "bob@example.com").await;
    let db = app.db().await;
    let control = app.state.control.clone();
    let alice = app.user.clone();
    let v = common::sys(vaults::create_vault(&db, &control, &alice.id, "Team", "org")).await.unwrap();
    let vid = rid::parse(&v.id).unwrap();
    common::sys(vaults::invite_member(&db, &control, &alice.id, &vid, &bob.email, "member")).await.unwrap();
    common::sys(vaults::accept_invitation(&db, &control, &bob.id, &vid)).await.unwrap();
    (bob, v.id)
}

const Q: &str = "quarterly ledger review pending";

/// Two entities with identical facts, so they match a query equally.
async fn twins(app: &TestApp, user: &User, vault: Option<&str>) -> (String, String) {
    let a = write(app, user, "Alpha Ledger", "quarterly ledger review pending", vault).await;
    let b = write(app, user, "Beta Ledger", "quarterly ledger review pending", vault).await;
    (a, b)
}

#[tokio::test]
async fn opening_an_entity_ranks_it_first_for_that_person_only() {
    let app = TestApp::new().await;
    let alice = app.user.clone();
    let (bob, team_id) = team(&app).await;
    let (a, b) = twins(&app, &alice, Some(&team_id)).await;

    let q = json!({"query": Q, "vault_id": team_id});
    let before_bob = ids(&ok(&app, &bob, "recall", q.clone()).await);
    assert_eq!(before_bob.len(), 2);
    // recall alone adds nothing, however often it returns the same entity first (the writes above
    // are a use, so the rows are not empty: they must simply not change)
    let written = rows(&app).await;
    for _ in 0..3 {
        ok(&app, &alice, "recall", q.clone()).await;
        ok(&app, &alice, "search", json!({"query": "ledger"})).await;
    }
    assert_eq!(rows(&app).await, written, "returned by recall or search is not a use");

    // open the entity that ranks second for Alice three times
    let loser = if before_bob[0] == a { &b } else { &a }.clone();
    let base = score(&app, &alice, &loser).await.unwrap();
    for _ in 0..3 {
        ok(&app, &alice, "entities_get", json!({"id": loser})).await;
    }
    assert!((score(&app, &alice, &loser).await.unwrap() - (base + 3.0)).abs() < 0.01, "three opens, +1 each, on top of the write");
    let after_alice = ids(&ok(&app, &alice, "recall", q.clone()).await);
    assert_eq!(after_alice[0], loser, "opened three times: first for Alice");
    assert_eq!(ids(&ok(&app, &bob, "recall", q.clone()).await), before_bob, "another member's order is unchanged");
    assert!(score(&app, &bob, &loser).await.is_none());
}

#[tokio::test]
async fn linking_adds_heat_to_both_ends_and_the_access_checks_add_none() {
    let app = TestApp::new().await;
    let u = app.user.clone();
    let a = write(&app, &u, "Alpha Ledger", "alpha fact", None).await;
    let b = write(&app, &u, "Beta Ledger", "beta fact", None).await;
    let c = write(&app, &u, "Gamma Ledger", "gamma fact", None).await;
    assert!(rows(&app).await.iter().all(|r| r.2 > 1.9), "writing a fact: +2");
    let before = rows(&app).await.len();
    assert_eq!(before, 3);
    ok(&app, &u, "entity_relate", json!({"from_id": a, "label": "knows", "to_id": b})).await;
    let after = rows(&app).await;
    let get = |e: &String| after.iter().find(|r| &r.1 == e).unwrap().2;
    assert!((get(&a) - 4.0).abs() < 0.01 && (get(&b) - 4.0).abs() < 0.01, "both ends +2: {after:?}");
    assert!((get(&c) - 2.0).abs() < 0.01, "an entity the call did not name is untouched");
    // a refused link (unknown end) adds nothing
    let bad = call(&app, &u, "entity_relate", json!({"from_id": a, "label": "knows", "to_id": "person:nope"})).await;
    assert!(bad.get("error").is_some());
    assert!((rows(&app).await.iter().find(|r| r.1 == a).unwrap().2 - 4.0).abs() < 0.01);
    // a batch is one increment per entity
    ok(&app, &u, "memory_write_batch", json!({"items": [
        {"subject_name": "Delta Ledger", "subject_kind": "person", "text": "one"},
        {"subject_name": "Delta Ledger", "subject_kind": "person", "text": "two"}]})).await;
    let delta = rows(&app).await.into_iter().find(|r| r.1 != a && r.1 != b && r.1 != c).unwrap();
    assert!((delta.2 - 2.0).abs() < 0.01, "{delta:?}");
}

#[tokio::test]
async fn the_setting_and_the_per_call_switch() {
    let app = TestApp::new().await;
    let u = app.user.clone();
    let (a, b) = twins(&app, &u, None).await;
    let baseline = ids(&ok(&app, &u, "recall", json!({"query": Q})).await);
    let hot = if baseline[0] == a { &b } else { &a }.clone();
    for _ in 0..3 {
        ok(&app, &u, "entities_get", json!({"id": hot})).await;
    }
    assert_eq!(ids(&ok(&app, &u, "recall", json!({"query": Q})).await)[0], hot);
    // personalise: false: today's order, and recording continues
    let n = score(&app, &u, &hot).await.unwrap();
    assert_eq!(ids(&ok(&app, &u, "recall", json!({"query": Q, "personalise": false})).await), baseline);
    ok(&app, &u, "entities_get", json!({"id": hot})).await;
    assert!(score(&app, &u, &hot).await.unwrap() > n + 0.5, "recording continued");

    // the setting off: today's order, and nothing more is recorded
    let (status, _) = app.http("PATCH", "/api/settings", Some(json!({"personalise_ranking": false})), true).await;
    assert_eq!(status.as_u16(), 200);
    assert_eq!(ids(&ok(&app, &u, "recall", json!({"query": Q})).await), baseline);
    let frozen = rows(&app).await;
    ok(&app, &u, "entities_get", json!({"id": hot})).await;
    write(&app, &u, "Epsilon Ledger", "new fact", None).await;
    assert_eq!(rows(&app).await, frozen, "nothing recorded while the setting is off");
    let (_, settings) = app.http("GET", "/api/settings", None, true).await;
    assert_eq!(settings["personalise_ranking"], json!(false));
}

#[tokio::test]
async fn a_recording_failure_does_not_fail_the_call() {
    let app = TestApp::new().await;
    let u = app.user.clone();
    let a = write(&app, &u, "Alpha Ledger", "fact", None).await;
    test_hooks::fail_recording(true);
    let got = call(&app, &u, "entities_get", json!({"id": a})).await;
    let wrote = call(&app, &u, "memory_write", json!({"subject_name": "Alpha Ledger", "subject_kind": "person", "text": "more"})).await;
    test_hooks::settle().await;
    test_hooks::fail_recording(false);
    assert!(got.get("error").is_none() && wrote.get("error").is_none(), "{got} {wrote}");
}

/// Writes a heat row directly, `age_days` old.
async fn plant(app: &TestApp, user: &User, entity: &str, vault: &str, score: f64, age_days: i64) {
    app.db()
        .await
        .test_raw()
        .query("UPSERT entity_heat:[$u, $e] SET user = $u, entity = $e, vault = $v, score = $s, updated_at = time::now() - 1d * $age")
        .bind(("u", user.id.clone()))
        .bind(("e", rid::parse(entity).unwrap()))
        .bind(("v", rid::parse(vault).unwrap()))
        .bind(("s", score))
        .bind(("age", age_days))
        .await
        .unwrap()
        .check()
        .unwrap();
}

async fn personal_vault(app: &TestApp, user: &User) -> String {
    let v: Vec<String> = app
        .db()
        .await
        .test_raw()
        .query("SELECT VALUE <string> vault FROM vault_member WHERE user = $u AND vault.kind = 'personal'")
        .bind(("u", user.id.clone()))
        .await
        .unwrap()
        .take(0)
        .unwrap();
    v[0].clone()
}

#[tokio::test]
async fn a_score_from_fourteen_days_ago_reads_as_half_before_the_next_increment() {
    let app = TestApp::new().await;
    let u = app.user.clone();
    let a = write(&app, &u, "Alpha Ledger", "fact", None).await;
    let vault = personal_vault(&app, &u).await;
    let db = app.db().await;
    plant(&app, &u, &a, &vault, 4.0, 14).await;
    let read = eunomia_backend::heat::load(&db, &u.id, &[rid::parse(&vault).unwrap()], &[rid::parse(&a).unwrap()]).await.unwrap().unwrap();
    assert!((read[&a] - 2.0).abs() < 0.001, "{read:?}");
    ok(&app, &u, "entities_get", json!({"id": a})).await;
    let now = score(&app, &u, &a).await.unwrap();
    assert!((now - 3.0).abs() < 0.001, "half of 4, plus 1: {now}");
}

#[tokio::test]
async fn merging_sums_each_persons_decayed_scores_onto_the_winner() {
    let app = TestApp::new().await;
    let alice = app.user.clone();
    let (bob, team_id) = team(&app).await;
    let (w, l) = twins(&app, &alice, Some(&team_id)).await;
    plant(&app, &alice, &w, &team_id, 3.0, 0).await;
    plant(&app, &alice, &l, &team_id, 8.0, 14).await; // reads as 4
    plant(&app, &bob, &l, &team_id, 5.0, 0).await; // Bob has only the loser's
    ok(&app, &alice, "entity_merge", json!({"winner_id": w, "loser_id": l})).await;
    let r = rows(&app).await;
    assert!(r.iter().all(|x| x.1 != l), "the loser's rows are gone: {r:?}");
    let a = r.iter().find(|x| x.0 == alice.id.to_string() && x.1 == w).unwrap().2;
    let b = r.iter().find(|x| x.0 == bob.id.to_string() && x.1 == w).unwrap().2;
    assert!((a - 7.0).abs() < 0.01, "3 + 4: {a}");
    assert!((b - 5.0).abs() < 0.01, "{b}");
}

/// A write queued before a cleanup that runs after it writes nothing.
async fn late_write(app: &TestApp, user: &User, entity: &str) {
    let db = app.db().await;
    eunomia_backend::store::heat::RECORD
        .on(&db)
        .bind(("user", user.id.clone()))
        .bind(("settings", RecordId::from_table_key("app_settings", user.id.key().clone())))
        .bind(("entities", vec![rid::parse(entity).unwrap()]))
        .bind(("incs", vec![1.0f64]))
        .await
        .unwrap()
        .check()
        .unwrap();
}

#[tokio::test]
async fn deleting_an_entity_leaving_and_deleting_a_space_clear_the_rows() {
    let app = TestApp::new().await;
    let alice = app.user.clone();
    let (bob, team_id) = team(&app).await;
    let (a, b) = twins(&app, &alice, Some(&team_id)).await;
    for u in [&alice, &bob] {
        ok(&app, u, "entities_get", json!({"id": a})).await;
        ok(&app, u, "entities_get", json!({"id": b})).await;
    }
    assert_eq!(rows(&app).await.len(), 4);

    // entity deleted
    ok(&app, &alice, "entity_delete", json!({"entity_id": a})).await;
    assert!(rows(&app).await.iter().all(|r| r.1 != a));
    late_write(&app, &alice, &a).await;
    assert!(rows(&app).await.iter().all(|r| r.1 != a), "a late increment for a deleted entity writes nothing");

    // Bob leaves: his rows for the space go, Alice's stay, and a late increment writes nothing
    ok(&app, &bob, "vault_leave", json!({"vault_id": team_id})).await;
    let r = rows(&app).await;
    assert!(r.iter().all(|x| x.0 != bob.id.to_string()), "{r:?}");
    assert_eq!(r.len(), 1);
    late_write(&app, &bob, &b).await;
    assert_eq!(rows(&app).await.len(), 1);

    // the space deleted
    ok(&app, &alice, "vault_delete", json!({"vault_id": team_id})).await;
    assert!(rows(&app).await.is_empty());
    late_write(&app, &alice, &b).await;
    assert!(rows(&app).await.is_empty());
}

#[tokio::test]
async fn an_org_one_schema_behind_ranks_as_before_and_records_nothing() {
    let app = TestApp::new().await;
    let u = app.user.clone();
    let (a, b) = twins(&app, &u, None).await;
    let baseline = ids(&ok(&app, &u, "recall", json!({"query": Q})).await);
    // the table really is missing, and the pool serves the org at the schema before it. Tenant 0050 made 0049 the
    // oldest schema the server serves, so this serves the org below that floor, which only a test can do.
    app.db().await.test_raw().query("REMOVE EVENT saved_answer_follows_memory ON memory; REMOVE TABLE saved_answer; REMOVE TABLE entity_heat").await.unwrap().check().unwrap();
    eunomia_backend::pool::test_hooks::serve_at_schema(Some(eunomia_backend::heat::SCHEMA_VERSION - 1));
    app.state.pool.evict(&u.org);
    assert!(!eunomia_backend::heat::enabled(&app.db().await));

    assert_eq!(ids(&ok(&app, &u, "recall", json!({"query": Q})).await), baseline);
    ok(&app, &u, "entities_get", json!({"id": a})).await;
    ok(&app, &u, "entity_relate", json!({"from_id": a, "label": "knows", "to_id": b})).await;
    ok(&app, &u, "reflect", json!({"query": Q})).await;
    ok(&app, &u, "entity_merge", json!({"winner_id": a, "loser_id": b})).await;
    ok(&app, &u, "entity_delete", json!({"entity_id": a})).await;
    ok(&app, &u, "vault_create", json!({"name": "Scratch"})).await;
    ok(&app, &u, "vault_delete", json!({"vault_id": "Scratch"})).await;
    let (status, body) = app.http("PATCH", "/api/settings", Some(json!({"personalise_ranking": false})), true).await;
    assert_eq!(status.as_u16(), 400, "{body}");
    let (status, _) = app.http("GET", "/api/settings", None, true).await;
    assert_eq!(status.as_u16(), 200);
}

#[tokio::test]
async fn the_load_is_an_index_scan() {
    let app = TestApp::new().await;
    let db = app.db().await;
    let plan: Vec<Value> = eunomia_backend::store::heat::EXPLAIN_LOAD
        .on(&db)
        .bind(("user", app.user.id.clone()))
        .bind(("vaults", vec![RecordId::new("vault", "v")]))
        .bind(("entities", vec![RecordId::new("person", "p")]))
        .await
        .unwrap()
        .take(0)
        .unwrap();
    let shown = serde_json::to_string(&plan).unwrap();
    assert!(shown.contains("IndexScan") && shown.contains("entity_heat_user_vault_idx"), "{shown}");
    assert!(!shown.contains("TableScan"), "{shown}");
}

#[tokio::test]
async fn another_orgs_entity_ids_load_no_heat() {
    let app = TestApp::new().await;
    let u = app.user.clone();
    let a = write(&app, &u, "Alpha Ledger", "fact", None).await;
    let vault = personal_vault(&app, &u).await;
    plant(&app, &u, &a, &vault, 9.0, 0).await;
    // someone else asking about the same ids, or about the same entity in a space they are not in, reads nothing
    let eve = common::register(&app.state, "eve@example.com").await;
    let db = app.db().await;
    let read = eunomia_backend::heat::load(&db, &eve.id, &[rid::parse(&vault).unwrap()], &[rid::parse(&a).unwrap()]).await.unwrap().unwrap();
    assert!(read.is_empty(), "{read:?}");
}

/// The update-path script (scripts/tests/update-path.test.sh) asserts that no heat row is an orphan with
/// this query; here it is proved to pass on good rows and to find each kind of orphan.
#[tokio::test]
async fn the_update_path_orphan_query_finds_orphans_and_only_orphans() {
    const ORPHANS: &str = "SELECT count() FROM entity_heat WHERE entity.id = NONE OR [user, vault] NOT IN (SELECT VALUE [user, vault] FROM vault_member WHERE status = 'active') GROUP ALL;";
    let app = TestApp::new().await;
    let u = app.user.clone();
    let a = write(&app, &u, "Alpha Ledger", "fact", None).await;
    let vault = personal_vault(&app, &u).await;
    let orphans = || async {
        test_hooks::settle().await;
        let n: Vec<Value> = app.db().await.test_raw().query(ORPHANS).await.unwrap().take(0).unwrap();
        n.first().map_or(0, |r| r["count"].as_i64().unwrap())
    };
    assert_eq!(orphans().await, 0, "what recording wrote is whole");
    // a row for a person who is not a member of the space
    let eve = common::register(&app.state, "eve@example.com").await;
    plant(&app, &eve, &a, &vault, 1.0, 0).await;
    assert_eq!(orphans().await, 1);
    // a row for an entity that no longer exists
    app.db().await.test_raw().query("DELETE entity_heat; DELETE $e;").bind(("e", rid::parse(&a).unwrap())).await.unwrap().check().unwrap();
    plant(&app, &u, &a, &vault, 1.0, 0).await;
    assert_eq!(orphans().await, 1);
}
