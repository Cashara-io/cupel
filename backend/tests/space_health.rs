//! The space health report (`health.rs`, issue #271): one planted case of each check lands under the
//! right check and nowhere else, a superseded fact and an observation are not facts, a stuck summary
//! needs a chat model, the read path (route and tool) never scans, a report goes with its space, the
//! walk pages in catalogue order and counts every entity once, and the page queries are index
//! range reads. The job, its key and the leader's counters are in `tests/jobs.rs`.

mod common;

use common::TestApp;
use eunomia_backend::health;
use eunomia_backend::rid::RecordIdExt;
use serde_json::{json, Value};
use surrealdb::types::RecordId;

async fn personal(app: &TestApp) -> String {
    let list = app.tool("vault_list", json!({})).await;
    list["results"].as_array().unwrap().iter().find(|v| v["kind"] == "personal").unwrap()["id"].as_str().unwrap().to_string()
}

fn ok(v: Value) -> Value {
    assert!(v.get("error").is_none(), "{v}");
    v
}

async fn write(app: &TestApp, name: &str, kind: &str, text: &str, ty: &str) -> String {
    let w = ok(app.tool("memory_write", json!({"subject_name": name, "subject_kind": kind, "text": text, "type": ty})).await);
    w["entity"]["id"].as_str().unwrap().to_string()
}

async fn sql(app: &TestApp, q: &str) {
    app.db().await.test_raw().query(q).await.unwrap_or_else(|e| panic!("{q}: {e}")).check().unwrap_or_else(|e| panic!("{q}: {e}"));
}

/// Runs the job's work for `vault` now, as the worker would.
async fn run(app: &TestApp, vault: &str) {
    let org = app.state.org(&app.user.org).await.unwrap();
    health::run(&org, &eunomia_backend::rid::parse(vault).unwrap(), 1, 1).await.unwrap();
}

async fn report(app: &TestApp, vault: &str) -> Value {
    app.tool("vault_health", json!({"vault_id": vault})).await
}

fn names(check: &Value) -> Vec<String> {
    let mut n: Vec<String> = check["examples"].as_array().unwrap().iter().map(|e| e["name"].as_str().unwrap().to_string()).collect();
    n.sort();
    n
}

/// An approved `price` property on `product`, as an owner would approve it.
async fn approve_price(app: &TestApp, vault: &str) {
    ok(app.tool("ontology_propose", json!({"vault_id": vault, "properties": [{"kind": "product", "name": "price", "datatype": "number"}]})).await);
    sql(app, "UPDATE ontology_property SET status = 'approved' WHERE name = 'price'").await;
}

/// Points the user's model at an unroutable local port: "configured", so a chat model counts as available.
async fn give_chat_model(app: &TestApp) {
    let id = RecordId::from_table_key("app_settings", app.user.id.key().clone());
    app.db()
        .await
        .test_raw()
        .query("UPSERT $id SET owner = $o, openai_base_url = 'http://127.0.0.1:9/v1'")
        .bind(("id", id))
        .bind(("o", app.user.id.clone()))
        .await
        .unwrap()
        .check()
        .unwrap();
}

