//! MCP resources over the memory (issue #268): a markdown page per entity and an index per space.
//!
//! `resources/list` is paginated by an opaque cursor, `resources/templates/list` names the page URI
//! template and `resources/read` renders a page on every read (`entities::pages`). The `eunomia://skill`
//! resource stays in `mcp.rs`; this module is handed its entry to put first. Skills as resources (#269,
//! `skill_pages`) follow: the caller's memory skill after it, then, per space that allows it, the skills an
//! owner of the space saved.
//!
//! Not-found, unreadable and wrong-space all return [`not_found`], one fixed body that does not echo the
//! URI.

use base64::Engine as _;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use surrealdb::types::RecordId;

use super::mcp::error_response;
use crate::authz::Action;
use crate::entities::pages::{self, After, CatalogueEntry, ResourceRef};
use crate::entities::service::{self as entities, ENTITY_TABLES};
use crate::error::{AppError, ErrorCode};
use crate::models_user::User;
use crate::rid::RecordIdExt;
use crate::skill_pages::{self, SkillRef};
use crate::state::AppState;
use crate::vaults::service as vaults;

/// Entries in one `resources/list` response.
pub const LIST_LIMIT: usize = 500;
/// Largest `pages=N` on the `/mcp` URL.
pub const MAX_PAGES: usize = 5000;
const CURSOR_VERSION: &str = "v1.";
const MAX_CURSOR_BYTES: usize = 2048;
const MIME: &str = "text/markdown";

/// The `pages=N` parameter of the `/mcp` URL: how many entity pages each space lists in
/// `resources/list`. `None` without it; an error (HTTP 400) for `0`, a non-number or more than
/// [`MAX_PAGES`].
pub fn parse_pages(query: Option<&str>) -> Result<Option<usize>, AppError> {
    let Some(value) = query.into_iter().flat_map(|q| q.split('&')).find_map(|kv| kv.strip_prefix("pages=")) else { return Ok(None) };
    match value.parse::<usize>() {
        Ok(n) if (1..=MAX_PAGES).contains(&n) => Ok(Some(n)),
        _ => Err(AppError::bad_request(format!("pages must be a whole number from 1 to {MAX_PAGES}"))),
    }
}

/// The one body for a resource that does not exist, cannot be read or is in another space.
pub fn not_found(id: Value) -> Value {
    error_response(id, -32002, ErrorCode::ResourceNotFound, "Resource not found")
}

fn invalid_cursor(id: Value) -> Value {
    error_response(id, -32602, ErrorCode::ValidationInvalid, "Invalid cursor")
}

fn internal(id: Value) -> Value {
    error_response(id, -32603, ErrorCode::Internal, "could not load the resources")
}

/// The result of `resources/templates/list`.
pub fn templates() -> Value {
    json!({ "resourceTemplates": [{
        "uriTemplate": "cupel://vaults/{vault_key}/entities/{table}/{key}.md",
        "name": "entity-page",
        "title": "Entity page",
        "description": "One person, organisation, topic or code entity as markdown: summary, facts, links, properties.",
        "mimeType": MIME,
    }] })
}

// ---------------------------------------------------------------------------------------------
// The cursor
// ---------------------------------------------------------------------------------------------

/// Where a listing stopped: in which space, and how much of it is done.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Cursor {
    /// The `pages=N` value the walk began with (`0`: none).
    p: usize,
    /// The space's record id.
    v: String,
    /// `start`: nothing of the space listed; `indexed`: its index is; `page`: pages up to `t`/`k`/`n`;
    /// `skills`: its pages are done and its skills are listed up to the name `n`.
    s: String,
    #[serde(default)]
    t: usize,
    #[serde(default)]
    k: String,
    #[serde(default)]
    n: String,
    /// Pages of this space already listed.
    #[serde(default)]
    c: usize,
}

/// A listing's place: the space (an index into the sorted spaces), and how much of it is done.
#[derive(Debug, Clone)]
struct Place {
    space: usize,
    indexed: bool,
    after: Option<After>,
    listed: usize,
    /// In the space's skills: the name listed last (`""`: none yet). `None` while its pages are listed.
    skills: Option<String>,
}

fn encode_cursor(pages: Option<usize>, vault: &RecordId, place: &Place) -> String {
    let (s, t, k, n) = match (&place.skills, &place.after, place.indexed) {
        (Some(name), _, _) => ("skills", 0, String::new(), name.clone()),
        (None, Some(a), _) => ("page", a.t, a.k.clone(), a.n.clone()),
        (None, None, true) => ("indexed", 0, String::new(), String::new()),
        (None, None, false) => ("start", 0, String::new(), String::new()),
    };
    let cursor = Cursor { p: pages.unwrap_or(0), v: vault.to_string(), s: s.into(), t, k, n, c: place.listed };
    let json = serde_json::to_vec(&cursor).unwrap_or_default();
    format!("{CURSOR_VERSION}{}", base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(json))
}

