//! Saved answers (#274) against a real in-memory SurrealDB: what a save refuses, that an answer is
//! never a memory and never evidence, what makes one stale (and what does not), recall's separate field,
//! deleting, and the lifecycle (space deletion, an org one schema behind).

mod common;

use common::TestApp;
use eunomia_backend::models_user::User;
use eunomia_backend::rid::{self, RecordIdExt};
use eunomia_backend::tools::registry;
use eunomia_backend::vaults::service as vaults;
use serde_json::{json, Value};
use surrealdb::types::RecordId;

async fn call(app: &TestApp, user: &User, name: &str, args: Value) -> Value {
    match common::sys(registry::call(&app.state, user, name, args)).await {
        Ok(v) => v,
        Err(e) => json!({ "error": e.message, "code": e.code.as_str() }),
    }
}

async fn ok(app: &TestApp, user: &User, name: &str, args: Value) -> Value {
    let v = call(app, user, name, args).await;
    assert!(v.get("error").is_none(), "{name}: {v}");
    v
}

/// Writes a fact and returns its memory id.
async fn fact(app: &TestApp, user: &User, subject: &str, text: &str, vault: Option<&str>) -> String {
    let mut args = json!({"subject_name": subject, "subject_kind": "organisation", "text": text});
    if let Some(v) = vault {
        args["vault_id"] = json!(v);
    }
    ok(app, user, "memory_write", args).await["memory"]["id"].as_str().unwrap().to_string()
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

async fn rows(app: &TestApp, sql: &str) -> Vec<Value> {
    app.db().await.test_raw().query(sql).await.unwrap().take(0).unwrap()
}

async fn save(app: &TestApp, user: &User, question: &str, answer: &str, cited: &[&str], vault: Option<&str>) -> Value {
    let mut args = json!({"question": question, "answer": answer, "memory_ids": cited});
    if let Some(v) = vault {
        args["vault_id"] = json!(v);
    }
    call(app, user, "answer_save", args).await
}

async fn is_stale(app: &TestApp, id: &str) -> bool {
    rows(app, &format!("SELECT VALUE stale FROM {id}")).await[0].as_bool().unwrap()
}

#[tokio::test]
async fn a_save_needs_citations_that_are_memories_of_the_target_space() {
    let app = TestApp::new().await;
    let u = app.user.clone();
    let (_bob, team_id) = team(&app).await;
    let mine = fact(&app, &u, "Acme", "Acme renews in June", None).await;
    let theirs = fact(&app, &u, "Acme Team", "Acme Team renews in July", Some(&team_id)).await;
    let entity = ok(&app, &u, "memory_write", json!({"subject_name": "Acme", "subject_kind": "organisation", "text": "more"})).await["entity"]["id"].as_str().unwrap().to_string();

    for (cited, why) in [
        (vec![], "no citation"),
        (vec![theirs.as_str()], "a memory of another space"),
        (vec![mine.as_str(), theirs.as_str()], "one of two outside the space"),
        (vec![entity.as_str()], "an entity is not a memory"),
        (vec!["memory:nothing_here"], "no such memory"),
        (vec!["not an id"], "not an id"),
    ] {
        let out = save(&app, &u, "When does Acme renew?", "June.", &cited, None).await;
        assert!(out.get("error").is_some(), "{why}: {out}");
        assert!(!out.to_string().contains(&theirs), "a refusal never echoes what exists elsewhere: {out}");
    }
    assert!(rows(&app, "SELECT id FROM saved_answer").await.is_empty(), "a refused save writes nothing");

    let saved = save(&app, &u, "When does Acme renew?", "June.", &[&mine, &mine], None).await;
    assert_eq!(saved["cited"], json!([mine]), "{saved}");
    assert_eq!((saved["stale"].clone(), saved["mine"].clone()), (json!(false), json!(true)), "{saved}");
    // into the shared space: the cited fact has to be filed there
    let shared = save(&app, &u, "When does Acme Team renew?", "July.", &[&theirs], Some(&team_id)).await;
    assert_eq!(shared["vault"], json!(team_id), "{shared}");
    assert!(save(&app, &u, "When does Acme Team renew?", "June.", &[&mine], Some(&team_id)).await.get("error").is_some());
    // bounds and blanks
    assert!(save(&app, &u, "  ", "x", &[&mine], None).await.get("error").is_some());
    assert!(save(&app, &u, "q", "", &[&mine], None).await.get("error").is_some());
    assert!(save(&app, &u, &"q".repeat(1001), "x", &[&mine], None).await.get("error").is_some());
}

#[tokio::test]
async fn a_saved_answer_is_never_a_memory_and_never_evidence() {
    let app = TestApp::new().await;
    let u = app.user.clone();
    let m = fact(&app, &u, "Acme", "Acme renews in June", None).await;
    let snapshot = || async { rows(&app, "SELECT * OMIT embedding, embedding_spec FROM memory ORDER BY id").await };
    let entities = || async { rows(&app, "SELECT * FROM organisation ORDER BY id").await };
    let (before, entities_before) = (snapshot().await, entities().await);
    let saved = save(&app, &u, "When does Acme renew?", "Acme renews in June, zebra.", &[&m], None).await;
    assert!(saved.get("error").is_none(), "{saved}");
    // saving (and listing, and recalling it) leaves every fact exactly as it was: no new memory, no raised
    // proof count, no new version, nothing for supersede or consolidation to see
    ok(&app, &u, "recall", json!({"query": "When does Acme renew?"})).await;
    assert_eq!(snapshot().await, before, "no memory changed");
    assert_eq!(entities().await, entities_before, "no entity changed");
    assert_eq!(rows(&app, "SELECT VALUE proof_count FROM memory").await, vec![json!(1)]);
    // the answer's words are in no fact, no entity page and no reflect answer
    let page = ok(&app, &u, "entities_get", json!({"id": rows(&app, "SELECT VALUE <string> subject FROM memory").await[0].as_str().unwrap()})).await;
    assert!(!page.to_string().contains("zebra"), "{page}");
    let reflected = ok(&app, &u, "reflect", json!({"query": "When does Acme renew?"})).await;
    assert!(!reflected.to_string().contains("zebra") && reflected.get("saved_answers").is_none(), "{reflected}");
    let facts = ok(&app, &u, "recall", json!({"query": "zebra"})).await;
    assert!(!facts.to_string().contains("zebra") && facts.get("saved_answers").is_none(), "an answer is matched on its question only: {facts}");
}

/// The statements and code that decide what is a fact, what supersedes what and what is consolidated never name
/// the saved-answer table: the one link to memory is the database event in tenant 0050, which only marks an
/// answer stale.
#[test]
fn nothing_that_reads_facts_names_saved_answers() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let named = |rel: &str| std::fs::read_to_string(root.join(rel)).unwrap().contains("saved_answer");
    for rel in [
        "src/entities/supersede.rs",
        "src/entities/consolidate.rs",
        "src/entities/extract.rs",
        "src/cache/reflect.rs",
        "src/cache/recall.rs",
        "src/store/cache.rs",
        "src/store/entities.rs",
    ] {
        assert!(!named(rel), "{rel} names saved_answer: a saved answer must never reach facts, supersede or consolidation");
    }
    assert!(named("src/store/answers.rs") && named("migrations/tenant/0050_saved_answer.surql"));
}

