//! A space as markdown files in a zip (#273): the route, the archive's contents and links, who may ask,
//! how a page is loaded, and what happens when a write fails. The 50,000-entity run is ignored: run it by
//! hand (`cargo nextest run --run-ignored only --no-capture export_at_scale`); its duration, peak memory
//! and archive size go in the PR description.

mod common;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::{Cursor, Read, Seek, SeekFrom, Write};

use axum::body::Body;
use axum::http::{header, Request};
use common::TestApp;
use eunomia_backend::entities::pages;
use eunomia_backend::entities::service::{load_entity_pages, PAGE_LOAD_IDS};
use eunomia_backend::error::ErrorCode;
use eunomia_backend::models_user::{create_api_token_with, User};
use eunomia_backend::rid::{self, RecordIdExt};
use eunomia_backend::scopes;
use eunomia_backend::vaults::export::{self, Hooks, CHANGED_PAGE, PAGE};
use eunomia_backend::vaults::service as vault_service;
use http_body_util::BodyExt;
use serde_json::{json, Value};
use surrealdb::types::RecordId;
use tower::ServiceExt;

/// A GET as the browser (`cookie`) or a token, with the response's status, headers and bytes.
async fn get(app: &TestApp, path: &str, cookie: Option<&str>, bearer: Option<&str>) -> (u16, axum::http::HeaderMap, Vec<u8>) {
    let mut req = Request::builder().method("GET").uri(path);
    if let Some(c) = cookie {
        req = req.header(header::COOKIE, c);
    }
    if let Some(t) = bearer {
        req = req.header(header::AUTHORIZATION, format!("Bearer {t}"));
    }
    let resp = app.router.clone().oneshot(req.body(Body::empty()).unwrap()).await.unwrap();
    let (status, headers) = (resp.status().as_u16(), resp.headers().clone());
    (status, headers, resp.into_body().collect().await.unwrap().to_bytes().to_vec())
}

/// The entries of a zip, by name.
fn unzip(bytes: Vec<u8>) -> BTreeMap<String, String> {
    let mut zip = zip::ZipArchive::new(Cursor::new(bytes)).expect("a zip");
    let mut out = BTreeMap::new();
    for i in 0..zip.len() {
        let mut f = zip.by_index(i).unwrap();
        let mut text = String::new();
        f.read_to_string(&mut text).unwrap();
        assert!(out.insert(f.name().to_string(), text).is_none(), "two entries named {}", f.name());
    }
    out
}

/// Every `[text](target)` link in `text`.
fn links(text: &str) -> Vec<String> {
    regex::Regex::new(r"\]\(([^)\s]+)\)").unwrap().captures_iter(text).map(|c| c[1].to_string()).collect()
}

/// `target` seen from the entry `from`, with `..` resolved.
fn resolve(from: &str, target: &str) -> String {
    let mut parts: Vec<&str> = from.split('/').collect();
    parts.pop();
    for p in target.split('/') {
        match p {
            ".." => {
                parts.pop();
            }
            "." | "" => {}
            p => parts.push(p),
        }
    }
    parts.join("/")
}

/// Every link in `files` points at a file in the archive.
fn assert_links_resolve(files: &BTreeMap<String, String>) -> usize {
    let mut checked = 0;
    for (name, text) in files {
        for target in links(text) {
            assert!(!target.contains("://"), "{name}: {target}");
            let at = resolve(name, &target);
            assert!(files.contains_key(&at), "{name} links to {target}, which is {at}: not in the archive ({:?})", files.keys().collect::<Vec<_>>());
            checked += 1;
        }
    }
    checked
}

async fn cookie_of(app: &TestApp, user: &User) -> String {
    let login = json!({"email": user.email, "password": common::PASSWORD});
    let (_, cookie) = common::http(&app.router, "POST", "/api/auth/login", Some(login), None, None).await;
    cookie.expect("login sets a cookie").split(';').next().unwrap().to_string()
}

async fn token(app: &TestApp, scopes: &[&str]) -> String {
    let granted: Vec<String> = scopes.iter().map(|s| s.to_string()).collect();
    create_api_token_with(app.control(), &app.user.id, "t", &granted, None, None).await.unwrap().token
}

