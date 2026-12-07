//! `dream` (#276): a bounded tidy-up pass an agent runs on a space, with undo. The worklist is the stored
//! health report re-checked against current rows; a run holds what was changed with its id and nothing else;
//! every limit and refusal writes nothing; undo reverts newest first and skips what someone changed since.
//! A tool's own refusals come back as `{error, code}` values; only a missing scope is an `Err`.

mod common;

use common::TestApp;
use eunomia_backend::health;
use eunomia_backend::rid::RecordIdExt;
use eunomia_backend::models_user::{create_api_token_with, User};
use eunomia_backend::tools::registry;
use serde_json::{json, Value};

async fn personal(app: &TestApp) -> String {
    let list = app.tool("vault_list", json!({})).await;
    list["results"].as_array().unwrap().iter().find(|v| v["kind"] == "personal").unwrap()["id"].as_str().unwrap().to_string()
}

fn ok(v: Value) -> Value {
    assert!(v.get("error").is_none(), "{v}");
    v
}

async fn sql(app: &TestApp, q: &str) {
    app.db().await.test_raw().query(q).await.unwrap_or_else(|e| panic!("{q}: {e}")).check().unwrap_or_else(|e| panic!("{q}: {e}"));
}

async fn rows(app: &TestApp, q: &str) -> Vec<Value> {
    app.db().await.test_raw().query(q).await.unwrap_or_else(|e| panic!("{q}: {e}")).take::<Vec<Value>>(0).unwrap_or_else(|e| panic!("{q}: {e}"))
}

/// A tool call as `who`, with every scope (what a browser session has).
async fn call(app: &TestApp, who: &User, tool: &str, args: Value) -> Value {
    common::sys(registry::call(&app.state, who, tool, args)).await.unwrap_or_else(|e| panic!("{tool}: {}", e.message))
}

async fn write(app: &TestApp, who: &User, vault: &str, name: &str, kind: &str, text: &str) -> String {
    let w = ok(call(app, who, "memory_write", json!({"vault_id": vault, "subject_name": name, "subject_kind": kind, "text": text, "type": "world"})).await);
    w["entity"]["id"].as_str().unwrap().to_string()
}

/// Runs the health job's work for `vault` now.
async fn report(app: &TestApp, vault: &str) {
    let org = app.state.org(&app.user.org).await.unwrap();
    health::run(&org, &eunomia_backend::rid::parse(vault).unwrap(), 1, 1).await.unwrap();
}

/// A second person in the same install, an accepted member of `vault`.
async fn member(app: &TestApp, vault: &str, email: &str) -> User {
    let who = common::register(&app.state, email).await;
    ok(app.tool("vault_invite", json!({"vault_id": vault, "email": email})).await);
    ok(call(app, &who, "vault_accept_invitation", json!({"vault_id": vault})).await);
    who
}

/// A space with a stored report and every kind of finding: Alice (3 facts, one naming Acme Pty) is a
/// missing link and has no links; Acme Pty has one fact (thin); Loner has 2 facts and no links; Thinny has
/// one; Robert (alias Bob) and Bob are likely duplicates.
struct Planted {
    vault: String,
    alice: String,
    acme: String,
    loner: String,
    thinny: String,
    robert: String,
    bob: String,
}

async fn plant(app: &TestApp) -> Planted {
    let vault = personal(app).await;
    let u = &app.user;
    let alice = write(app, u, &vault, "Alice", "person", "Alice works with Acme Pty on the new roof").await;
    write(app, u, &vault, "Alice", "person", "Alice drives a ute").await;
    write(app, u, &vault, "Alice", "person", "Alice likes tea").await;
    let acme = write(app, u, &vault, "Acme Pty", "organisation", "Acme Pty is a roofer").await;
    let loner = write(app, u, &vault, "Loner", "person", "Loner keeps to himself").await;
    write(app, u, &vault, "Loner", "person", "Loner has a dog").await;
    let thinny = write(app, u, &vault, "Thinny", "person", "Thinny is new").await;
    let robert = write(app, u, &vault, "Robert", "person", "Robert is a builder").await;
    let bob = write(app, u, &vault, "Bob", "person", "Bob is a builder").await;
    sql(app, "UPDATE person SET aliases = ['Bob'] WHERE name = 'Robert'").await;
    report(app, &vault).await;
    Planted { vault, alice, acme, loner, thinny, robert, bob }
}

async fn dream(app: &TestApp, vault: &str, extra: Value) -> Value {
    let mut args = json!({"vault_id": vault});
    for (k, v) in extra.as_object().cloned().unwrap_or_default() {
        args[k] = v;
    }
    app.tool("dream", args).await
}

async fn open_run(app: &TestApp, vault: &str) -> String {
    ok(dream(app, vault, json!({})).await)["run_id"].as_str().unwrap().to_string()
}

fn kinds(d: &Value) -> Vec<String> {
    d["items"].as_array().unwrap().iter().map(|i| i["kind"].as_str().unwrap().to_string()).collect()
}

fn item_ids(i: &Value) -> Vec<String> {
    i["entities"].as_array().unwrap().iter().map(|e| e["id"].as_str().unwrap().to_string()).collect()
}