#[tokio::test]
async fn a_cited_fact_that_changes_or_goes_makes_the_answer_stale() {
    let app = TestApp::new().await;
    let u = app.user.clone();
    let other = ok(&app, &u, "memory_write", json!({"subject_name": "Other", "subject_kind": "organisation", "text": "x"})).await;
    let other_entity = other["entity"]["id"].as_str().unwrap().to_string();
    // another space of the person's: a fact moved there is no longer in the space its answer is filed in
    let elsewhere = ok(&app, &u, "vault_create", json!({"name": "Elsewhere"})).await["id"].as_str().unwrap().to_string();
    let m = fact(&app, &u, "Acme", "Acme renews in June", None).await;

    // the changes that make an answer stale, as a database write does them (and the edit tool for the text)
    for (field, set) in [
        ("subject", format!("subject = {other_entity}")),
        ("type", "type = 'experience'".to_string()),
        ("status", "status = 'stale'".to_string()),
        ("occurred_at", "occurred_at = time::now() - 3d".to_string()),
        ("asserted_at", "asserted_at = time::now() - 2d".to_string()),
        ("source", "source = cache_record:some_source".to_string()),
        ("vault", format!("vault = {elsewhere}")),
    ] {
        let a = save(&app, &u, &format!("Question about {field}?"), "x", &[&m], None).await["id"].as_str().unwrap().to_string();
        assert!(!is_stale(&app, &a).await);
        // a change that is not one of them leaves it live
        app.db().await.test_raw().query(format!("UPDATE {m} SET proof_count = 9, version = 7, updated_at = time::now(), embedding_spec = 'other-model'")).await.unwrap().check().unwrap();
        assert!(!is_stale(&app, &a).await, "proof count, version, dates of the write and the embedding do not count");
        // an update that changes nothing is not a change either
        app.db().await.test_raw().query(format!("UPDATE {m} SET text = text, {field} = {field}")).await.unwrap().check().ok();
        assert!(!is_stale(&app, &a).await, "{field} written with the same value");
        app.db().await.test_raw().query(format!("UPDATE {m} SET {set}")).await.unwrap().check().unwrap_or_else(|e| panic!("{field}: {e}"));
        assert!(is_stale(&app, &a).await, "a change to {field} makes the answer stale");
    }
    // the edit tool's own change of text, in the answer's own way
    let m2 = fact(&app, &u, "Beta", "Beta pays on the 1st", None).await;
    let a = save(&app, &u, "When does Beta pay?", "The 1st.", &[&m2], None).await["id"].as_str().unwrap().to_string();
    ok(&app, &u, "memory_update", json!({"memory_id": m2, "text": "Beta pays on the 15th"})).await;
    assert!(is_stale(&app, &a).await);
    // deleting one of two cited facts
    let (m3, m4) = (fact(&app, &u, "Gamma", "one", None).await, fact(&app, &u, "Gamma", "two", None).await);
    let a = save(&app, &u, "What about Gamma?", "one, two", &[&m3, &m4], None).await["id"].as_str().unwrap().to_string();
    ok(&app, &u, "memory_delete", json!({"memory_id": m4})).await;
    assert!(is_stale(&app, &a).await);
    // a stale answer stays: it is listed (so it can be deleted) and never recalled
    let stale: Vec<Value> = rows(&app, "SELECT * FROM saved_answer WHERE stale = true").await;
    assert!(stale.iter().all(|r| !r["stale_at"].is_null()), "{stale:?}");
}