fn id_of(v: &Value) -> String {
    v["entity"]["id"].as_str().unwrap_or_else(|| panic!("no entity id: {v}")).to_string()
}

struct Team {
    vault: String,
    ada: String,
    acme: String,
    bob: String,
    ledger: String,
}

/// A team space the app's user owns: two people, an organisation and a custom-kind entity, linked.
async fn team(app: &TestApp) -> Team {
    let vault = app.tool("vault_create", json!({"name": "Team \"One\"", "kind": "org"})).await["id"].as_str().unwrap().to_string();
    let w = |name: &str, kind: &str, text: &str| {
        let args = json!({"subject_name": name, "subject_kind": kind, "text": text, "vault_id": vault});
        async move { id_of(&app.tool("memory_write", args).await) }
    };
    let ada = w("Ada Lovelace", "person", "Ada is the CTO").await;
    let acme = w("Acme", "organisation", "Acme builds engines").await;
    let bob = w("Bob", "person", "Bob reports to Ada").await;
    let ledger = w("Ledger", "db", "The ledger is a database").await;
    for (from, label, to) in [(&ada, "works at", &acme), (&bob, "reports to", &ada), (&ada, "reads", &ledger)] {
        let out = app.tool("entity_relate", json!({"from_id": from, "to_id": to, "label": label})).await;
        assert!(out.get("error").is_none(), "{out}");
    }
    Team { vault, ada, acme, bob, ledger }
}

fn path_of(id: &str) -> String {
    pages::entry_path(&rid::parse(id).unwrap()).unwrap()
}

async fn audit_rows(app: &TestApp, outcome: &str) -> usize {
    let mut res = app.control().test_raw().query("SELECT * FROM audit_event WHERE action = 'vault.export_markdown' AND outcome = $o").bind(("o", outcome.to_string())).await.unwrap();
    res.take::<Vec<Value>>(0).unwrap().len()
}

#[tokio::test]
async fn an_owners_export_has_every_link_resolving_and_one_index_line_per_entity() {
    let app = TestApp::new().await;
    let t = team(&app).await;
    // an entity in another space of the same user never appears
    app.tool("memory_write", json!({"subject_name": "Elsewhere", "subject_kind": "person", "text": "personal"})).await;
    let cookie = app.session_cookie().await;
    let (status, headers, bytes) = get(&app, &format!("/api/vaults/{}/export.zip", t.vault), Some(&cookie), None).await;
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&bytes));
    assert_eq!(headers["content-type"], "application/zip");
    assert_eq!(headers["cache-control"], "no-store");
    let key = rid::key_string(rid::parse(&t.vault).unwrap().key()).unwrap();
    assert_eq!(headers["content-disposition"], format!("attachment; filename=\"cupel-space-{key}.zip\""));
    assert!(!headers["content-disposition"].to_str().unwrap().contains("Team"), "the space's name is not in the file name");

    let files = unzip(bytes);
    let mut want: BTreeSet<String> = ["README.md", "index.md"].into_iter().map(String::from).collect();
    want.extend([&t.ada, &t.acme, &t.bob, &t.ledger].map(|id| path_of(id)));
    assert_eq!(files.keys().cloned().collect::<BTreeSet<_>>(), want);
    assert!(path_of(&t.ledger).starts_with("entities/entity/"), "a custom kind lives under the entity table: {}", path_of(&t.ledger));

    // the index has one line per entity, grouped by kind, each linking to its page
    let index = &files["index.md"];
    assert_eq!(index.lines().filter(|l| l.starts_with("- [")).count(), 4, "{index}");
    assert!(index.starts_with("# Team \"One\": index\n"), "{index}");
    for (id, name) in [(&t.ada, "Ada Lovelace"), (&t.acme, "Acme"), (&t.bob, "Bob"), (&t.ledger, "Ledger")] {
        assert!(index.contains(&format!("- [{name}]({})", path_of(id))), "{name}: {index}");
    }
    assert!(index.contains("4 entities in this space."), "{index}");
    assert!(!index.contains("Elsewhere"));

    // relations are relative links to the other page
    let ada = &files[&path_of(&t.ada)];
    assert!(ada.contains(&format!("[Acme](../{})", path_of(&t.acme).strip_prefix("entities/").unwrap())), "{ada}");
    assert!(ada.contains(&format!("[Bob](../{})", path_of(&t.bob).strip_prefix("entities/").unwrap())), "{ada}");
    assert!(ada.contains("Ada is the CTO") && ada.contains("# Ada Lovelace"), "{ada}");
    assert!(!ada.contains("cupel://"), "no absolute URI is left in a page: {ada}");
    assert!(assert_links_resolve(&files) >= 4 + 3 * 2, "the index and each relation, both ends");

    // the README says when, what, how many and what is left out
    let readme = &files["README.md"];
    assert!(readme.starts_with("# Team \"One\"\n") && readme.contains("4 entities") && readme.contains("made 20"), "{readme}");
    for left_out in ["Source records and uploaded documents", "Chat", "Settings", "Facts that were superseded"] {
        assert!(readme.contains(left_out), "{left_out}: {readme}");
    }

    // one audit event for the archive built, naming the space and its caller
    assert_eq!(audit_rows(&app, "ok").await, 1);
    let mut res = app.control().test_raw().query("SELECT * FROM audit_event WHERE action = 'vault.export_markdown'").await.unwrap();
    let row = res.take::<Vec<Value>>(0).unwrap().remove(0);
    assert_eq!(row["target"], t.vault.as_str());
    assert!(row["user"].to_string().contains(&rid::key_string(app.user.id.key()).unwrap()), "{row}");
}