fn has_item(d: &Value, kind: &str, id: &str) -> bool {
    d["items"].as_array().unwrap().iter().any(|i| i["kind"] == kind && item_ids(i).iter().any(|x| x == id))
}

/// What `dream` must never change: entities, facts and links.
async fn counts(app: &TestApp) -> Value {
    rows(app, "RETURN [{ m: count((SELECT id FROM memory)), l: count((SELECT id FROM relates_to)), p: count((SELECT id FROM person)), o: count((SELECT id FROM organisation)) }]")
        .await
        .into_iter()
        .next()
        .unwrap()
}

async fn links(app: &TestApp) -> Vec<Value> {
    rows(app, "SELECT <string> in AS from_id, <string> out AS to_id, label FROM relates_to ORDER BY label").await
}

/// The refusal as a client sees it, without the per-request trace id.
fn refusal(v: &Value) -> (Value, Value) {
    assert!(v.get("error").is_some(), "expected a refusal: {v}");
    (v["error"].clone(), v["code"].clone())
}

fn says(v: &Value, text: &str) {
    let (msg, _) = refusal(v);
    assert!(msg.as_str().unwrap().contains(text), "wanted {text:?} in {v}");
}

/// The runs, with what a test needs of each (record ids inside `changes` stay in the database).
async fn run_rows(app: &TestApp) -> Vec<Value> {
    rows(
        app,
        "SELECT <string> id AS id, <string> user AS user, array::len(changes) AS n, changes.kind AS kinds, changes.field AS fields, \
         changes[0].prev AS prev0, changes[0].new AS new0, undone_at != NONE AS undone, live_key != NONE AS live FROM dream_run ORDER BY started_at",
    )
    .await
}

#[tokio::test]
async fn dream_lists_the_planted_findings_hottest_first_and_changes_nothing() {
    let app = TestApp::new().await;
    let p = plant(&app).await;
    let before = counts(&app).await;

    let d = ok(dream(&app, &p.vault, json!({})).await);
    assert_eq!(d["status"], "ready", "{d}");
    assert!(d["run_id"].as_str().unwrap().starts_with("dream_run:"), "{d}");
    assert!(d["ends_at"].is_string() && d["computed_at"].is_string(), "{d}");
    assert_eq!(d["notice"], eunomia_backend::dream::UNTRUSTED);
    assert!(registry::description("dream").contains(eunomia_backend::dream::UNTRUSTED), "the tool description carries the warning too");

    let k = kinds(&d);
    for want in ["missing_link", "likely_duplicate", "no_links", "thin"] {
        assert!(k.contains(&want.to_string()), "{want} in {k:?}: {d}");
    }
    // the hottest entities first: Alice has the most facts, so her missing link leads
    let first = &d["items"][0];
    assert_eq!(first["kind"], "missing_link", "{d}");
    assert_eq!(item_ids(first), [p.alice.clone(), p.acme.clone()]);
    assert!(first["evidence"]["text"].as_str().unwrap().contains("Acme Pty"), "{first}");
    assert!(first["how"].as_str().unwrap().contains("entity_relate"), "{first}");
    // current names and visible aliases come with the ids
    let dup = d["items"].as_array().unwrap().iter().find(|i| i["kind"] == "likely_duplicate").unwrap();
    assert!(dup["how"].as_str().unwrap().contains("without `run_id`"), "{dup}");
    let robert = dup["entities"].as_array().unwrap().iter().find(|e| e["name"] == "Robert").unwrap();
    assert_eq!(robert["aliases"], json!(["Bob"]));
    assert!(dup.get("evidence").is_none(), "a duplicate carries names and aliases only: {dup}");
    assert_eq!(d["checks"]["missing_link"], json!({"total": 1, "sampled": false}), "{d}");
    assert_eq!(d["checks"]["likely_duplicate"]["total"], 1);

    // no entity, fact or link changed, and the only new row is the run
    assert_eq!(counts(&app).await, before);
    assert_eq!(run_rows(&app).await.len(), 1);

    // focus: only what involves that entity; limit: at most that many
    let f = ok(dream(&app, &p.vault, json!({"focus": p.loner})).await);
    assert_eq!(f["run_id"], d["run_id"], "the same open run");
    assert!(!f["items"].as_array().unwrap().is_empty(), "{f}");
    assert!(f["items"].as_array().unwrap().iter().all(|i| item_ids(i).contains(&p.loner)), "{f}");
    let one = ok(dream(&app, &p.vault, json!({"limit": 1})).await);
    assert_eq!(one["items"].as_array().unwrap().len(), 1);
    // a limit above the maximum is held to it
    let many = ok(dream(&app, &p.vault, json!({"limit": 5000})).await);
    assert!(many["items"].as_array().unwrap().len() <= eunomia_backend::dream::MAX_LIMIT);
    assert_eq!(counts(&app).await, before);
}