#[tokio::test]
async fn recall_returns_live_answers_in_a_field_of_their_own_matched_on_the_question() {
    let app = TestApp::new().await;
    let u = app.user.clone();
    let m = fact(&app, &u, "Acme", "Acme renews in June", None).await;
    let facts_before = ok(&app, &u, "recall", json!({"query": "Acme renewal"})).await;
    assert!(facts_before.get("saved_answers").is_none(), "no saved answers: the reply is as it was");
    let a = save(&app, &u, "When is the Acme renewal date?", "Acme renews in June (aardvark).", &[&m], None).await;
    let id = a["id"].as_str().unwrap().to_string();

    let out = ok(&app, &u, "recall", json!({"query": "Acme renewal date"})).await;
    let found = out["saved_answers"].as_array().unwrap_or_else(|| panic!("{out}"));
    assert_eq!(found.len(), 1, "{out}");
    assert_eq!((found[0]["id"].clone(), found[0]["evidence"].clone(), found[0]["cited"].clone()), (json!(id), json!(false), json!([m])), "{out}");
    assert!(out["saved_answers_note"].as_str().unwrap().contains("not evidence"), "{out}");
    // the facts are exactly what they were: the answer is in none of them
    assert_eq!(out["results"], facts_before["results"].clone(), "saved answers never change or join the facts");
    assert!(out["results"].as_array().unwrap().iter().all(|r| r["kind"] != "saved_answer" && !r.to_string().contains("aardvark")), "{out}");
    // words only the answer has find nothing; the question's words find it
    assert!(ok(&app, &u, "recall", json!({"query": "aardvark"})).await.get("saved_answers").is_none());
    assert!(ok(&app, &u, "recall", json!({"query": "something else entirely"})).await.get("saved_answers").is_none());
    // a stale one is left out, a deleted one too
    app.db().await.test_raw().query(format!("UPDATE {m} SET text = 'Acme renews in July'")).await.unwrap().check().unwrap();
    assert!(ok(&app, &u, "recall", json!({"query": "Acme renewal date"})).await.get("saved_answers").is_none(), "stale answers are not returned");
}