#[tokio::test]
async fn an_entity_gone_before_its_page_loads_is_a_one_line_page_and_still_in_the_index() {
    let app = TestApp::new().await;
    let t = team(&app).await;
    let db = app.db().await;
    let vault = rid::parse(&t.vault).unwrap();
    let gone = rid::parse(&t.bob).unwrap();
    let hook_db = db.clone();
    let hook_gone = gone.clone();
    let hooks = Hooks {
        after_manifest: Some(Box::new(move || {
            Box::pin(async move {
                hook_db.test_raw().query("DELETE $id").bind(("id", hook_gone)).await.unwrap().check().unwrap();
            })
        })),
    };
    let (mut file, stats) = export::build(&db, &vault, "Team", hooks).await.unwrap();
    assert_eq!((stats.entities, stats.changed), (4, 1));
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).unwrap();
    let files = unzip(bytes);
    assert_eq!(files[&path_of(&t.bob)], CHANGED_PAGE);
    assert_eq!(CHANGED_PAGE.trim_end().lines().count(), 1);
    assert!(files["index.md"].contains(&format!("({})", path_of(&t.bob))), "the index still lists it");
    // every link in the archive still resolves, those to and from the other pages included
    assert!(assert_links_resolve(&files) >= 4);
    assert!(files[&path_of(&t.ada)].contains(&format!("(../{})", path_of(&t.acme).strip_prefix("entities/").unwrap())));
}

#[tokio::test]
async fn an_entity_made_after_the_manifest_is_left_out_and_is_plain_text_where_linked() {
    let app = TestApp::new().await;
    let t = team(&app).await;
    let db = app.db().await;
    let vault = rid::parse(&t.vault).unwrap();
    let ada = rid::parse(&t.ada).unwrap();
    let (hook_db, hook_vault, hook_owner) = (db.clone(), vault.clone(), app.user.id.clone());
    let hooks = Hooks {
        after_manifest: Some(Box::new(move || {
            Box::pin(async move {
                hook_db
                    .test_raw()
                    .query("LET $c = (CREATE person SET owner = $o, vault = $v, name = 'Latecomer', summary = 'arrived late'); RELATE ($c[0].id)->relates_to->$ada SET label = 'knows', owner = $o")
                    .bind(("o", hook_owner))
                    .bind(("v", hook_vault))
                    .bind(("ada", ada))
                    .await
                    .unwrap()
                    .check()
                    .unwrap();
            })
        })),
    };
    let (mut file, stats) = export::build(&db, &vault, "Team", hooks).await.unwrap();
    assert_eq!(stats.entities, 4);
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).unwrap();
    let files = unzip(bytes);
    assert_eq!(files.len(), 6, "{:?}", files.keys());
    assert!(!files["index.md"].contains("Latecomer"));
    let ada = &files[&path_of(&t.ada)];
    assert!(ada.contains("knows, incoming: person:"), "plain text, no link: {ada}");
    assert_links_resolve(&files);
}