#[tokio::test]
async fn what_changed_since_the_report_is_not_returned() {
    let app = TestApp::new().await;
    let p = plant(&app).await;
    // the pair is linked, an entity is deleted, a thin entity gets a second fact: all after the report was computed
    ok(app.tool("entity_relate", json!({"from_id": p.alice, "to_id": p.acme, "label": "works_with"})).await);
    ok(app.tool("entity_delete", json!({"entity_id": p.loner})).await);
    write(&app, &app.user, &p.vault, "Thinny", "person", "Thinny has a van").await;
    let d = ok(dream(&app, &p.vault, json!({})).await);
    assert!(!kinds(&d).contains(&"missing_link".to_string()), "the pair is linked now: {d}");
    assert!(d["items"].as_array().unwrap().iter().all(|i| !item_ids(i).contains(&p.loner)), "Loner is gone: {d}");
    assert!(!has_item(&d, "thin", &p.thinny), "Thinny has two facts now: {d}");
    assert!(!has_item(&d, "no_links", &p.alice) && !has_item(&d, "no_links", &p.acme), "Alice and Acme are linked now: {d}");
    // the stored report is only ever narrowed: Thinny was thin when it was made, so she is not newly "no links"
    assert!(!has_item(&d, "no_links", &p.thinny), "{d}");
    assert!(kinds(&d).contains(&"likely_duplicate".to_string()), "{d}");
}

#[tokio::test]
async fn a_space_with_no_report_is_pending_and_opens_no_run() {
    let app = TestApp::new().await;
    let vault = personal(&app).await;
    let d = ok(dream(&app, &vault, json!({})).await);
    assert_eq!(d["status"], "pending", "{d}");
    assert_eq!(d["note"], eunomia_backend::dream::PENDING_NOTE);
    assert!(d.get("run_id").is_none());
    assert!(run_rows(&app).await.is_empty());
}

#[tokio::test]
async fn two_dreams_at_once_get_the_same_run() {
    let app = TestApp::new().await;
    let p = plant(&app).await;
    let (a, b) = tokio::join!(dream(&app, &p.vault, json!({})), dream(&app, &p.vault, json!({})));
    let (a, b) = (ok(a), ok(b));
    assert_eq!((&a["run_id"], &a["ends_at"]), (&b["run_id"], &b["ends_at"]), "{a} {b}");
    assert_eq!(run_rows(&app).await.len(), 1, "one run exists");
}

#[tokio::test]
async fn a_link_made_with_the_run_is_recorded_and_undo_removes_it_and_touches_no_fact() {
    let app = TestApp::new().await;
    let p = plant(&app).await;
    // a link that existed before the run
    ok(app.tool("entity_relate", json!({"from_id": p.alice, "to_id": p.loner, "label": "knows"})).await);
    let facts = rows(&app, "SELECT <string> id AS id, text FROM memory ORDER BY id").await;
    let run = open_run(&app, &p.vault).await;

    let made = ok(app.tool("entity_relate", json!({"from_id": p.alice, "to_id": p.acme, "label": "works_with", "run_id": run})).await);
    assert_eq!(made["label"], "works_with", "{made}");
    // the same link again, and the one that existed before the run: nothing more is recorded
    ok(app.tool("entity_relate", json!({"from_id": p.alice, "to_id": p.acme, "label": "works_with", "run_id": run})).await);
    ok(app.tool("entity_relate", json!({"from_id": p.alice, "to_id": p.loner, "label": "knows", "run_id": run})).await);
    let r = run_rows(&app).await;
    assert_eq!((r[0]["n"].as_i64(), r[0]["kinds"].clone()), (Some(1), json!(["link"])), "{r:?}");
    assert_eq!(links(&app).await.len(), 2);

    let undone = ok(app.tool("dream_undo", json!({"vault_id": p.vault, "run_id": run})).await);
    assert_eq!((undone["undone"].as_u64(), undone["skipped"].as_array().map(Vec::len)), (Some(1), Some(0)), "{undone}");
    let left = links(&app).await;
    assert_eq!(left.len(), 1, "the link that existed before the run survives: {left:?}");
    assert_eq!(left[0]["label"], "knows");
    assert_eq!(rows(&app, "SELECT <string> id AS id, text FROM memory ORDER BY id").await, facts, "every fact is as it was");
    // the run is finished and closed, and a second undo is refused
    let r = run_rows(&app).await;
    assert_eq!((r[0]["undone"].as_bool(), r[0]["live"].as_bool()), (Some(true), Some(false)), "{r:?}");
    says(&app.tool("dream_undo", json!({"vault_id": p.vault, "run_id": run})).await, "already undone");
    // and the next dream is a new run beside the closed one (rows with no live key coexist)
    let next = open_run(&app, &p.vault).await;
    assert_ne!(next, run);
    assert_eq!(run_rows(&app).await.len(), 2);
}