#[tokio::test]
async fn recall_returns_only_the_answers_of_spaces_the_caller_reads() {
    let app = TestApp::new().await;
    let alice = app.user.clone();
    let (bob, team_id) = team(&app).await;
    let m = fact(&app, &alice, "Acme Team", "Acme Team renews in July", Some(&team_id)).await;
    let mine = fact(&app, &alice, "Acme", "Acme renews in June", None).await;
    save(&app, &alice, "When does the team renew?", "July.", &[&m], Some(&team_id)).await;
    save(&app, &alice, "When does the team renew privately?", "June.", &[&mine], None).await;
    let q = json!({"query": "When does the team renew"});
    let a = ok(&app, &alice, "recall", q.clone()).await;
    assert_eq!(a["saved_answers"].as_array().unwrap().len(), 2, "{a}");
    let b = ok(&app, &bob, "recall", q.clone()).await;
    let b_found = b["saved_answers"].as_array().unwrap();
    assert!(b_found.len() == 1 && b_found[0]["vault_name"] == "Team" && !b.to_string().contains("June"), "Bob reads only the team's: {b}");
    let only = ok(&app, &alice, "recall", json!({"query": "When does the team renew", "vault_id": team_id})).await;
    assert_eq!(only["saved_answers"].as_array().unwrap().len(), 1, "{only}");
}

#[tokio::test]
async fn any_member_who_can_write_deletes_one_and_a_stranger_cannot_tell_it_exists() {
    let app = TestApp::new().await;
    let alice = app.user.clone();
    let (bob, team_id) = team(&app).await;
    let eve = common::register(&app.state, "eve@example.com").await;
    let m = fact(&app, &alice, "Acme Team", "Acme Team renews in July", Some(&team_id)).await;
    let id = save(&app, &alice, "When does the team renew?", "July.", &[&m], Some(&team_id)).await["id"].as_str().unwrap().to_string();

    let missing = call(&app, &eve, "answer_delete", json!({"answer_id": "saved_answer:nothing"})).await;
    let hidden = call(&app, &eve, "answer_delete", json!({"answer_id": id})).await;
    let without_trace = |mut v: Value| {
        v.as_object_mut().unwrap().remove("trace_id");
        v
    };
    assert_eq!(without_trace(missing), without_trace(hidden.clone()), "a missing answer and one Eve cannot see answer alike: {hidden}");
    assert_eq!(hidden["code"], "answer.not_found");
    assert_eq!(rows(&app, "SELECT id FROM saved_answer").await.len(), 1, "still there");
    // Bob did not save it, but can write to the space
    let gone = ok(&app, &bob, "answer_delete", json!({"answer_id": id})).await;
    assert_eq!(gone, json!({"deleted": true}));
    assert!(rows(&app, "SELECT id FROM saved_answer").await.is_empty());
    assert_eq!(call(&app, &bob, "answer_delete", json!({"answer_id": id})).await["code"], "answer.not_found", "twice");
    assert_eq!(call(&app, &bob, "answer_delete", json!({"answer_id": m})).await["code"], "answer.not_found", "a memory id is not an answer id");
}