fn decode_cursor(raw: &str) -> Option<Cursor> {
    if raw.len() > MAX_CURSOR_BYTES {
        return None;
    }
    let body = raw.strip_prefix(CURSOR_VERSION)?;
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(body).ok()?;
    let cursor: Cursor = serde_json::from_slice(&bytes).ok()?;
    let valid = matches!(cursor.s.as_str(), "start" | "indexed" | "page" | "skills") && cursor.t < ENTITY_TABLES.len() && cursor.p <= MAX_PAGES;
    valid.then_some(cursor)
}

// ---------------------------------------------------------------------------------------------
// Entries
// ---------------------------------------------------------------------------------------------

fn index_entry(vault: &RecordId, space_name: &str) -> Value {
    json!({
        "uri": pages::index_uri(vault),
        "name": "index",
        "title": format!("{space_name}: index"),
        "description": format!("People and topics in {space_name}"),
        "mimeType": MIME,
    })
}

fn page_entry(vault: &RecordId, e: &CatalogueEntry) -> Option<Value> {
    Some(json!({
        "uri": pages::page_uri(vault, &e.id)?,
        "name": e.name,
        "title": e.name,
        "description": e.description,
        "mimeType": MIME,
    }))
}

fn skill_entry(vault: &RecordId, e: &skill_pages::SkillEntry) -> Option<Value> {
    Some(json!({
        "uri": skill_pages::skill_uri(vault, &e.name)?,
        "name": e.name,
        "description": e.description,
        "mimeType": MIME,
    }))
}

/// The caller's memory skill as a `skill://` resource.
fn memory_skill_entry() -> Value {
    json!({
        "uri": skill_pages::memory_uri(),
        "name": skill_pages::MEMORY_SKILL_NAME,
        "title": concat!(crate::product_name!(), " memory skill"),
        "description": super::mcp::SKILL_DESCRIPTION,
        "mimeType": MIME,
    })
}

/// Every space the caller can read, by record id, with its name.
async fn readable_spaces(db: &crate::pool::OrgDb, user: &User) -> Result<Vec<(RecordId, String)>, AppError> {
    let mut spaces: Vec<(String, RecordId, String)> = vaults::list_my_vaults(db, &user.id)
        .await?
        .into_iter()
        .filter_map(|v| crate::rid::parse(&v.id).ok().map(|id| (v.id, id, v.name)))
        .collect();
    spaces.sort_by(|a, b| a.0.cmp(&b.0));
    spaces.dedup_by(|a, b| a.0 == b.0);
    Ok(spaces.into_iter().map(|(_, id, name)| (id, name)).collect())
}