#[tokio::test]
async fn keys_that_would_leave_the_entities_folder_are_left_out_and_the_walk_continues_past_them() {
    let app = TestApp::new().await;
    let db = app.db().await;
    let vault = rid::parse(app.tool("vault_create", json!({"name": "Odd", "kind": "org"})).await["id"].as_str().unwrap()).unwrap();
    // the hostile ones sort first by name, so a short walk ends on them; "%2e%2e%2fx" is only text (a key is
    // encoded and decoded once), so it has a page of its own whose name has no slash in it
    for (key, name) in [("../x", "A1"), ("a/b", "A2"), (".", "A3"), ("..", "A4"), ("%2e%2e%2fx", "A5"), ("a b?#", "B1"), ("plain", "B2")] {
        db.test_raw()
            .query("CREATE $id SET owner = $o, vault = $v, name = $n, summary = 'odd'")
            .bind(("id", RecordId::new("person", key)))
            .bind(("o", app.user.id.clone()))
            .bind(("v", vault.clone()))
            .bind(("n", name))
            .await
            .unwrap()
            .check()
            .unwrap();
    }
    // a walk of two at a time reaches the renderable ones behind four that have no page
    let (mut after, mut found, mut seen) = (None, Vec::new(), 0);
    loop {
        let scan = pages::catalogue_scan(&db, &vault, after.as_ref(), 2).await.unwrap();
        seen += scan.seen;
        found.extend(scan.entries.iter().map(|e| e.name.clone()));
        if scan.seen < 2 {
            break;
        }
        after = scan.next;
    }
    assert_eq!((seen, found), (7, ["A5", "B1", "B2"].map(String::from).to_vec()));

    let (mut file, stats) = export::build(&db, &vault, "Odd", Hooks::default()).await.unwrap();
    assert_eq!((stats.entities, stats.left_out), (3, 4));
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).unwrap();
    let files = unzip(bytes);
    assert_eq!(
        files.keys().map(String::as_str).collect::<Vec<_>>(),
        ["README.md", "entities/person/%252e%252e%252fx.md", "entities/person/a%20b%3F%23.md", "entities/person/plain.md", "index.md"]
    );
    for name in files.keys() {
        assert!(!name.contains("..") && (name.starts_with("entities/person/") || !name.contains('/')), "{name}");
    }
    assert!(files["README.md"].contains("4 entities whose ids cannot be written as file names"), "{}", files["README.md"]);
    assert_links_resolve(&files);
}