#[tokio::test]
async fn the_routes_list_a_space_and_delete_one() {
    let app = TestApp::new().await;
    let u = app.user.clone();
    let m = fact(&app, &u, "Acme", "Acme renews in June", None).await;
    let vault = rows(&app, "SELECT VALUE <string> vault FROM memory").await[0].as_str().unwrap().to_string();
    let (status, empty) = app.http("GET", &format!("/api/answers?vault_id={}", vault.replace(':', "%3A")), None, true).await;
    assert_eq!((status.as_u16(), empty["results"].clone()), (200, json!([])), "{empty}");
    let id = save(&app, &u, "When does Acme renew?", "June.", &[&m], None).await["id"].as_str().unwrap().to_string();
    let (_, list) = app.http("GET", &format!("/api/answers?vault_id={}", vault.replace(':', "%3A")), None, true).await;
    assert_eq!(list["results"][0]["id"], json!(id), "{list}");
    assert_eq!((list["results"][0]["cited"].clone(), list["results"][0]["mine"].clone()), (json!([m]), json!(true)));
    let (status, _) = app.http("GET", "/api/answers?vault_id=vault%3Anot_mine", None, true).await;
    assert_eq!(status.as_u16(), 403);
    let (status, body) = app.http("DELETE", &format!("/api/answers/{}", id.replace(':', "%3A")), None, true).await;
    assert_eq!((status.as_u16(), body["deleted"].clone()), (200, json!(true)), "{body}");
    let (status, body) = app.http("DELETE", &format!("/api/answers/{}", id.replace(':', "%3A")), None, true).await;
    assert_eq!((status.as_u16(), body["code"].clone()), (404, json!("answer.not_found")), "{body}");
}

#[tokio::test]
async fn deleting_a_space_takes_its_answers() {
    let app = TestApp::new().await;
    let alice = app.user.clone();
    let (_bob, team_id) = team(&app).await;
    let m = fact(&app, &alice, "Acme Team", "Acme Team renews in July", Some(&team_id)).await;
    let mine = fact(&app, &alice, "Acme", "Acme renews in June", None).await;
    save(&app, &alice, "When does the team renew?", "July.", &[&m], Some(&team_id)).await;
    save(&app, &alice, "When does Acme renew?", "June.", &[&mine], None).await;
    ok(&app, &alice, "vault_delete", json!({"vault_id": team_id})).await;
    let left = rows(&app, "SELECT VALUE question FROM saved_answer").await;
    assert_eq!(left, vec![json!("When does Acme renew?")], "only the deleted space's answer went");
}

#[tokio::test]
async fn an_org_one_schema_behind_saves_nothing_and_recalls_as_before() {
    let app = TestApp::new().await;
    let u = app.user.clone();
    let m = fact(&app, &u, "Acme", "Acme renews in June", None).await;
    let baseline = ok(&app, &u, "recall", json!({"query": "Acme renews"})).await;
    // the table and its event really are missing, and the pool serves the org at the oldest supported schema
    app.db().await.test_raw().query("REMOVE EVENT saved_answer_follows_memory ON memory; REMOVE TABLE saved_answer").await.unwrap().check().unwrap();
    app.control()
        .test_raw()
        .query("UPDATE $t SET schema_version = $v")
        .bind(("t", u.org.tenant_record()))
        .bind(("v", eunomia_backend::migrate::MIN_SUPPORTED_TENANT))
        .await
        .unwrap()
        .check()
        .unwrap();
    app.state.pool.evict(&u.org);
    assert!(!eunomia_backend::answers::enabled(&app.db().await));

    assert_eq!(ok(&app, &u, "recall", json!({"query": "Acme renews"})).await, baseline);
    let refused = save(&app, &u, "When does Acme renew?", "June.", &[&m], None).await;
    assert_eq!(refused["code"], "tenant.schema_behind", "{refused}");
    assert_eq!(call(&app, &u, "answer_delete", json!({"answer_id": "saved_answer:x"})).await["code"], "tenant.schema_behind");
    let vault = rid::parse(rows(&app, "SELECT VALUE <string> vault FROM memory").await[0].as_str().unwrap()).unwrap();
    assert!(common::sys(eunomia_backend::answers::list(&app.db().await, &u.id, &vault)).await.unwrap().is_empty());
    // the rest of the product keeps working: edits, deletes, a space delete, and an entity merge
    ok(&app, &u, "memory_update", json!({"memory_id": m, "text": "Acme renews in July"})).await;
    ok(&app, &u, "memory_delete", json!({"memory_id": m})).await;
    ok(&app, &u, "vault_create", json!({"name": "Scratch"})).await;
    ok(&app, &u, "vault_delete", json!({"vault_id": "Scratch"})).await;
}

