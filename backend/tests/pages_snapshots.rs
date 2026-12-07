//! The markdown page of an entity and the index of a space (#268): one snapshot of each, built from a
//! fixed fixture so nothing in them moves, plus the catalogue query's plan and the 50,000-entity scale
//! fixture (ignored: run by hand, its timings go in the PR description).

mod common;

use std::collections::HashMap;

use chrono::{TimeZone, Utc};
use common::TestApp;
use eunomia_backend::entities::pages::{self, CatalogueEntry, IndexPage};
use eunomia_backend::entities::service::{EntityDetail, EntityPage, MemoryOut, PageMemory, RelatedEntity, RelationOut};
use eunomia_backend::ontology::property::{Datatype, PropertyValue};
use eunomia_backend::rid::RecordIdExt as _;
use eunomia_backend::store::entities::CatalogueFrom;
use serde_json::json;
use surrealdb::types::{Datetime, RecordId};

fn at(day: u32) -> chrono::DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 3, day, 9, 30, 0).unwrap()
}

fn memory(key: &str, kind: &str, text: &str, status: Option<&str>, told: u32, occurred: Option<u32>, source: Option<&str>) -> PageMemory {
    PageMemory {
        memory: MemoryOut {
            id: format!("memory:{key}"),
            owner: None,
            vault: "vault:team".into(),
            subject: "person:ada".into(),
            text: text.into(),
            source: source.map(str::to_string),
            created_at: Datetime::from(at(1)),
            mem_type: kind.into(),
            proof_count: 0,
            status: status.map(str::to_string),
            source_memories: None,
            updated_at: None,
            version: 1,
            owner_email: None,
            redacted: Vec::new(),
        },
        told_at: at(told),
        asserted_at: Some(at(told).to_rfc3339_opts(chrono::SecondsFormat::Secs, true)),
        occurred_at: occurred.map(|d| at(d).to_rfc3339_opts(chrono::SecondsFormat::Secs, true)),
    }
}

fn relation(id: &str, from: &str, to: &str, label: &str, direction: &str) -> RelationOut {
    RelationOut { id: id.into(), in_: from.into(), out_: to.into(), label: label.into(), source: None, owner: None, created_at: None, direction: Some(direction.into()), owner_email: None }
}

fn fixture_page() -> EntityPage {
    let memory = vec![
        memory("obs", "observation", "Ada Lovelace is the CTO of Acme and lives in London.\nShe wrote the first program.", Some("stale"), 5, None, None),
        memory("cto", "world", "Ada is the CTO of Acme", None, 4, Some(2), Some("cache_record:note1")),
        memory("home", "world", "Ada lives in *London* & works from home", None, 3, None, None),
        memory("met", "experience", "Met Ada at [the conference]", None, 2, Some(1), None),
        memory("intern", "world", "Ada was an intern", Some("superseded"), 1, None, None),
    ];
    let relations = vec![
        relation("relates_to:r1", "person:ada", "organisation:acme", "works at", "out"),
        relation("relates_to:r2", "person:bob", "person:ada", "reports to", "in"),
        relation("relates_to:r3", "person:ada", "person:gone", "knows", "out"),
    ];
    let related: HashMap<String, RelatedEntity> = [
        ("organisation:acme", "organisation", "Acme (Pty) Ltd"),
        ("person:bob", "person", "Bob"),
    ]
    .into_iter()
    .map(|(id, kind, name)| {
        let rid = eunomia_backend::rid::parse(id).unwrap();
        (id.to_string(), RelatedEntity { id: rid, kind: kind.into(), name: name.into() })
    })
    .collect();
    EntityPage {
        detail: EntityDetail {
            id: "person:ada".into(),
            kind: "person".into(),
            name: "Ada Lovelace".into(),
            aliases: vec!["Ada".into(), "Countess \"A\"".into()],
            summary: "Mathematician".into(),
            owner_email: None,
            memory: memory.iter().map(|m| m.memory.clone()).collect(),
            relations,
            properties: vec![PropertyValue { property: "ledger_code".into(), datatype: Datatype::Text, value: json!("L-42"), unit: None, as_of: "2026-03-01".into(), source: None }],
        },
        vault: RecordId::from_table_key("vault", "team"),
        updated_at: Some("2026-03-05T09:30:00Z".into()),
        memory,
        related,
    }
}

#[test]
fn an_entity_page_snapshot() {
    insta::assert_snapshot!("entity_page", pages::render_entity_md(&fixture_page()));
}

#[test]
fn an_index_snapshot() {
    let vault = RecordId::from_table_key("vault", "team");
    let entry = |idx: usize, id: &str, kind: &str, name: &str, description: &str| CatalogueEntry {
        table_idx: idx,
        id: eunomia_backend::rid::parse(id).unwrap(),
        kind: kind.into(),
        name: name.into(),
        description: description.into(),
    };
    let index = IndexPage {
        vault,
        space_name: "Team *space*".into(),
        entries: vec![
            entry(0, "person:ada", "person", "Ada Lovelace", "Ada Lovelace is the CTO of Acme and lives in London."),
            entry(0, "person:bob", "person", "Bob", "Summary out of date"),
            entry(1, "organisation:acme", "organisation", "Acme (Pty) Ltd", ""),
            entry(6, "entity:orders", "db", "Orders", "the orders table"),
        ],
        total: 2503,
    };
    insta::assert_snapshot!("index", pages::render_index_md(&index));
}