/// `resources/list`: `skill` first (the first response only), then, for each readable space, its index
/// and (with `pages=N`) its first N pages in catalogue order. At most [`LIST_LIMIT`] entries per response.
pub async fn list(state: &AppState, user: &User, id: Value, params: &Value, pages_per_space: Option<usize>, skill: Option<Value>) -> Value {
    let cursor = match params.get("cursor") {
        None | Some(Value::Null) => None,
        Some(Value::String(raw)) => match decode_cursor(raw) {
            Some(c) if c.p == pages_per_space.unwrap_or(0) => Some(c),
            _ => return invalid_cursor(id),
        },
        Some(_) => return invalid_cursor(id),
    };
    let mut out: Vec<Value> = Vec::new();
    if cursor.is_none() {
        // the memory skill again as a `skill://` resource: it goes with the first, whenever `eunomia://skill` does
        out.extend(skill.map(|s| (s, memory_skill_entry())).into_iter().flat_map(|(a, b)| [a, b]));
    }
    // a credential without memory:read is offered nothing (and has no cursor to resume)
    if !crate::authz::current().is_some_and(|c| c.allows(crate::scopes::MEMORY_READ)) {
        return if cursor.is_some() { invalid_cursor(id) } else { super::mcp::result_response(id, json!({ "resources": out })) };
    }
    let Ok(org) = state.org(&user.org).await else { return internal(id) };
    let Ok(spaces) = readable_spaces(&org.db, user).await else { return internal(id) };

    let mut place = match &cursor {
        None => Place { space: 0, indexed: false, after: None, listed: 0, skills: None },
        Some(c) => {
            let Some(space) = spaces.iter().position(|(v, _)| v.to_string() == c.v) else { return invalid_cursor(id) };
            let after = (c.s == "page").then(|| After { t: c.t, k: c.k.clone(), n: c.n.clone() });
            let skills = (c.s == "skills").then(|| c.n.clone());
            Place { space, indexed: c.s != "start", after, listed: c.c, skills }
        }
    };

    let mut next: Option<String> = None;
    while let Some((vault, name)) = spaces.get(place.space) {
        if out.len() >= LIST_LIMIT {
            // full: say where to resume, unless nothing is left
            match more_remains(&org.db, &spaces, &mut place, pages_per_space).await {
                Ok(true) => next = Some(encode_cursor(pages_per_space, &spaces[place.space].0, &place)),
                Ok(false) => {}
                Err(_) => return internal(id),
            }
            break;
        }
        if !place.indexed {
            out.push(index_entry(vault, name));
            place.indexed = true;
            continue;
        }
        match (&place.skills, pages_per_space) {
            (None, Some(n)) if place.listed < n => {
                let want = (n - place.listed).min(LIST_LIMIT - out.len());
                let Ok(rows) = pages::catalogue_page(&org.db, vault, place.after.as_ref(), want).await else { return internal(id) };
                let exhausted = rows.len() < want;
                if let Some(last) = rows.last() {
                    place.after = Some(last.position());
                }
                place.listed += rows.len();
                out.extend(rows.iter().filter_map(|e| page_entry(vault, e)));
                if exhausted {
                    place.skills = Some(String::new());
                }
            }
            (None, _) => place.skills = Some(String::new()),
            (Some(after), _) => {
                let want = LIST_LIMIT - out.len();
                let Ok(rows) = skill_pages::exposed_page(&org.db, vault, after, want).await else { return internal(id) };
                let exhausted = rows.len() < want;
                if let Some(last) = rows.last() {
                    place.skills = Some(last.name.clone());
                }
                out.extend(rows.iter().filter_map(|e| skill_entry(vault, e)));
                if exhausted {
                    advance(&mut place);
                }
            }
        }
    }
    let mut result = json!({ "resources": out });
    if let Some(next) = next {
        result["nextCursor"] = json!(next);
    }
    super::mcp::result_response(id, result)
}

fn advance(place: &mut Place) {
    *place = Place { space: place.space + 1, indexed: false, after: None, listed: 0, skills: None };
}

/// Whether anything is left to list from `place` on, settling it on the first thing that is (so the
/// cursor built from it resumes there).
async fn more_remains(db: &crate::pool::OrgDb, spaces: &[(RecordId, String)], place: &mut Place, pages_per_space: Option<usize>) -> Result<bool, AppError> {
    loop {
        let Some((vault, _)) = spaces.get(place.space) else { return Ok(false) };
        if !place.indexed {
            return Ok(true);
        }
        if place.skills.is_none() {
            if let Some(n) = pages_per_space
                && place.listed < n
                && !pages::catalogue_page(db, vault, place.after.as_ref(), 1).await?.is_empty()
            {
                return Ok(true);
            }
            place.skills = Some(String::new());
        }
        if !skill_pages::exposed_page(db, vault, place.skills.as_deref().unwrap_or_default(), 1).await?.is_empty() {
            return Ok(true);
        }
        advance(place);
    }
}

// ---------------------------------------------------------------------------------------------
// resources/read
// ---------------------------------------------------------------------------------------------

/// `resources/read` for a `cupel://` URI. The caller has checked the credential carries `memory:read`.
pub async fn read(state: &AppState, user: &User, id: Value, uri: &str) -> Value {
    if uri.starts_with(skill_pages::URI_PREFIX) {
        return read_skill(state, user, id, uri).await;
    }
    let Some(target) = pages::parse_resource_uri(uri) else { return not_found(id) };
    let Ok(org) = state.org(&user.org).await else { return internal(id) };
    let db = &org.db;
    let vault = match &target {
        ResourceRef::Index { vault } | ResourceRef::Page { vault, .. } => vault,
    };
    match crate::authz::authorize(db, &user.id, Action::ReadMemories, vault).await {
        Ok(_) => {}
        Err(e) if matches!(e.code, ErrorCode::VaultForbidden | ErrorCode::AuthScope | ErrorCode::VaultNotFound) => return not_found(id),
        Err(_) => return internal(id),
    }
    let text = match target {
        ResourceRef::Index { vault } => {
            let Ok(spaces) = readable_spaces(db, user).await else { return internal(id) };
            let Some((_, name)) = spaces.into_iter().find(|(v, _)| *v == vault) else { return not_found(id) };
            match pages::load_index(db, &vault, &name).await {
                Ok(index) => pages::render_index_md(&index),
                Err(_) => return internal(id),
            }
        }
        ResourceRef::Page { vault, entity } => match entities::load_entity_page(db, &state.control, &user.id, &entity).await {
            Ok(Some(page)) if page.vault == vault => pages::render_entity_md(&page),
            Ok(_) => return not_found(id),
            Err(e) if e.status.is_client_error() => return not_found(id),
            Err(_) => return internal(id),
        },
    };
    super::mcp::result_response(id, json!({ "contents": [{ "uri": uri, "mimeType": MIME, "text": text }] }))
}