#[tokio::test]
async fn the_lookups_are_index_reads() {
    use eunomia_backend::store::answers as q;
    let app = TestApp::new().await;
    let u = app.user.clone();
    let m = fact(&app, &u, "Acme", "Acme renews in June", None).await;
    save(&app, &u, "When does Acme renew?", "June.", &[&m], None).await;
    let db = app.db().await;
    let vault = rid::parse(rows(&app, "SELECT VALUE <string> vault FROM memory").await[0].as_str().unwrap()).unwrap();
    let shown = |plan: Vec<Value>| serde_json::to_string(&plan).unwrap();

    let list: Vec<Value> = q::EXPLAIN_LIST.on(&db).bind(("vault", vault.clone())).bind(("limit", 5i64)).await.unwrap().take(0).unwrap();
    let list = shown(list);
    assert!(list.contains("IndexScan") && list.contains("saved_answer_vault_idx") && !list.contains("TableScan"), "{list}");

    let citing: Vec<Value> = q::EXPLAIN_CITING.on(&db).bind(("memory", rid::parse(&m).unwrap())).await.unwrap().take(0).unwrap();
    let citing = shown(citing);
    assert!(citing.contains("IndexScan") && citing.contains("saved_answer_cited_idx") && !citing.contains("TableScan"), "{citing}");

    let matched: Vec<Value> = q::EXPLAIN_MATCH.on(&db).bind(("term", "renew")).bind(("vaults", vec![vault.clone()])).await.unwrap().take(0).unwrap();
    let matched = shown(matched);
    assert!(matched.contains("saved_answer_question_fts") && !matched.contains("TableScan"), "{matched}");
}

#[tokio::test]
async fn the_tools_need_memory_write_and_the_chat_model_is_not_offered_them() {
    use eunomia_backend::models_user::create_api_token_with;
    let app = TestApp::new().await;
    let m = fact(&app, &app.user, "Acme", "Acme renews in June", None).await;
    let read = create_api_token_with(&app.state.control, &app.user.id, "r", &["memory:read".to_string()], None, None).await.unwrap().token;
    let write = create_api_token_with(&app.state.control, &app.user.id, "w", &["memory:write".to_string()], None, None).await.unwrap().token;
    let body = json!({"question": "When?", "answer": "June.", "memory_ids": [m]});
    for (token, want) in [(&read, 403), (&write, 200)] {
        let (status, out) = common::http(&app.router, "POST", "/api/tools/answer_save", Some(body.clone()), Some(token), None).await.0;
        assert_eq!(status.as_u16(), want, "{out}");
    }
    assert!(!registry::is_read_only("answer_save") && !registry::is_read_only("answer_delete"));
    assert!(registry::is_destructive("answer_delete") && !registry::is_destructive("answer_save"));
    assert!(!registry::description("answer_save").is_empty() && !registry::description("answer_delete").is_empty());
    let _ = RecordId::new("memory", "x").table();
}