#[tokio::test]
async fn each_planted_case_is_listed_under_its_check_and_only_there() {
    let app = TestApp::new().await;
    let vault = personal(&app).await;
    approve_price(&app, &vault).await;

    let thin = write(&app, "Thinny", "person", "Thinny is new", "world").await;
    let loner = write(&app, "Loner", "person", "Loner has a fact", "world").await;
    write(&app, "Loner", "person", "Loner has another", "world").await;
    let priced = write(&app, "Priced", "product", "Priced has a price", "world").await;
    ok(app.tool("entity_set_property", json!({"entity_id": priced, "property": "price", "value": 4})).await);
    let a = write(&app, "Anna", "person", "Anna works at Acme", "world").await;
    let b = write(&app, "Acme", "organisation", "Acme employs Anna", "world").await;
    ok(app.tool("entity_relate", json!({"from_id": a, "to_id": b, "label": "works_at"})).await);
    // a superseded fact and an observation are not facts: Ghost has one real fact, so it is Thin
    write(&app, "Ghost", "person", "Ghost was seen", "world").await;
    write(&app, "Ghost", "person", "Ghost was once somewhere else", "world").await;
    write(&app, "Ghost", "person", "Ghost keeps to himself", "observation").await;
    sql(&app, "UPDATE memory SET status = 'superseded' WHERE text = 'Ghost was once somewhere else'").await;
    // a custom kind is walked too
    write(&app, "Orders", "db", "Orders is a table", "world").await;

    run(&app, &vault).await;
    let r = report(&app, &vault).await;
    assert_eq!(r["status"], "ready", "{r}");
    assert_eq!(names(&r["thin"]), ["Ghost", "Orders", "Thinny"], "{r}");
    assert_eq!(r["thin"]["total"], 3);
    assert_eq!(names(&r["no_links"]), ["Loner", "Priced"], "a thin entity is not also under No links: {r}");
    assert_eq!(r["no_links"]["total"], 2);
    for name in ["Anna", "Acme"] {
        assert!(!names(&r["thin"]).contains(&name.to_string()) && !names(&r["no_links"]).contains(&name.to_string()), "{name} is linked: {r}");
    }
    // the examples are entities as they are now: id, name and kind
    let thinny = r["thin"]["examples"].as_array().unwrap().iter().find(|e| e["name"] == "Thinny").unwrap();
    assert_eq!((thinny["id"].as_str(), thinny["kind"].as_str()), (Some(thin.as_str()), Some("person")));
    let orders = r["thin"]["examples"].as_array().unwrap().iter().find(|e| e["name"] == "Orders").unwrap();
    assert_eq!(orders["kind"], "db");
    assert!(r["no_links"]["examples"].as_array().unwrap().iter().any(|e| e["id"] == loner.as_str()));
    // the structural checks are named, with counts and ids
    assert_eq!(r["structural"]["dangling_memories"], json!({"count": 0, "capped": false, "ids": []}), "{r}");
    assert_eq!(r["structural"]["change_log"]["behind"], false);
    assert_eq!(r["stuck_summary"]["total"], 0);
}

#[tokio::test]
async fn without_a_chat_model_stuck_summaries_report_nothing_and_say_why() {
    let app = TestApp::new().await;
    let vault = personal(&app).await;
    for i in 0..6 {
        write(&app, "Busy", "person", &format!("Busy fact {i}"), "world").await;
    }
    run(&app, &vault).await;
    let r = report(&app, &vault).await;
    assert_eq!(r["stuck_summary"]["total"], 0, "{r}");
    assert_eq!(r["stuck_summary"]["note"], "Summaries are not being built: no chat model", "{r}");
    assert!(r["thin"].get("note").is_none() && r["no_links"].get("note").is_none());
}

#[tokio::test]
async fn with_a_chat_model_a_stale_old_summary_and_five_facts_without_one_are_stuck() {
    let app = TestApp::new().await;
    give_chat_model(&app).await;
    let vault = personal(&app).await;
    // five facts, no observation
    for i in 0..5 {
        write(&app, "Unsummarised", "person", &format!("Unsummarised fact {i}"), "world").await;
    }
    // four facts, no observation: not yet
    for i in 0..4 {
        write(&app, "Almost", "person", &format!("Almost fact {i}"), "world").await;
    }
    // a stale observation over facts last written two days ago
    write(&app, "Overdue", "person", "Overdue likes tea", "world").await;
    write(&app, "Overdue", "person", "Overdue summary", "observation").await;
    write(&app, "Overdue", "person", "Overdue moved house", "world").await; // marks the observation stale
    // a stale observation over a fact written just now: the leader is about to rebuild it
    write(&app, "Recent", "person", "Recent likes tea", "world").await;
    write(&app, "Recent", "person", "Recent summary", "observation").await;
    write(&app, "Recent", "person", "Recent moved house", "world").await;
    sql(&app, "UPDATE memory SET updated_at = time::now() - 2d WHERE text IN ['Overdue likes tea', 'Overdue moved house']").await;
    let stale: Vec<Value> = {
        let mut res = app.db().await.test_raw().query("SELECT VALUE text FROM memory WHERE type = 'observation' AND status = 'stale'").await.unwrap();
        res.take(0).unwrap()
    };
    assert_eq!(stale.len(), 2, "both observations were marked stale by a later fact: {stale:?}");

    run(&app, &vault).await;
    let r = report(&app, &vault).await;
    assert_eq!(names(&r["stuck_summary"]), ["Overdue", "Unsummarised"], "{r}");
    assert!(r["stuck_summary"].get("note").is_none(), "{r}");
}