/// `resources/read` for a `skill://cupel/` URI: the caller's memory skill, or a skill an owner of a readable
/// space saved while that space allows it. Anything else (the setting is off, a member saved it, the name is
/// invalid, no such skill, an unreadable space) is the one [`not_found`].
async fn read_skill(state: &AppState, user: &User, id: Value, uri: &str) -> Value {
    let Some(target) = skill_pages::parse_skill_uri(uri) else { return not_found(id) };
    let text = match target {
        SkillRef::Memory => {
            let Some(skill) = super::mcp::user_skill(state, user).await else { return internal(id) };
            skill_pages::render_skill_md(skill_pages::MEMORY_SKILL_NAME, super::mcp::SKILL_DESCRIPTION, crate::docs::skill_body(&skill))
        }
        SkillRef::Saved { vault, name } => {
            let Ok(org) = state.org(&user.org).await else { return internal(id) };
            match crate::authz::authorize(&org.db, &user.id, Action::ReadMemories, &vault).await {
                Ok(_) => {}
                Err(e) if matches!(e.code, ErrorCode::VaultForbidden | ErrorCode::AuthScope | ErrorCode::VaultNotFound) => return not_found(id),
                Err(_) => return internal(id),
            }
            match skill_pages::exposed_skill(&org.db, &vault, &name).await {
                Ok(Some(skill)) => skill_pages::render_skill_md(&skill.name, &skill.description, &skill.body),
                Ok(None) => return not_found(id),
                Err(e) if e.status.is_client_error() => return not_found(id),
                Err(_) => return internal(id),
            }
        }
    };
    super::mcp::result_response(id, json!({ "contents": [{ "uri": uri, "mimeType": MIME, "text": text }] }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pages_parameter_is_one_to_five_thousand() {
        assert_eq!(parse_pages(None).unwrap(), None);
        assert_eq!(parse_pages(Some("")).unwrap(), None);
        assert_eq!(parse_pages(Some("a=1&b=2")).unwrap(), None);
        assert_eq!(parse_pages(Some("pages=3")).unwrap(), Some(3));
        assert_eq!(parse_pages(Some("x=1&pages=5000")).unwrap(), Some(5000));
        for bad in ["pages=0", "pages=5001", "pages=", "pages=-1", "pages=abc", "pages=1.5", "pages=%31"] {
            let e = parse_pages(Some(bad)).unwrap_err();
            assert_eq!(e.status, axum::http::StatusCode::BAD_REQUEST, "{bad}");
        }
    }

    #[test]
    fn cursors_round_trip_and_refuse_tampering() {
        let vault = RecordId::from_table_key("vault", "v1");
        let place = Place { space: 0, indexed: true, after: Some(After { t: 6, k: "db".into(), n: "Orders".into() }), listed: 7, skills: None };
        let raw = encode_cursor(Some(9), &vault, &place);
        let c = decode_cursor(&raw).unwrap();
        assert_eq!((c.p, c.v.as_str(), c.s.as_str(), c.t, c.k.as_str(), c.n.as_str(), c.c), (9, "vault:v1", "page", 6, "db", "Orders", 7));
        for bad in ["", "v1.", "v1.!!!", "v2.e30", "nope", &format!("{raw}x"), &format!("v1.{}", "A".repeat(4000)), &raw.replace("v1.", "v0.")] {
            assert!(decode_cursor(bad).is_none(), "{bad}");
        }
        let forged = |json: &str| format!("v1.{}", base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(json));
        assert!(decode_cursor(&forged(r#"{"p":0,"v":"vault:v1","s":"start"}"#)).is_some());
        assert!(decode_cursor(&forged(r#"{"p":0,"v":"vault:v1","s":"elsewhere"}"#)).is_none());
        assert!(decode_cursor(&forged(r#"{"p":0,"v":"vault:v1","s":"page","t":99}"#)).is_none());
        assert!(decode_cursor(&forged(r#"{"p":99999,"v":"vault:v1","s":"start"}"#)).is_none());
    }

    #[test]
    fn the_template_is_the_page_uri_template() {
        let t = &templates()["resourceTemplates"];
        assert_eq!(t.as_array().unwrap().len(), 1);
        assert_eq!(t[0]["uriTemplate"], "cupel://vaults/{vault_key}/entities/{table}/{key}.md");
        assert_eq!(t[0]["name"], "entity-page");
        assert_eq!(t[0]["mimeType"], "text/markdown");
    }
}