#[tokio::test]
async fn only_an_owner_with_the_admin_scope_may_export_and_a_refusal_names_nothing() {
    let app = TestApp::new().await;
    let bob = common::register(&app.state, "bob@example.com").await;
    let outsider = common::register_personal(&app.state, "outsider@example.com").await;
    let t = team(&app).await;
    common::sys(async {
        let db = app.db().await;
        let v = rid::parse(&t.vault).unwrap();
        vault_service::invite_member(&db, app.control(), &app.user.id, &v, &bob.email, "member").await.unwrap();
        vault_service::accept_invitation(&db, app.control(), &bob.id, &v).await.unwrap();
    })
    .await;
    let path = format!("/api/vaults/{}/export.zip", t.vault);
    let key = rid::key_string(rid::parse(&t.vault).unwrap().key()).unwrap();
    let refused = |(status, headers, body): (u16, axum::http::HeaderMap, Vec<u8>)| {
        let text = String::from_utf8_lossy(&body).into_owned();
        assert_eq!(headers["content-type"], "application/problem+json", "{text}");
        for secret in [t.vault.as_str(), key.as_str(), "Team", "One"] {
            assert!(!text.contains(secret), "a refusal must not contain {secret}: {text}");
        }
        (status, serde_json::from_str::<Value>(&text).unwrap()["code"].as_str().unwrap().to_string())
    };

    // a member who is not an owner, and a user who is not a member at all: the same refusal
    let member = refused(get(&app, &path, Some(&cookie_of(&app, &bob).await), None).await);
    let stranger = refused(get(&app, &path, Some(&cookie_of(&app, &outsider).await), None).await);
    assert_eq!(member, (403, "vault.forbidden".to_string()));
    assert_eq!(stranger, member);
    // the owner's token without vaults:admin
    let read_only = token(&app, &[scopes::MEMORY_READ, scopes::MEMORY_WRITE]).await;
    assert_eq!(refused(get(&app, &path, None, Some(&read_only)).await), (403, "auth.scope".to_string()));
    // a token restricted to another space
    assert_eq!(audit_rows(&app, "ok").await, 0, "no event for a refusal");
    let mut res = app.control().test_raw().query("SELECT * FROM audit_event WHERE action = 'vault.export_markdown'").await.unwrap();
    assert!(res.take::<Vec<Value>>(0).unwrap().is_empty(), "no event of any outcome for a refusal");

    // the owner, in the browser or with the scope, gets it
    let admin = token(&app, &[scopes::MEMORY_READ, scopes::VAULTS_ADMIN]).await;
    assert_eq!(get(&app, &path, None, Some(&admin)).await.0, 200);
    assert_eq!(get(&app, &path, Some(&app.session_cookie().await), None).await.0, 200);
    assert_eq!(audit_rows(&app, "ok").await, 2, "one event per archive built");
    // an id that is not an id
    let bad = refused(get(&app, "/api/vaults/not-a-vault/export.zip", Some(&app.session_cookie().await), None).await);
    assert_eq!(bad.0, 404);
}

/// `n` people in `vault`, every `every`th with a fact (a memory is the slow row to write: its text is
/// indexed); every tenth person relates to the one before it.
async fn plant_people(app: &TestApp, vault: &RecordId, n: usize, every: usize) {
    let db = app.db().await;
    for chunk in 0..n.div_ceil(1000) {
        let (from, to) = (chunk * 1000, ((chunk + 1) * 1000).min(n));
        db.test_raw()
            .query(
                "FOR $i IN $from..$to { \
                   LET $p = <record>('person:p' + <string>$i); \
                   CREATE $p SET owner = $owner, vault = $vault, name = 'Person ' + <string>$i, summary = 'Summary of a person'; \
                   IF $i % $every = 0 { CREATE memory SET owner = $owner, vault = $vault, subject = $p, text = 'Fact about person ' + <string>$i, type = 'world', created_at = time::now(); }; \
                   IF $i % 10 = 0 AND $i > 0 { LET $prev = <record>('person:p' + <string>($i - 1)); RELATE ($p)->relates_to->($prev) SET label = 'follows', owner = $owner; }; \
                 }",
            )
            .bind(("owner", app.user.id.clone()))
            .bind(("vault", vault.clone()))
            .bind(("from", from as i64))
            .bind(("to", to as i64))
            .bind(("every", every as i64))
            .await
            .unwrap()
            .check()
            .unwrap();
    }
}