#[tokio::test]
async fn an_edit_made_with_the_run_records_each_changed_field_and_undo_puts_them_back() {
    let app = TestApp::new().await;
    let p = plant(&app).await;
    let run = open_run(&app, &p.vault).await;
    let e = ok(app.tool("entity_update", json!({"entity_id": p.loner, "name": "Loner Ltd", "aliases": ["The Loner", "L"], "summary": "Keeps to himself", "run_id": run})).await);
    assert_eq!(e["name"], "Loner Ltd", "{e}");
    // a field set to what it already is records nothing
    ok(app.tool("entity_update", json!({"entity_id": p.loner, "name": "Loner Ltd", "run_id": run})).await);
    let r = run_rows(&app).await;
    assert_eq!(r[0]["n"], 3, "name, summary and aliases: {r:?}");
    assert_eq!(r[0]["fields"], json!(["name", "summary", "aliases"]), "{r:?}");
    assert_eq!((r[0]["prev0"].as_str(), r[0]["new0"].as_str()), (Some("Loner"), Some("Loner Ltd")));

    let undone = ok(app.tool("dream_undo", json!({"vault_id": p.vault, "run_id": run})).await);
    assert_eq!((undone["undone"].as_u64(), undone["skipped"].as_array().map(Vec::len)), (Some(3), Some(0)), "{undone}");
    let back = rows(&app, "SELECT name, aliases, summary FROM person WHERE name = 'Loner'").await;
    assert_eq!(back.len(), 1, "{back:?}");
    assert_eq!(back[0]["aliases"], json!([]));
    assert_eq!(back[0]["summary"], "");
}

#[tokio::test]
async fn a_reason_a_merge_and_a_bad_run_are_refused_and_write_nothing() {
    let app = TestApp::new().await;
    let p = plant(&app).await;
    let run = open_run(&app, &p.vault).await;
    let before = counts(&app).await;

    let with_reason = app.tool("entity_relate", json!({"from_id": p.alice, "to_id": p.acme, "label": "works_with", "reason": "she said so", "run_id": run})).await;
    assert_eq!(refusal(&with_reason).0, eunomia_backend::dream::REASON_REFUSAL);
    let merge = app.tool("entity_merge", json!({"winner_id": p.robert, "loser_id": p.bob, "run_id": run})).await;
    assert_eq!(refusal(&merge).0, eunomia_backend::dream::MERGE_REFUSAL);
    assert_eq!(counts(&app).await, before, "nothing was written or merged");
    assert_eq!(run_rows(&app).await[0]["n"], 0);
    // without a run id a merge still works as it did
    ok(app.tool("entity_merge", json!({"winner_id": p.robert, "loser_id": p.bob})).await);
}

/// Unknown, expired, undone, foreign and in another space: one error for all, from every tool that takes a run id.
#[tokio::test]
async fn an_unknown_expired_undone_or_foreign_run_gets_one_error_and_nothing_is_written() {
    let app = TestApp::new().await;
    let team = ok(app.tool("vault_create", json!({"name": "Team", "kind": "org"})).await)["id"].as_str().unwrap().to_string();
    let bob = member(&app, &team, "bob@example.com").await;
    let alice = write(&app, &app.user, &team, "Alice", "person", "Alice works with Acme Pty").await;
    let acme = write(&app, &app.user, &team, "Acme Pty", "organisation", "Acme Pty is a roofer").await;
    report(&app, &team).await;
    let before = counts(&app).await;

    // another person's run, in this space
    let theirs = ok(call(&app, &bob, "dream", json!({"vault_id": team})).await)["run_id"].as_str().unwrap().to_string();
    // my own run in my personal space: right user, wrong space for these entities
    let mine = personal(&app).await;
    report(&app, &mine).await;
    let elsewhere = open_run(&app, &mine).await;
    // an expired run and an undone one
    let expired = open_run(&app, &team).await;
    sql(&app, &format!("UPDATE {expired} SET ends_at = time::now() - 1m")).await;
    let undone = open_run(&app, &team).await;
    assert_ne!(undone, expired, "a run past its end is replaced");
    ok(app.tool("dream_undo", json!({"vault_id": team, "run_id": undone})).await);

    let mut seen = Vec::new();
    for run in ["dream_run:nosuchrun", &expired, &undone, &theirs, &elsewhere, "person:notarun", "garbage"] {
        let a = refusal(&app.tool("entity_relate", json!({"from_id": alice, "to_id": acme, "label": "works_with", "run_id": run})).await);
        let b = refusal(&app.tool("entity_update", json!({"entity_id": alice, "name": "Alicia", "run_id": run})).await);
        let c = refusal(&app.tool("entities_get", json!({"id": alice, "run_id": run})).await);
        assert_eq!(a, b, "{run}");
        assert_eq!(a, c, "{run}");
        seen.push(a);
    }
    assert!(seen.windows(2).all(|w| w[0] == w[1]), "one error for every reason: {seen:?}");
    assert_eq!(counts(&app).await, before, "nothing was written");
}

#[tokio::test]
async fn entities_get_with_an_open_run_reads_as_usual_and_adds_nothing_to_it() {
    let app = TestApp::new().await;
    let p = plant(&app).await;
    let run = open_run(&app, &p.vault).await;
    let plain = ok(app.tool("entities_get", json!({"id": p.alice})).await);
    let with_run = ok(app.tool("entities_get", json!({"id": p.alice, "run_id": run})).await);
    assert_eq!(plain, with_run);
    assert_eq!(run_rows(&app).await[0]["n"], 0);
    // an entity in another space than the run's is refused like a foreign run
    let other = ok(app.tool("vault_create", json!({"name": "Other", "kind": "org"})).await)["id"].as_str().unwrap().to_string();
    let stranger = write(&app, &app.user, &other, "Stranger", "person", "Stranger is elsewhere").await;
    says(&app.tool("entities_get", json!({"id": stranger, "run_id": run})).await, "not open");
}