#[tokio::test]
async fn the_read_path_never_scans_and_a_report_goes_with_its_space() {
    let app = TestApp::new().await;
    let vault = personal(&app).await;
    write(&app, "Thinny", "person", "Thinny is new", "world").await;
    // nothing has run: pending, over the tool and the route alike
    assert_eq!(report(&app, &vault).await, json!({"status": "pending"}));
    let (status, body) = app.http("GET", &format!("/api/vaults/{vault}/health"), None, true).await;
    assert_eq!((status.as_u16(), body), (200, json!({"status": "pending"})));
    assert_eq!(app.db().await.test_raw().query("SELECT VALUE id FROM space_health").await.unwrap().take::<Vec<RecordId>>(0).unwrap().len(), 0, "reading made no report");

    run(&app, &vault).await;
    let (status, body) = app.http("GET", &format!("/api/vaults/{vault}/health"), None, true).await;
    assert_eq!(status.as_u16(), 200, "{body}");
    assert_eq!(body["status"], "ready");
    assert_eq!(body["thin"]["total"], 1);
    assert_eq!(body, report(&app, &vault).await, "the tool and the route say the same");

    // a second run replaces the one row
    run(&app, &vault).await;
    assert_eq!(app.db().await.test_raw().query("SELECT VALUE id FROM space_health").await.unwrap().take::<Vec<RecordId>>(0).unwrap().len(), 1);

    // deleting a space deletes its report
    let team = ok(app.tool("vault_create", json!({"name": "Team"})).await)["id"].as_str().unwrap().to_string();
    write_in(&app, &team, "Teamy").await;
    run(&app, &team).await;
    assert_eq!(report(&app, &team).await["status"], "ready");
    ok(app.tool("vault_delete", json!({"vault_id": team})).await);
    let left: Vec<RecordId> = app.db().await.test_raw().query("SELECT VALUE vault FROM space_health").await.unwrap().take(0).unwrap();
    assert_eq!(left.iter().map(|v| v.to_string()).collect::<Vec<_>>(), std::slice::from_ref(&vault), "only the surviving space keeps its report");
    // and a run that finds its space gone ends quietly, leaving no row behind
    run(&app, &team).await;
    assert_eq!(app.db().await.test_raw().query("SELECT VALUE id FROM space_health").await.unwrap().take::<Vec<RecordId>>(0).unwrap().len(), 1);
}

async fn write_in(app: &TestApp, vault: &str, name: &str) {
    ok(app.tool("memory_write", json!({"subject_name": name, "subject_kind": "person", "text": format!("{name} exists"), "vault_id": vault})).await);
}