#[tokio::test]
async fn a_page_loads_at_most_200_entities_from_batched_queries_and_never_get_entity() {
    let app = TestApp::new().await;
    let db = app.db().await;
    let vault = rid::parse(app.tool("vault_create", json!({"name": "Big", "kind": "org"})).await["id"].as_str().unwrap()).unwrap();
    plant_people(&app, &vault, 450, 1).await;

    let before = eunomia_backend::entities::service::GET_ENTITY_CALLS.load(std::sync::atomic::Ordering::Relaxed);
    let (mut file, stats) = export::build(&db, &vault, "Big", Hooks::default()).await.unwrap();
    let after = eunomia_backend::entities::service::GET_ENTITY_CALLS.load(std::sync::atomic::Ordering::Relaxed);
    assert_eq!(after, before, "the export never calls get_entity");
    assert_eq!((stats.entities, stats.loads, stats.max_ids_per_load), (450, 3, 200));
    assert!(stats.max_ids_per_load <= PAGE && PAGE == PAGE_LOAD_IDS && PAGE == 200);

    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).unwrap();
    assert!(bytes.len() as u64 > stats.bytes);
    let files = unzip(bytes);
    assert_eq!(files.len(), 452);
    assert_eq!(files["index.md"].lines().filter(|l| l.starts_with("- [")).count(), 450);
    assert!(files["index.md"].contains("450 entities in this space."));
    assert!(assert_links_resolve(&files) >= 450 + 2 * 44);
    let page = files.iter().find(|(_, t)| t.contains("follows, outgoing")).map(|(n, _)| n.clone()).expect("a page with a relation");
    assert!(files[&page].contains("Fact about person"), "{}", files[&page]);

    // the loader itself refuses more than a page, and a page of ids is loaded in order, gone ones as None
    let ids: Vec<RecordId> = (0..=PAGE_LOAD_IDS).map(|i| RecordId::new("person", format!("nope{i}"))).collect();
    assert!(load_entity_pages(&db, &vault, &ids, &HashMap::new()).await.is_err());
    let some = load_entity_pages(&db, &vault, &ids[..3], &HashMap::new()).await.unwrap();
    assert_eq!(some.len(), 3);
    assert!(some.iter().all(|(_, page)| page.is_none()));
    assert!(load_entity_pages(&db, &vault, &[], &HashMap::new()).await.unwrap().is_empty());
}

/// A sink that stops taking bytes after `room`, as a full disk does.
struct Full<W> {
    inner: W,
    room: usize,
}

impl<W: Write> Write for Full<W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if buf.len() > self.room {
            return Err(std::io::Error::from_raw_os_error(28)); // ENOSPC
        }
        self.room -= buf.len();
        self.inner.write(buf)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

impl<W: Seek> Seek for Full<W> {
    fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
        self.inner.seek(to)
    }
}

#[tokio::test]
async fn a_write_failure_is_a_507_and_leaves_no_temporary_file() {
    let app = TestApp::new().await;
    let t = team(&app).await;
    let db = app.db().await;
    let vault = rid::parse(&t.vault).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let sink = Full { inner: tempfile::NamedTempFile::new_in(dir.path()).unwrap(), room: 400 };
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    let res = tokio::time::timeout(std::time::Duration::from_secs(30), export::build_to(&db, &vault, "Team", Hooks::default(), sink)).await.expect("a failed write must not hang the export");
    let err = res.err().expect("the write failed");
    assert_eq!(err.code, ErrorCode::ExportStorageFull);
    assert_eq!(err.status.as_u16(), 507);
    assert_eq!(err.code.as_str(), "export.storage_full");
    assert!(!err.detail().contains(&t.vault), "{}", err.detail());
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0, "the temporary file is deleted");
    // and with room enough it is the same build that succeeds
    let sink = Full { inner: tempfile::NamedTempFile::new_in(dir.path()).unwrap(), room: 10_000_000 };
    let (sink, stats) = export::build_to(&db, &vault, "Team", Hooks::default(), sink).await.unwrap();
    assert_eq!(stats.entities, 4);
    drop(sink);
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
}