#[tokio::test]
async fn the_fifty_first_change_is_refused_and_two_calls_cannot_both_take_the_fiftieth() {
    let app = TestApp::new().await;
    let p = plant(&app).await;
    let run = open_run(&app, &p.vault).await;
    // 49 recorded changes (stand-ins: the limit counts records, not what they say)
    sql(&app, &format!("UPDATE {run} SET changes = array::repeat({{ kind: 'link', id: relates_to:x, in: person:x, out: person:y, label: 'x' }}, 49)")).await;
    let a = json!({"from_id": p.alice, "to_id": p.acme, "label": "works_with", "run_id": run});
    let b = json!({"from_id": p.loner, "to_id": p.thinny, "label": "knows", "run_id": run});
    let (x, y) = tokio::join!(app.tool("entity_relate", a), app.tool("entity_relate", b));
    let failed = [&x, &y].iter().filter(|v| v.get("error").is_some()).count();
    assert_eq!(failed, 1, "exactly one takes the last slot: {x} {y}");
    assert_eq!(run_rows(&app).await[0]["n"], 50);
    assert_eq!(links(&app).await.len(), 1, "the refused call wrote no link");
    // the 51st, by link or by edit
    says(&app.tool("entity_relate", json!({"from_id": p.robert, "to_id": p.bob, "label": "same_as", "run_id": run})).await, "50 changes");
    let d = app.tool("entity_update", json!({"entity_id": p.robert, "name": "Roberto", "run_id": run})).await;
    assert!(d.get("error").is_some(), "{d}");
    assert_eq!(links(&app).await.len(), 1);
    assert_eq!(rows(&app, "SELECT name FROM person WHERE name = 'Roberto'").await.len(), 0);
}

#[tokio::test]
async fn if_the_undo_record_cannot_be_appended_the_link_is_not_created() {
    let app = TestApp::new().await;
    let p = plant(&app).await;
    let run = open_run(&app, &p.vault).await;
    // inject a failure in the append: the field refuses every value
    sql(&app, "DEFINE FIELD OVERWRITE changes ON dream_run TYPE array<object> FLEXIBLE DEFAULT [] ASSERT false").await;
    let r = app.tool("entity_relate", json!({"from_id": p.alice, "to_id": p.acme, "label": "works_with", "run_id": run})).await;
    assert!(r.get("error").is_some(), "{r}");
    assert!(links(&app).await.is_empty(), "no link without its undo record");
    let e = app.tool("entity_update", json!({"entity_id": p.loner, "name": "Loner Ltd", "run_id": run})).await;
    assert!(e.get("error").is_some(), "{e}");
    assert_eq!(rows(&app, "SELECT name FROM person WHERE name = 'Loner Ltd'").await.len(), 0, "no edit without its undo record");
}

#[tokio::test]
async fn the_seventh_dream_in_an_hour_is_refused_with_when_the_next_may_open() {
    let app = TestApp::new().await;
    let p = plant(&app).await;
    let (user, vault) = (app.user.id.to_string(), &p.vault);
    // six finished runs the caller opened in the last hour, the oldest 50 minutes ago
    let mut q = String::new();
    for i in 0..6 {
        q.push_str(&format!("CREATE dream_run SET vault = {vault}, user = {user}, started_at = time::now() - {}m, ends_at = time::now() - 1m, undone_at = time::now(); ", i * 10));
    }
    sql(&app, &q).await;
    let r = dream(&app, &p.vault, json!({})).await;
    let (msg, code) = refusal(&r);
    assert_eq!(code, "rate.limited", "{r}");
    assert!(msg.as_str().unwrap().contains("can open"), "{r}");
    assert_eq!(run_rows(&app).await.len(), 6, "no run was opened");
    // a run that is already open is returned, not counted again, even with five others in the hour
    sql(&app, "DELETE dream_run").await;
    let live = open_run(&app, &p.vault).await;
    let mut q = String::new();
    for i in 1..6 {
        q.push_str(&format!("CREATE dream_run SET vault = {vault}, user = {user}, started_at = time::now() - {}m, ends_at = time::now() - 1m, undone_at = time::now(); ", i * 5));
    }
    sql(&app, &q).await;
    assert_eq!(open_run(&app, &p.vault).await, live);
}

#[tokio::test]
async fn a_run_past_its_end_refuses_fixes_and_the_next_dream_replaces_it() {
    let app = TestApp::new().await;
    let p = plant(&app).await;
    let first = open_run(&app, &p.vault).await;
    sql(&app, &format!("UPDATE {first} SET ends_at = time::now() - 1m")).await;
    let r = app.tool("entity_relate", json!({"from_id": p.alice, "to_id": p.acme, "label": "works_with", "run_id": first})).await;
    assert!(r.get("error").is_some(), "{r}");
    let second = open_run(&app, &p.vault).await;
    assert_ne!(first, second);
    let rs = run_rows(&app).await;
    assert_eq!(rs.len(), 2);
    assert_eq!(rs.iter().filter(|r| r["live"] == true).count(), 1, "one live key: {rs:?}");
    // an expired run can still be undone (it has nothing to undo here)
    ok(app.tool("dream_undo", json!({"vault_id": p.vault, "run_id": first})).await);
}