#[tokio::test]
async fn a_non_member_is_refused_like_on_any_other_space_route() {
    let app = TestApp::new().await;
    let vault = personal(&app).await;
    run(&app, &vault).await;
    let stranger = common::register(&app.state, "stranger@example.com").await;
    let token = eunomia_backend::models_user::create_api_token_with(&app.state.control, &stranger.id, "t", &eunomia_backend::scopes::ALL.iter().map(|s| s.to_string()).collect::<Vec<_>>(), None, None)
        .await
        .unwrap()
        .token;
    let get = |path: String| {
        let router = app.router.clone();
        let token = token.clone();
        async move { common::http(&router, "GET", &path, None, Some(&token), None).await.0 }
    };
    let health = get(format!("/api/vaults/{vault}/health")).await;
    let integrity = get(format!("/api/vaults/{vault}/integrity")).await;
    let members = get(format!("/api/vaults/{vault}/members")).await;
    assert!(health.0.is_client_error(), "{health:?}");
    let refusal = |r: &(axum::http::StatusCode, Value)| (r.0, r.1["code"].clone(), r.1["detail"].clone()); // the trace id differs per request
    assert_eq!(refusal(&health), refusal(&integrity), "the same refusal as the integrity route");
    assert_eq!(refusal(&health), refusal(&members), "the same refusal as the members route");
    assert!(!health.1.to_string().contains("thin"), "{health:?}");
    // over the tool, as the stranger
    let tool = eunomia_backend::authz::as_system(eunomia_backend::tools::registry::call(&app.state, &stranger, "vault_health", json!({"vault_id": vault}))).await.unwrap();
    let check = eunomia_backend::authz::as_system(eunomia_backend::tools::registry::call(&app.state, &stranger, "vault_check", json!({"vault_id": vault}))).await.unwrap();
    assert!(tool.get("error").is_some() && tool.get("thin").is_none(), "{tool}");
    assert_eq!(tool["code"], check["code"], "{tool} vs {check}");
}

/// A space bigger than one page: every entity is counted once, across the boundary and across tables.
#[tokio::test]
async fn the_walk_pages_in_name_order_and_counts_every_entity_once() {
    let app = TestApp::new().await;
    let vault = personal(&app).await;
    let people = health::PAGE + health::PAGE / 2; // one full page, then a part page
    sql(
        &app,
        &format!(
            "LET $v = {vault}; \
             FOR $i IN 0..{people} {{ CREATE person SET owner = {owner}, vault = $v, name = string::concat('a', <string>(100000 + $i)) }}; \
             FOR $i IN 0..{page} {{ CREATE organisation SET owner = {owner}, vault = $v, name = string::concat('org', <string>(100000 + $i)) }};",
            owner = app.user.id.to_string(),
            page = health::PAGE, // exactly one full page: the walk must stop after the empty next page, not loop
        ),
    )
    .await;
    run(&app, &vault).await;
    let r = report(&app, &vault).await;
    let total = people + health::PAGE;
    assert_eq!(r["no_links"]["total"], total, "every entity counted once: {}", r["no_links"]["total"]);
    // examples come in catalogue order: person by name, then organisation by name
    let listed: Vec<String> = r["no_links"]["examples"].as_array().unwrap().iter().map(|e| e["name"].as_str().unwrap().to_string()).collect();
    assert_eq!(listed.len(), health::EXAMPLES, "the cap: the total is kept, the examples stop at 200");
    assert_eq!(listed[0], "a100000");
    let mut sorted = listed.clone();
    sorted.sort();
    assert_eq!(listed, sorted, "name order within one table");
}