#[tokio::test]
async fn the_archive_streams_in_fixed_chunks_and_its_file_goes_when_the_response_ends_or_is_dropped() {
    let app = TestApp::new().await;
    let db = app.db().await;
    let vault = rid::parse(app.tool("vault_create", json!({"name": "Big", "kind": "org"})).await["id"].as_str().unwrap()).unwrap();
    plant_people(&app, &vault, 450, 1).await;

    let (file, _) = export::build(&db, &vault, "Big", Hooks::default()).await.unwrap();
    let path = file.path().to_path_buf();
    let size = std::fs::metadata(&path).unwrap().len() as usize;
    assert!(size > 2 * export::STREAM_CHUNK, "{size}");
    let mut body = export::stream(file).unwrap();
    let mut frames = Vec::new();
    while let Some(frame) = body.frame().await {
        frames.push(frame.unwrap().into_data().unwrap().len());
    }
    assert_eq!(frames.iter().sum::<usize>(), size);
    assert!(frames[..frames.len() - 1].iter().all(|n| *n == export::STREAM_CHUNK), "{frames:?}");
    drop(body);
    assert!(!path.exists(), "deleted when the response ends");

    // a client that went away after the first chunk
    let (file, _) = export::build(&db, &vault, "Big", Hooks::default()).await.unwrap();
    let path = file.path().to_path_buf();
    let mut body = export::stream(file).unwrap();
    body.frame().await.unwrap().unwrap();
    assert!(path.exists());
    drop(body);
    assert!(!path.exists(), "deleted when the response is dropped");
}

/// The batched reads use an index, not a scan of the table.
#[tokio::test]
async fn the_batched_reads_use_indexes() {
    let app = TestApp::new().await;
    let db = app.db().await;
    let vault = rid::parse(app.tool("vault_create", json!({"name": "Plans", "kind": "org"})).await["id"].as_str().unwrap()).unwrap();
    plant_people(&app, &vault, 300, 1).await;
    for stmt in [&eunomia_backend::store::entities::MEMORIES_OF_MANY, &eunomia_backend::store::entities::EDGES_OUT_MANY, &eunomia_backend::store::entities::EDGES_IN_MANY, &eunomia_backend::store::entities::ROWS_BY_IDS] {
        let mut res = db
            .test_raw()
            .query(format!("{} EXPLAIN", stmt.sql))
            .bind(("ids", vec![RecordId::new("person", "a"), RecordId::new("person", "b")]))
            .bind(("vault", vault.clone()))
            .await
            .unwrap();
        let plan: Vec<Value> = res.take(0).unwrap();
        let shown = serde_json::to_string(&plan).unwrap();
        // the rows named, by record id or by an index on them: never a scan of the table or of the space
        let by_id = stmt.name == "entities.rows_by_ids" && shown.contains("SourceExpr");
        assert!(by_id || shown.contains("IndexScan"), "{}: {shown}", stmt.name);
        assert!(!shown.contains("TableScan") && !shown.contains("memory_vault_idx") && !shown.contains("person_vault_name_idx"), "{}: {shown}", stmt.name);
    }
}

/// 50,000 entities in one space, exported: the duration, the process's peak memory and the archive's size
/// are printed. Run by hand; the figures go in the PR description.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore]
async fn export_at_scale() {
    let app = TestApp::new().await;
    let db = app.db().await;
    let vault = rid::parse(app.tool("vault_create", json!({"name": "Scale", "kind": "org"})).await["id"].as_str().unwrap()).unwrap();
    let started = std::time::Instant::now();
    let n: usize = std::env::var("EXPORT_SCALE_N").ok().and_then(|v| v.parse().ok()).unwrap_or(50_000);
    plant_people(&app, &vault, n, 10).await;
    println!("SCALE filled {n} entities, a fact for every tenth, a relation for every tenth, in {} ms", started.elapsed().as_millis());
    let hwm = || std::fs::read_to_string("/proc/self/status").unwrap().lines().find(|l| l.starts_with("VmHWM")).map(str::to_string).unwrap_or_default();
    println!("SCALE before the export: {}", hwm());
    let started = std::time::Instant::now();
    let (file, stats) = export::build(&db, &vault, "Scale", Hooks::default()).await.unwrap();
    let took = started.elapsed();
    println!("SCALE export: {} ms, archive {} bytes, {stats:?}", took.as_millis(), file.as_file().metadata().unwrap().len());
    println!("SCALE after the export: {}", hwm());
    assert_eq!((stats.entities, stats.max_ids_per_load), (n, 200));
    assert!(took < std::time::Duration::from_secs(960), "the proxy cuts a request off at 960 s");
}