/// Another person changes what the run changed; undo skips that field, says so, and still reverts the rest.
#[tokio::test]
async fn undo_skips_what_someone_changed_since_and_reverts_the_rest() {
    let app = TestApp::new().await;
    let team = ok(app.tool("vault_create", json!({"name": "Team", "kind": "org"})).await)["id"].as_str().unwrap().to_string();
    let bob = member(&app, &team, "bob@example.com").await;
    let alice = write(&app, &app.user, &team, "Alice", "person", "Alice works with Acme Pty").await;
    let acme = write(&app, &app.user, &team, "Acme Pty", "organisation", "Acme Pty is a roofer").await;
    let loner = write(&app, &app.user, &team, "Loner", "person", "Loner keeps to himself").await;
    report(&app, &team).await;

    let run = open_run(&app, &team).await;
    ok(app.tool("entity_relate", json!({"from_id": alice, "to_id": acme, "label": "works_with", "run_id": run})).await);
    ok(app.tool("entity_update", json!({"entity_id": loner, "name": "Loner Ltd", "summary": "Keeps to himself", "run_id": run})).await);
    // Bob renames the entity again
    ok(call(&app, &bob, "entity_update", json!({"entity_id": loner, "name": "Loner Pty"})).await);

    let out = ok(app.tool("dream_undo", json!({"vault_id": team, "run_id": run})).await);
    assert_eq!(out["undone"], 2, "the summary and the link are reverted: {out}");
    let skipped = out["skipped"].as_array().unwrap();
    assert_eq!(skipped.len(), 1, "{out}");
    assert_eq!((skipped[0]["change"].as_str(), skipped[0]["id"].as_str()), (Some("name"), Some(loner.as_str())), "{out}");
    assert!(skipped[0]["reason"].as_str().unwrap().contains("changed by someone else"), "{out}");
    let left = rows(&app, "SELECT name, summary FROM person WHERE name = 'Loner Pty'").await;
    assert_eq!(left.len(), 1, "Bob's name stays: {left:?}");
    assert_eq!(left[0]["summary"], "", "the summary went back");
    assert!(links(&app).await.is_empty());

    // a name that is taken by another entity is not restored either
    let run2 = open_run(&app, &team).await;
    ok(app.tool("entity_update", json!({"entity_id": loner, "name": "Loner Again", "run_id": run2})).await);
    write(&app, &app.user, &team, "Loner Pty", "person", "A different Loner Pty").await;
    let out = ok(app.tool("dream_undo", json!({"vault_id": team, "run_id": run2})).await);
    assert_eq!((out["undone"].as_u64(), out["skipped"][0]["reason"].as_str()), (Some(0), Some("Another entity now has that name.")), "{out}");
    // and an entity deleted since is skipped, not an error
    let run3 = open_run(&app, &team).await;
    ok(app.tool("entity_update", json!({"entity_id": acme, "summary": "Roofers", "run_id": run3})).await);
    ok(app.tool("entity_delete", json!({"entity_id": acme})).await);
    let out = ok(app.tool("dream_undo", json!({"vault_id": team, "run_id": run3})).await);
    assert_eq!((out["undone"].as_u64(), out["skipped"][0]["reason"].as_str()), (Some(0), Some("The entity no longer exists.")), "{out}");
    assert!(rows(&app, "SELECT name FROM organisation WHERE name = 'Acme Pty'").await.is_empty(), "the undo did not bring it back");
}

#[tokio::test]
async fn an_owner_can_undo_anyones_run_and_a_member_only_their_own() {
    let app = TestApp::new().await;
    let team = ok(app.tool("vault_create", json!({"name": "Team", "kind": "org"})).await)["id"].as_str().unwrap().to_string();
    let bob = member(&app, &team, "bob@example.com").await;
    let carol = member(&app, &team, "carol@example.com").await;
    let alice = write(&app, &app.user, &team, "Alice", "person", "Alice works with Acme Pty").await;
    let acme = write(&app, &app.user, &team, "Acme Pty", "organisation", "Acme Pty is a roofer").await;
    report(&app, &team).await;

    let run = ok(call(&app, &bob, "dream", json!({"vault_id": team})).await)["run_id"].as_str().unwrap().to_string();
    ok(call(&app, &bob, "entity_relate", json!({"from_id": alice, "to_id": acme, "label": "works_with", "run_id": run})).await);
    // carol (a member, not the run's user) is refused; the link stays
    let refused = call(&app, &carol, "dream_undo", json!({"vault_id": team, "run_id": run})).await;
    assert_eq!(refusal(&refused).1, "vault.forbidden", "{refused}");
    assert_eq!(links(&app).await.len(), 1);
    // the list says who may undo it
    let (status, list) = app.http("GET", &format!("/api/vaults/{team}/dreams"), None, true).await;
    assert_eq!(status.as_u16(), 200, "{list}");
    assert_eq!(list[0]["can_undo"], true, "the owner may: {list}");
    assert_eq!((list[0]["user_email"].as_str(), list[0]["changes"].as_i64(), list[0]["undone"].as_bool()), (Some("bob@example.com"), Some(1), Some(false)), "{list}");
    // the owner undoes bob's run
    let out = ok(app.tool("dream_undo", json!({"vault_id": team, "run_id": run})).await);
    assert_eq!(out["undone"], 1);
    assert!(links(&app).await.is_empty());
    // and bob can undo his own
    let mine = ok(call(&app, &bob, "dream", json!({"vault_id": team})).await)["run_id"].as_str().unwrap().to_string();
    ok(call(&app, &bob, "dream_undo", json!({"vault_id": team, "run_id": mine})).await);
}