#[tokio::test]
async fn the_page_queries_are_index_range_reads_not_table_scans() {
    use eunomia_backend::store::health as q;
    let app = TestApp::new().await;
    let db = app.db().await;
    let vault = eunomia_backend::rid::parse(&personal(&app).await).unwrap();
    write(&app, "Anna", "person", "Anna exists", "world").await;
    write(&app, "Orders", "db", "Orders exists", "world").await;
    let explain = |sql: String, vars: Vec<(&'static str, surrealdb::types::Value)>| {
        let db = db.clone();
        async move {
            let mut query = db.test_raw().query(format!("{sql} EXPLAIN"));
            for (k, v) in vars {
                query = query.bind((k, v));
            }
            let plan: Vec<Value> = query.await.unwrap().take(0).unwrap();
            serde_json::to_string(&plan).unwrap()
        }
    };
    let v = |s: &str| surrealdb::types::Value::String(s.to_string());
    let vault_v: surrealdb::types::Value = surrealdb::types::SurrealValue::into_value(vault.clone());
    let common = |extra: Vec<(&'static str, surrealdb::types::Value)>| {
        let mut base = vec![("vault", vault_v.clone()), ("limit", surrealdb::types::Value::Number(500.into()))];
        base.extend(extra);
        base
    };
    for table in ["person", "organisation", "location", "repository", "file", "symbol"] {
        let (first, after) = q::pages(table).unwrap();
        for (stmt, extra) in [(first, vec![]), (after, vec![("after", v("m"))])] {
            let plan = explain(stmt.sql.to_string(), common(extra)).await;
            assert!(plan.contains("IndexScan") && plan.contains(&format!("{table}_vault_name_idx")), "{}: {plan}", stmt.name);
            assert!(!plan.contains("TableScan"), "{}: {plan}", stmt.name);
        }
    }
    let (first, after) = q::pages("entity").unwrap();
    for (stmt, extra) in [(first, vec![]), (after, vec![("after", v("m"))])] {
        let mut vars = common(extra);
        vars.push(("kind", v("db")));
        let plan = explain(stmt.sql.to_string(), vars).await;
        assert!(plan.contains("IndexScan") && plan.contains("entity_vault_kind_name_idx"), "{}: {plan}", stmt.name);
        assert!(!plan.contains("TableScan"), "{}: {plan}", stmt.name);
    }
    let plan = explain(q::NEXT_KIND.sql.to_string(), vec![("vault", vault_v.clone()), ("kind", v(""))]).await;
    assert!(plan.contains("IndexScan") && !plan.contains("TableScan"), "{plan}");
    let ids: surrealdb::types::Value = surrealdb::types::SurrealValue::into_value(vec![RecordId::new("person", "x")]);
    let plan = explain(q::FACTS.sql.to_string(), vec![("ids", ids)]).await;
    assert!(plan.contains("IndexScan") && plan.contains("memory_subject_idx") && !plan.contains("TableScan"), "{plan}");
}

// ---- missing links and likely duplicates (#272) ------------------------------------------------

fn pair_names(check: &Value) -> Vec<(String, String)> {
    let mut v: Vec<(String, String)> = check["examples"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| {
            let side = |a: &str, b: &str| e.get(a).or_else(|| e.get(b)).unwrap()["name"].as_str().unwrap().to_string();
            (side("from", "left"), side("to", "right"))
        })
        .collect();
    v.sort();
    v
}

#[tokio::test]
async fn a_fact_that_names_an_unlinked_entity_is_reported_until_they_are_linked() {
    let app = TestApp::new().await;
    let vault = personal(&app).await;
    let alice = write(&app, "Alice", "person", "Alice works with Acme Pty on the new roof", "world").await;
    let acme = write(&app, "Acme Pty", "organisation", "Acme Pty is a roofer", "world").await;
    // none of these may match: inside a longer word, three characters, held by two entities, a code entity
    write(&app, "Mark", "person", "Mark is new here", "world").await;
    write(&app, "Dana", "person", "Dana joined Marketing last week", "world").await;
    write(&app, "Ann", "person", "Ann is new here", "world").await;
    write(&app, "Eve", "person", "Eve met Ann at lunch", "world").await;
    write(&app, "Kim", "person", "Kim is new here", "world").await;
    write(&app, "Lee", "person", "Lee is new here", "world").await;
    sql(&app, "UPDATE person SET aliases = ['Shared Pal'] WHERE name IN ['Kim', 'Lee']").await;
    write(&app, "Fay", "person", "Fay phoned Shared Pal", "world").await;
    write(&app, "main", "file", "main is the entry point", "world").await;
    write(&app, "Carl", "person", "Carl edited main today", "world").await;
    // a superseded fact produces no finding
    write(&app, "Erin", "person", "Erin works with Initech", "world").await;
    write(&app, "Initech", "organisation", "Initech is a bank", "world").await;
    sql(&app, "UPDATE memory SET status = 'superseded' WHERE text = 'Erin works with Initech'").await;

    run(&app, &vault).await;
    let r = report(&app, &vault).await;
    let missing = &r["missing_link"];
    assert_eq!(pair_names(missing), [("Alice".to_string(), "Acme Pty".to_string())], "{r}");
    assert_eq!((&missing["total"], &missing["capped"], &missing["skipped_names"]), (&json!(1), &json!(false), &json!(0)));
    let e = &missing["examples"][0];
    assert_eq!(e["fact"]["text"], "Alice works with Acme Pty on the new roof");
    assert_eq!((e["from"]["id"].as_str(), e["to"]["id"].as_str()), (Some(alice.as_str()), Some(acme.as_str())));

    // linked after the run (either direction): the next read drops the pair, and so does the next run
    ok(app.tool("entity_relate", json!({"from_id": acme, "to_id": alice, "label": "employs"})).await);
    let r = report(&app, &vault).await;
    assert_eq!((r["missing_link"]["total"].as_i64(), r["missing_link"]["examples"].as_array().map(Vec::len)), (Some(0), Some(0)), "{r}");
    run(&app, &vault).await;
    assert_eq!(report(&app, &vault).await["missing_link"]["total"], 0);
}