/// The catalogue's keyset query reads the existing index and never scans the table.
#[tokio::test]
async fn the_catalogue_queries_use_the_name_indexes() {
    let app = TestApp::new().await;
    let db = app.db().await;
    let vault = eunomia_backend::vaults::service::personal_vault_id(&db, &app.user.id).await.unwrap();
    for table in eunomia_backend::entities::service::ENTITY_TABLES {
        let kind = if *table == "entity" { ", kind = 'db'" } else { "" };
        db.test_raw()
            .query(format!("FOR $i IN 0..300 {{ CREATE {table} SET owner = $owner, vault = $vault{kind}, name = 'N' + <string>$i }}"))
            .bind(("owner", app.user.id.clone()))
            .bind(("vault", vault.clone()))
            .await
            .unwrap()
            .check()
            .unwrap();
    }
    for table in eunomia_backend::entities::service::ENTITY_TABLES {
        let froms: &[CatalogueFrom] = if *table == "entity" { &[CatalogueFrom::Start, CatalogueFrom::AfterName, CatalogueFrom::AfterKind] } else { &[CatalogueFrom::Start, CatalogueFrom::AfterName] };
        for from in froms {
            let plan: Vec<serde_json::Value> = eunomia_backend::store::entities::explain_catalogue(&db, table, *from)
                .bind(("vault", vault.clone()))
                .bind(("limit", 10))
                .bind(("kind", "a"))
                .bind(("name", "N1"))
                .await
                .unwrap()
                .take(0)
                .unwrap();
            let shown = serde_json::to_string(&plan).unwrap();
            let index = if *table == "entity" { "entity_vault_kind_name_idx".to_string() } else { format!("{table}_vault_name_idx") };
            assert!(shown.contains("IndexScan") && shown.contains(&index), "{table} {from:?}: {shown}");
            assert!(!shown.contains("TableScan"), "{table} {from:?}: {shown}");
        }
    }
}

/// 50,000 entities in one space: one `resources/list` response (pages=5000) and one `index.md` read, with
/// their timings printed. Run by hand: `cargo nextest run --run-ignored only --no-capture pages_at_scale`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore]
async fn pages_at_scale() {
    let app = TestApp::new().await;
    let db = app.db().await;
    let vault = eunomia_backend::vaults::service::personal_vault_id(&db, &app.user.id).await.unwrap();
    let started = std::time::Instant::now();
    for chunk in 0..50 {
        db.test_raw()
            .query("FOR $i IN 0..1000 { CREATE person SET owner = $owner, vault = $vault, name = 'Person ' + <string>($c * 1000 + $i), summary = 'Summary of a person' }")
            .bind(("owner", app.user.id.clone()))
            .bind(("vault", vault.clone()))
            .bind(("c", chunk))
            .await
            .unwrap()
            .check()
            .unwrap();
    }
    println!("SCALE filled 50000 entities in {} ms", started.elapsed().as_millis());
    let token = eunomia_backend::models_user::create_api_token_with(&app.state.control, &app.user.id, "scale", &eunomia_backend::scopes::ALL.iter().map(|s| s.to_string()).collect::<Vec<_>>(), None, None)
        .await
        .unwrap()
        .token;
    let call = |query: &'static str, method: &'static str, params: serde_json::Value| {
        let (router, token) = (app.router.clone(), token.clone());
        async move {
            use tower::ServiceExt;
            let body = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params});
            let mut req = axum::http::Request::builder()
                .method("POST")
                .uri(format!("/mcp{query}"))
                .header("authorization", format!("Bearer {token}"))
                .header("content-type", "application/json")
                .body(axum::body::Body::from(body.to_string()))
                .unwrap();
            req.extensions_mut().insert(axum::extract::ConnectInfo(std::net::SocketAddr::from(([127, 0, 0, 1], 4000))));
            let started = std::time::Instant::now();
            let resp = router.oneshot(req).await.unwrap();
            let bytes = http_body_util::BodyExt::collect(resp.into_body()).await.unwrap().to_bytes();
            (started.elapsed(), bytes.len(), serde_json::from_slice::<serde_json::Value>(&bytes).unwrap())
        }
    };
    let (took, bytes, list) = call("?pages=5000", "resources/list", json!({})).await;
    println!("SCALE resources/list pages=5000: {} ms, {bytes} bytes, {} entries", took.as_millis(), list["result"]["resources"].as_array().unwrap().len());
    let index = pages::index_uri(&vault);
    let (took, bytes, read) = call("", "resources/read", json!({"uri": index})).await;
    let text = read["result"]["contents"][0]["text"].as_str().unwrap();
    println!("SCALE index.md read: {} ms, {bytes} bytes, ends: {:?}", took.as_millis(), text.lines().last());
    assert!(text.contains("50000 entities in this space."), "{}", text.lines().last().unwrap_or_default());
}