#[tokio::test]
async fn the_routes_list_runs_for_members_and_undo_with_the_same_rules() {
    let app = TestApp::new().await;
    let p = plant(&app).await;
    let (status, list) = app.http("GET", &format!("/api/vaults/{}/dreams", p.vault), None, true).await;
    assert_eq!((status.as_u16(), list.as_array().map(Vec::len)), (200, Some(0)), "{list}");
    let run = open_run(&app, &p.vault).await;
    ok(app.tool("entity_relate", json!({"from_id": p.alice, "to_id": p.acme, "label": "works_with", "run_id": run})).await);
    let (_, list) = app.http("GET", &format!("/api/vaults/{}/dreams", p.vault), None, true).await;
    assert_eq!((list[0]["id"].as_str(), list[0]["changes"].as_i64(), list[0]["can_undo"].as_bool()), (Some(run.as_str()), Some(1), Some(true)), "{list}");

    let (status, out) = app.http("POST", &format!("/api/vaults/{}/dreams/{run}/undo", p.vault), None, true).await;
    assert_eq!(status.as_u16(), 200, "{out}");
    assert_eq!((out["undone"].as_u64(), out["run_id"].as_str()), (Some(1), Some(run.as_str())));
    let (status, again) = app.http("POST", &format!("/api/vaults/{}/dreams/{run}/undo", p.vault), None, true).await;
    assert_eq!(status.as_u16(), 400, "{again}");
    let (_, list) = app.http("GET", &format!("/api/vaults/{}/dreams", p.vault), None, true).await;
    assert_eq!((list[0]["undone"].as_bool(), list[0]["can_undo"].as_bool()), (Some(true), Some(false)), "{list}");
    let (status, _) = app.http("POST", &format!("/api/vaults/{}/dreams/dream_run:nosuch/undo", p.vault), None, true).await;
    assert_eq!(status.as_u16(), 404);
}

async fn plant_missing_links(app: &TestApp, vault: &str, n: usize) {
    let people = ["Anders", "Bellamy", "Cordell", "Dalton", "Everly", "Fenwick", "Garrity", "Hollis", "Ingram", "Jarvis", "Kestrel", "Lachlan"];
    let firms = ["Zorbex", "Quillon", "Harrow", "Tempest", "Wexford", "Marlow", "Ostrava", "Pemberton", "Calloway", "Ridgemont", "Strathmore", "Tolliver"];
    for i in 0..n {
        write(app, &app.user, vault, firms[i], "organisation", &format!("{} is a firm", firms[i])).await;
        write(app, &app.user, vault, people[i], "person", &format!("{} supplies {}", people[i], firms[i])).await;
    }
}

#[tokio::test]
async fn recall_hints_at_a_space_with_ten_missing_links_until_the_caller_opens_a_run() {
    let app = TestApp::new().await;
    let vault = personal(&app).await;
    plant_missing_links(&app, &vault, 10).await;
    report(&app, &vault).await;
    let r = ok(app.tool("recall", json!({"query": "firm"})).await);
    let hint = r["tidy_hint"].as_str().unwrap_or_else(|| panic!("a hint: {r}"));
    assert!(hint.ends_with(" things worth tidying; call dream to list them.") && hint.contains(" has 10 "), "{hint}");
    assert!(registry::description("dream").contains("`tidy_hint`"), "the description tells agents to follow the hint");
    // after the caller opens a run there, no hint for a week
    ok(dream(&app, &vault, json!({})).await);
    let r = ok(app.tool("recall", json!({"query": "firm"})).await);
    assert!(r.get("tidy_hint").is_none(), "{r}");
}

#[tokio::test]
async fn many_unlinked_entities_and_no_missing_links_give_no_hint() {
    let app = TestApp::new().await;
    let vault = personal(&app).await;
    let owner = app.user.id.to_string();
    sql(
        &app,
        &format!(
            "LET $v = {vault}; \
             FOR $i IN 0..50 {{ \
                 LET $p = (CREATE person SET owner = {owner}, vault = $v, name = string::concat('Worker ', <string>(100 + $i)))[0].id; \
                 CREATE memory SET owner = {owner}, vault = $v, subject = $p, text = 'turns up on time', type = 'world'; \
                 CREATE memory SET owner = {owner}, vault = $v, subject = $p, text = 'keeps a tidy van', type = 'world'; \
             }};"
        ),
    )
    .await;
    report(&app, &vault).await;
    let r = ok(app.tool("recall", json!({"query": "worker"})).await);
    assert!(r.get("tidy_hint").is_none(), "No links and Thin do not count: {r}");
    let d = ok(dream(&app, &vault, json!({})).await);
    assert!(d["checks"]["no_links"]["total"].as_i64().unwrap() >= 50, "{d}");
}