#[tokio::test]
async fn a_pair_is_reported_once_however_many_facts_name_it() {
    let app = TestApp::new().await;
    let vault = personal(&app).await;
    write(&app, "Alice", "person", "Alice works with Acme Pty", "world").await;
    write(&app, "Alice", "person", "Alice bought a ladder from Acme Pty", "world").await;
    write(&app, "Acme Pty", "organisation", "Acme Pty hired Alice", "world").await;
    run(&app, &vault).await;
    let r = report(&app, &vault).await;
    assert_eq!(r["missing_link"]["total"], 1, "{r}");
    assert_eq!(r["missing_link"]["examples"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn a_name_in_the_facts_of_fifty_one_subjects_is_a_common_word() {
    let app = TestApp::new().await;
    let vault = personal(&app).await;
    write(&app, "Initech", "organisation", "Initech is a bank", "world").await;
    write(&app, "Hooli", "organisation", "Hooli is a search company", "world").await;
    let owner = app.user.id.to_string();
    sql(
        &app,
        &format!(
            "LET $v = {vault}; \
             FOR $i IN 0..51 {{ \
                 LET $p = (CREATE person SET owner = {owner}, vault = $v, name = string::concat('Worker ', <string>(100 + $i)))[0].id; \
                 CREATE memory SET owner = {owner}, vault = $v, subject = $p, text = 'banks with Initech', type = 'world'; \
             }}; \
             FOR $i IN 0..50 {{ \
                 LET $p = (CREATE person SET owner = {owner}, vault = $v, name = string::concat('Clerk ', <string>(100 + $i)))[0].id; \
                 CREATE memory SET owner = {owner}, vault = $v, subject = $p, text = 'works for Hooli', type = 'world'; \
             }};"
        ),
    )
    .await;
    run(&app, &vault).await;
    let r = report(&app, &vault).await;
    assert_eq!(r["missing_link"]["skipped_names"], 1, "Initech: 51 subjects: {r}");
    assert_eq!(r["missing_link"]["total"], 50, "Hooli: 50 subjects is still a reference, and Initech yields none: {r}");
}

#[tokio::test]
async fn likely_duplicates_follow_the_three_rules_within_one_kind() {
    let app = TestApp::new().await;
    let vault = personal(&app).await;
    write(&app, "Robert", "person", "Robert is a builder", "world").await;
    write(&app, "Bob", "person", "Bob is a builder", "world").await;
    sql(&app, "UPDATE person SET aliases = ['Bob'] WHERE name = 'Robert'").await;
    write(&app, "Acme Pty Ltd", "organisation", "Acme Pty Ltd is a roofer", "world").await;
    write(&app, "Acme Pty", "organisation", "Acme Pty is a roofer", "world").await;
    write(&app, "John Smith", "person", "John Smith is a plumber", "world").await;
    write(&app, "John Doe", "person", "John Doe is a plumber", "world").await;
    write(&app, "Smith Mary", "person", "Smith Mary is a tiler", "world").await;
    write(&app, "Mary Smith", "person", "Mary Smith is a tiler", "world").await;
    // a person and an organisation with the same name are not duplicates
    write(&app, "Sam Hill", "person", "Sam Hill is a driver", "world").await;
    write(&app, "Sam Hill", "organisation", "Sam Hill is a firm", "world").await;
    // a word 11 entities share pairs none of them
    for i in 0..11 {
        write(&app, &format!("Zeta Unit{i}"), "location", &format!("Zeta Unit{i} is a site"), "world").await;
    }
    run(&app, &vault).await;
    let r = report(&app, &vault).await;
    let dup = &r["likely_duplicate"];
    let mut got: Vec<String> = pair_names(dup).iter().map(|(a, b)| if a <= b { format!("{a} / {b}") } else { format!("{b} / {a}") }).collect();
    got.sort();
    assert_eq!(got, ["Acme Pty / Acme Pty Ltd", "Bob / Robert", "Mary Smith / Smith Mary"], "{r}");
    assert_eq!((dup["total"].as_i64(), dup["capped"].as_bool()), (Some(3), Some(false)));
    let first = &dup["examples"][0];
    assert!(first["left"]["id"].as_str().unwrap() < first["right"]["id"].as_str().unwrap(), "the smaller id first: {first}");
    let robert = dup["examples"].as_array().unwrap().iter().flat_map(|e| [&e["left"], &e["right"]]).find(|e| e["name"] == "Robert").unwrap();
    assert_eq!(robert["aliases"], json!(["Bob"]), "the visible aliases are shown");
}

/// 50,000 entities with a fact each and a link between neighbours (each fact also names the entity two
/// along, which it is not linked to, so the missing-link check runs into its 10,000 cap): how long the job
/// takes, both text checks included, and how much memory it peaks at. Not run in CI. `cargo test --test space_health scale -- --ignored --nocapture`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore]
async fn scale_fifty_thousand_entities() {
    let app = TestApp::new().await;
    let vault = personal(&app).await;
    let owner = app.user.id.to_string();
    let t = std::time::Instant::now();
    for chunk in 0..50 {
        sql(
            &app,
            &format!(
                "LET $v = {vault}; \
                 FOR $i IN 0..1000 {{ \
                     LET $n = {chunk} * 1000 + $i; \
                     LET $p = type::record('person', string::concat('s', <string>$n)); \
                     CREATE $p SET owner = {owner}, vault = $v, name = string::concat('Person ', <string>(1000000 + $n)); \
                     CREATE memory SET owner = {owner}, vault = $v, subject = $p, text = string::concat('fact ', <string>$n, ' see Person ', <string>(1000000 + $n + 2)), type = 'world'; \
                     IF $n % 2 = 1 {{ LET $q = type::record('person', string::concat('s', <string>($n - 1))); RELATE $p -> relates_to -> $q SET label = 'next_to' }}; \
                 }};"
            ),
        )
        .await;
    }
    println!("seeded 50,000 entities in {:?}", t.elapsed());
    let org = app.state.org(&app.user.org).await.unwrap();
    let t = std::time::Instant::now();
    let checks = health::compute(&org, &eunomia_backend::rid::parse(&vault).unwrap()).await.unwrap();
    let peak = std::fs::read_to_string("/proc/self/status").unwrap().lines().find(|l| l.starts_with("VmHWM")).unwrap().to_string();
    let (missing, dups) = (checks.missing_link.as_ref().unwrap(), checks.likely_duplicate.as_ref().unwrap());
    println!(
        "SCALE job: {:?}; thin={} no_links={} missing_link={} (capped {}) duplicates={}; {peak}",
        t.elapsed(),
        checks.thin.total,
        checks.no_links.total,
        missing.total,
        missing.capped,
        dups.total
    );
    assert!(missing.capped && missing.total == 10_000, "the missing-link check stops at its cap");
    assert_eq!(checks.thin.total + checks.no_links.total, 0, "every entity has a link");
}