#[tokio::test]
async fn a_token_without_memory_write_is_not_offered_dream_and_gets_no_hint() {
    let app = TestApp::new().await;
    let vault = personal(&app).await;
    plant_missing_links(&app, &vault, 10).await;
    report(&app, &vault).await;
    let mut tokens = Vec::new();
    for scope in ["memory:read", "memory:write"] {
        tokens.push(create_api_token_with(&app.state.control, &app.user.id, "t", &[scope.to_string()], None, None).await.unwrap().token);
    }
    let (read, write) = (tokens[0].clone(), tokens[1].clone());
    let listed = |token: String| {
        let router = app.router.clone();
        async move {
            let body = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"});
            let ((_, v), _) = common::http(&router, "POST", "/mcp", Some(body), Some(&token), None).await;
            v["result"]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap().to_string()).collect::<Vec<_>>()
        }
    };
    let offered = listed(read.clone()).await;
    assert!(!offered.contains(&"dream".to_string()) && !offered.contains(&"dream_undo".to_string()), "{offered:?}");
    let offered = listed(write.clone()).await;
    assert!(offered.contains(&"dream".to_string()) && offered.contains(&"dream_undo".to_string()));
    // over REST a read-only token is refused by scope
    let ((status, body), _) = common::http(&app.router, "POST", "/api/tools/dream", Some(json!({"vault_id": vault})), Some(&read), None).await;
    assert_eq!((status.as_u16(), body["code"].as_str()), (403, Some("auth.scope")), "{body}");
    // recall with the read token has results and no hint; the writer's carries it
    let ((_, r), _) = common::http(&app.router, "POST", "/api/tools/recall", Some(json!({"query": "firm"})), Some(&read), None).await;
    assert!(r.get("tidy_hint").is_none() && r["results"].is_array(), "{r}");
    let ((_, r), _) = common::http(&app.router, "POST", "/api/tools/recall", Some(json!({"query": "firm"})), Some(&write), None).await;
    assert!(r["tidy_hint"].is_string(), "{r}");
}

/// The queries `recall`, the list and the open make are index reads, not table scans.
#[tokio::test]
async fn the_run_queries_use_their_indexes() {
    let app = TestApp::new().await;
    let db = app.db().await;
    let mut seed = String::new();
    for i in 0..300 {
        seed.push_str(&format!("CREATE dream_run SET vault = vault:v{}, user = user:u{}, started_at = time::now() - {i}m, ends_at = time::now(), undone_at = time::now(); ", i % 7, i % 5));
    }
    sql(&app, &seed).await;
    let plans = [
        ("SELECT started_at FROM dream_run WHERE user = user:u1 AND started_at > time::now() - 1h", "dream_run_user_started_idx"),
        ("SELECT id FROM dream_run WHERE vault = vault:v1 ORDER BY started_at DESC LIMIT 20", "dream_run_vault_started_idx"),
        ("SELECT * FROM dream_run WHERE live_key = 'k' LIMIT 1", "dream_run_live_key_unique"),
        // the first query of `recall`'s tidy hint (the second has the shape of the first line above)
        ("SELECT vault FROM space_health WHERE vault IN [vault:v1, vault:v2]", "space_health_vault_idx"),
    ];
    for (q, index) in plans {
        let plan: Vec<Value> = db.test_raw().query(format!("{q} EXPLAIN")).await.unwrap().take(0).unwrap();
        let plan = serde_json::to_string(&plan).unwrap();
        assert!(plan.contains("IndexScan") && plan.contains(index) && !plan.contains("TableScan"), "{q}: {plan}");
    }
    // many finished runs have no live key: the unique index takes them all
    assert_eq!(rows(&app, "SELECT id FROM dream_run WHERE live_key = NONE").await.len(), 300);
}

/// A scale check, run by hand: a space with thousands of runs still opens, lists and undoes through its indexes.
#[tokio::test]
#[ignore = "scale: run by hand with --run-ignored only"]
async fn many_runs_still_open_list_and_undo() {
    let app = TestApp::new().await;
    let p = plant(&app).await;
    let mut seed = String::new();
    for i in 0..20_000 {
        seed.push_str(&format!("CREATE dream_run SET vault = vault:s{}, user = user:u{}, started_at = time::now() - {}h, ends_at = time::now() - {}h, undone_at = time::now(); ", i % 50, i % 200, 2 + i / 100, 2 + i / 100));
    }
    sql(&app, &seed).await;
    let run = open_run(&app, &p.vault).await;
    ok(app.tool("entity_relate", json!({"from_id": p.alice, "to_id": p.acme, "label": "works_with", "run_id": run})).await);
    let (status, list) = app.http("GET", &format!("/api/vaults/{}/dreams", p.vault), None, true).await;
    assert_eq!((status.as_u16(), list.as_array().map(Vec::len)), (200, Some(1)), "{list}");
    ok(app.tool("dream_undo", json!({"vault_id": p.vault, "run_id": run})).await);
}
