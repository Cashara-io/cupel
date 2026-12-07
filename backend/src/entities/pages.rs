//! Markdown pages of the memory: one page per entity and one index per space (issue #268).
//!
//! Everything here is pure or a read: no model call, nothing stored. The pieces are reused by the
//! MCP resources (`routers/mcp_resources.rs`) and, in later issues, by skills as resources and the
//! markdown export:
//!
//! - URIs: [`page_uri`], [`index_uri`], [`parse_resource_uri`] ([`encode_segment`] and
//!   [`decode_segment`] under them).
//! - Loading: [`super::service::load_entity_page`] (one entity), [`catalogue_page`] (the space's
//!   entities in catalogue order, one keyset page at a time) and [`load_index`].
//! - Rendering: [`render_entity_md`] and [`render_index_md`], with [`escape_md`] for any
//!   user-controlled text a caller puts into markdown itself.

use std::collections::HashMap;

use serde::Deserialize;
use surrealdb::types::{RecordId, SurrealValue};

use super::service::{no_custom_table, EntityPage, PageMemory, CUSTOM_TABLE, ENTITY_TABLES};
use crate::error::AppResult;
use crate::pool::OrgDb;
use crate::rid::RecordIdExt;
use crate::store::entities as q;
use crate::store::entities::CatalogueFrom;

/// Scheme and authority of every page URI.
pub const URI_PREFIX: &str = "cupel://vaults/";
/// Facts an entity page lists under "History".
pub const HISTORY_LIMIT: usize = 200;
/// Entities an index lists.
pub const INDEX_LIMIT: usize = 2000;
/// Characters of a description.
pub const DESCRIPTION_CHARS: usize = 120;
/// What an index (and a resource entry) says of an entity whose observation is stale.
pub const STALE_DESCRIPTION: &str = "Summary out of date";

// ---------------------------------------------------------------------------------------------
// URIs
// ---------------------------------------------------------------------------------------------

fn unreserved(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~')
}

/// One path segment, percent-encoded (RFC 3986: everything but the unreserved characters).
pub fn encode_segment(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for &b in s.as_bytes() {
        if unreserved(b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// A segment as [`encode_segment`] wrote it, decoded exactly once. `None` for a character outside the
/// unreserved set that is not an escape, a bad escape, bytes that are not UTF-8, an empty result, a
/// result containing `/`, or `.` or `..`.
pub fn decode_segment(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' => {
                let hex = bytes.get(i + 1..i + 3)?;
                let hex = std::str::from_utf8(hex).ok()?;
                out.push(u8::from_str_radix(hex, 16).ok().filter(|_| hex.bytes().all(|h| h.is_ascii_hexdigit()))?);
                i += 3;
            }
            b if unreserved(b) => {
                out.push(b);
                i += 1;
            }
            _ => return None,
        }
    }
    let decoded = String::from_utf8(out).ok()?;
    (!decoded.is_empty() && !decoded.contains('/') && decoded != "." && decoded != "..").then_some(decoded)
}

/// `cupel://vaults/{vault_key}/index.md`.
pub fn index_uri(vault: &RecordId) -> String {
    format!("{URI_PREFIX}{}/index.md", encode_segment(&key_of(vault)))
}

/// `cupel://vaults/{vault_key}/entities/{table}/{key}.md`, or `None` for an id that is not an entity of
/// a string key.
pub fn page_uri(vault: &RecordId, entity: &RecordId) -> Option<String> {
    Some(format!("{URI_PREFIX}{}/{}", encode_segment(&key_of(vault)), entry_path(entity)?))
}

/// `entities/{table}/{key}.md`: where an entity's page lives under its space, in a URI or in the
/// markdown export. `None` for an id that is not an entity of a string key, and for a key
/// [`decode_segment`] would refuse (`/`, `.`, `..`): such an entity has no readable page and no file.
pub fn entry_path(entity: &RecordId) -> Option<String> {
    let table = ENTITY_TABLES.iter().find(|t| **t == entity.table())?;
    let key = crate::rid::key_string(entity.key())?;
    decode_segment(&encode_segment(&key))?;
    Some(format!("entities/{table}/{}.md", encode_segment(&key)))
}

fn key_of(id: &RecordId) -> String {
    crate::rid::key_string(id.key()).unwrap_or_else(|| id.to_string())
}

/// What a `cupel://` URI names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResourceRef {
    /// A space's index.
    Index { vault: RecordId },
    /// One entity's page, in the space `vault` (which the entity's own vault must equal).
    Page { vault: RecordId, entity: RecordId },
}

/// The resource a URI names, or `None` if it is not one of the two shapes (anything else, a bad
/// escape, a key with `/`, `.` or `..` in it, a table that is not an entity table).
pub fn parse_resource_uri(uri: &str) -> Option<ResourceRef> {
    if uri.len() > 2048 {
        return None;
    }
    let rest = uri.strip_prefix(URI_PREFIX)?;
    let parts: Vec<&str> = rest.split('/').collect();
    let vault = RecordId::from_table_key("vault", decode_segment(parts.first()?)?);
    match parts.as_slice() {
        [_, "index.md"] => Some(ResourceRef::Index { vault }),
        [_, "entities", table, file] => {
            let table = ENTITY_TABLES.iter().find(|t| *t == table)?;
            let key = decode_segment(file.strip_suffix(".md")?)?;
            Some(ResourceRef::Page { vault, entity: RecordId::from_table_key(table, key) })
        }
        _ => None,
    }
}

// ---------------------------------------------------------------------------------------------
// Escaping
// ---------------------------------------------------------------------------------------------

fn line_break(c: char) -> bool {
    matches!(c, '\n' | '\r' | '\u{b}' | '\u{c}' | '\u{85}' | '\u{2028}' | '\u{2029}')
}

/// User-controlled visible text for markdown: backslash, backtick, `*`, `_`, `[`, `]`, `<` and `>` are
/// backslash-escaped (CommonMark), and a line break becomes a space. Nothing else changes, so `AT&T`
/// stays greppable.
pub fn escape_md(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\\' | '`' | '*' | '_' | '[' | ']' | '<' | '>' => {
                out.push('\\');
                out.push(c);
            }
            c if line_break(c) => out.push(' '),
            c => out.push(c),
        }
    }
    out
}

/// A paragraph of user text that must stay a paragraph: [`escape_md`], and a leading character that
/// would start a heading, a list, a rule or a code fence is escaped as well.
fn escape_paragraph(s: &str) -> String {
    let escaped = escape_md(s.trim());
    let digits = escaped.chars().take_while(char::is_ascii_digit).count();
    let numbered = digits > 0 && matches!(escaped[digits..].chars().next(), Some('.' | ')'));
    if numbered {
        format!("{}\\{}", &escaped[..digits], &escaped[digits..])
    } else if escaped.starts_with(['#', '-', '+', '=', '~']) {
        format!("\\{escaped}")
    } else {
        escaped
    }
}

/// A JSON string with the line separators JSON allows raw but YAML folds written as escapes: a valid
/// double-quoted YAML scalar that cannot close or extend the frontmatter block.
pub(crate) fn yaml_string(s: &str) -> String {
    let json = serde_json::to_string(s).unwrap_or_else(|_| "\"\"".into());
    json.replace('\u{85}', "\\u0085").replace('\u{2028}', "\\u2028").replace('\u{2029}', "\\u2029")
}

fn yaml_list(items: &[String]) -> String {
    format!("[{}]", items.iter().map(|s| yaml_string(s)).collect::<Vec<_>>().join(", "))
}

fn first_chars(s: &str, n: usize) -> String {
    s.chars().map(|c| if line_break(c) { ' ' } else { c }).take(n).collect::<String>().trim().to_string()
}

/// What an index and a resource entry say of an entity: the first 120 characters of its observation
/// when that is current, [`STALE_DESCRIPTION`] when it is stale, else the first 120 characters of its
/// summary, else nothing.
pub fn describe(observation: Option<&Observation>, summary: &str) -> String {
    match observation {
        Some(o) if o.status.as_deref() == Some("stale") => STALE_DESCRIPTION.into(),
        Some(o) if !o.text.trim().is_empty() => first_chars(&o.text, DESCRIPTION_CHARS),
        _ => first_chars(summary, DESCRIPTION_CHARS),
    }
}

// ---------------------------------------------------------------------------------------------
// The entity page
// ---------------------------------------------------------------------------------------------

/// An entity's consolidated observation.
#[derive(Debug, Clone, Deserialize, SurrealValue)]
pub struct Observation {
    #[serde(default)]
    #[surreal(default)]
    pub text: String,
    #[serde(default)]
    #[surreal(default)]
    pub status: Option<String>,
}

fn fact_line(m: &PageMemory) -> String {
    let mut meta = vec![format!("memory {}", escape_md(&m.memory.id))];
    if let Some(source) = &m.memory.source {
        meta.push(format!("source {}", escape_md(source)));
    }
    if let Some(at) = &m.occurred_at {
        meta.push(format!("happened {at}"));
    }
    format!("- {}: {} ({})", m.told_at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true), escape_md(&m.memory.text), meta.join(", "))
}

/// A property name as written: a plain identifier (`ledger_code`) stays as it is so it can be grepped;
/// anything else is escaped like other user text.
fn property_name(name: &str) -> String {
    let plain = !name.is_empty()
        && !name.starts_with('_')
        && !name.ends_with('_')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'));
    if plain { name.to_string() } else { escape_md(name) }
}

fn value_text(v: &serde_json::Value) -> String {
    match v {
        serde_json::Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// The markdown page of one entity: frontmatter, the observation, current facts, superseded history,
/// links to related entities and properties. Pure; the order is fixed by the data.
pub fn render_entity_md(page: &EntityPage) -> String {
    render_entity_md_with(page, &|id| page_uri(&page.vault, id))
}

/// [`render_entity_md`] with the target of each link to another entity chosen by `link` (its id to a
/// path or URI, `None` for plain text): the export writes relative file paths.
pub fn render_entity_md_with(page: &EntityPage, link: &dyn Fn(&RecordId) -> Option<String>) -> String {
    let d = &page.detail;
    let mut out = String::new();
    out.push_str("---\n");
    out.push_str(&format!("id: {}\n", yaml_string(&d.id)));
    out.push_str(&format!("kind: {}\n", yaml_string(&d.kind)));
    out.push_str(&format!("vault: {}\n", yaml_string(&page.vault.to_string())));
    out.push_str(&format!("aliases: {}\n", yaml_list(&d.aliases)));
    out.push_str(&format!("entity_updated_at: {}\n", yaml_string(page.updated_at.as_deref().unwrap_or_default())));
    out.push_str("---\n\n");
    out.push_str(&format!("# {}\n\n", escape_md(&d.name)));

    let observation = page
        .memory
        .iter()
        .filter(|m| m.memory.mem_type == "observation")
        .max_by_key(|m| (m.told_at, m.memory.id.clone()));
    match observation {
        Some(o) => {
            if o.memory.status.as_deref() == Some("stale") {
                out.push_str("This summary is out of date.\n\n");
            }
            out.push_str(&escape_paragraph(&o.memory.text));
            out.push_str("\n\n");
        }
        None if !d.summary.trim().is_empty() => {
            out.push_str(&escape_paragraph(&d.summary));
            out.push_str("\n\n");
        }
        None => {}
    }

    let ordered = |superseded: bool| {
        let mut facts: Vec<&PageMemory> = page
            .memory
            .iter()
            .filter(|m| matches!(m.memory.mem_type.as_str(), "world" | "experience") && (m.memory.status.as_deref() == Some("superseded")) == superseded)
            .collect();
        facts.sort_by(|a, b| b.told_at.cmp(&a.told_at).then_with(|| a.memory.id.cmp(&b.memory.id)));
        facts
    };
    let current = ordered(false);
    if !current.is_empty() {
        out.push_str("## Facts\n\n");
        for m in current {
            out.push_str(&fact_line(m));
            out.push('\n');
        }
        out.push('\n');
    }
    let history = ordered(true);
    if !history.is_empty() {
        out.push_str("## History\n\n");
        for m in history.into_iter().take(HISTORY_LIMIT) {
            out.push_str(&fact_line(m));
            out.push('\n');
        }
        out.push('\n');
    }

    let mut links: Vec<(String, String, String, String)> = d
        .relations
        .iter()
        .map(|r| {
            let incoming = r.direction.as_deref() == Some("in");
            let other = if incoming { &r.in_ } else { &r.out_ };
            let target = match page.related.get(other) {
                Some(rel) => match link(&rel.id) {
                    Some(uri) => format!("[{}]({uri})", escape_md(&rel.name)),
                    None => escape_md(&rel.name),
                },
                None => escape_md(other),
            };
            (r.label.clone(), if incoming { "incoming" } else { "outgoing" }.to_string(), target, r.id.clone())
        })
        .collect();
    links.sort();
    if !links.is_empty() {
        out.push_str("## Links\n\n");
        for (label, direction, target, _) in links {
            out.push_str(&format!("- {}, {direction}: {target}\n", escape_md(&label)));
        }
        out.push('\n');
    }

    if !d.properties.is_empty() {
        out.push_str("## Properties\n\n");
        for p in &d.properties {
            let unit = p.unit.as_deref().filter(|u| !u.is_empty()).map(|u| format!(" {u}")).unwrap_or_default();
            out.push_str(&format!("- {}: {}\n", property_name(&p.property), escape_md(&format!("{}{unit}", value_text(&p.value)))));
        }
        out.push('\n');
    }
    out.truncate(out.trim_end().len());
    out.push('\n');
    out
}

// ---------------------------------------------------------------------------------------------
// The catalogue and the index
// ---------------------------------------------------------------------------------------------

/// One entity of a space's catalogue.
#[derive(Debug, Clone)]
pub struct CatalogueEntry {
    /// Position of its table in [`ENTITY_TABLES`].
    pub table_idx: usize,
    pub id: RecordId,
    pub kind: String,
    pub name: String,
    /// [`describe`]d.
    pub description: String,
}

impl CatalogueEntry {
    /// Where a page after this entry starts.
    pub fn position(&self) -> After {
        After { t: self.table_idx, k: if self.id.table() == CUSTOM_TABLE { self.kind.clone() } else { String::new() }, n: self.name.clone() }
    }
}

/// A position in a space's catalogue: the last entity seen. Catalogue order is [`ENTITY_TABLES`]
/// order, then `name` (in the custom table, `kind` then `name`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct After {
    /// Table index.
    pub t: usize,
    /// Kind (custom table only).
    pub k: String,
    pub n: String,
}

#[derive(Debug, Deserialize, SurrealValue)]
struct CatalogueRow {
    id: RecordId,
    #[serde(default)]
    #[surreal(default)]
    name: String,
    #[serde(default)]
    #[surreal(default)]
    kind: Option<String>,
    #[serde(default)]
    #[surreal(default)]
    summary: String,
}

/// Up to `limit` of `vault`'s entities after `after` (the first, with `None`), in catalogue order, with
/// their descriptions. One keyset query per table touched and one observation query per 500 entities.
/// Entities whose id has no string key are left out (they have no page URI).
pub async fn catalogue_page(db: &OrgDb, vault: &RecordId, after: Option<&After>, limit: usize) -> AppResult<Vec<CatalogueEntry>> {
    Ok(catalogue_scan(db, vault, after, limit).await?.entries)
}

/// One keyset step through a space's catalogue (see [`catalogue_scan`]).
pub struct CatalogueScan {
    /// The entities found that have a page, in catalogue order.
    pub entries: Vec<CatalogueEntry>,
    /// Rows the query returned, those without a page included: `limit` means there may be more.
    pub seen: usize,
    /// Where the next step starts: the last row the query returned, whether or not it has a page.
    pub next: Option<After>,
    /// Rows returned that have no page (no string key, or a key that is not safe in a path).
    pub unrenderable: usize,
}

/// [`catalogue_page`] that also says where it stopped, so a walk over the whole space is not cut short
/// by an entity that has no page. Walk with `after = scan.next` while `scan.seen == limit`.
pub async fn catalogue_scan(db: &OrgDb, vault: &RecordId, after: Option<&After>, limit: usize) -> AppResult<CatalogueScan> {
    let mut rows: Vec<(usize, CatalogueRow)> = Vec::new();
    for (idx, table) in ENTITY_TABLES.iter().enumerate().skip(after.map_or(0, |a| a.t.min(ENTITY_TABLES.len()))) {
        let need = limit.saturating_sub(rows.len());
        if need == 0 {
            break;
        }
        let here = after.filter(|a| a.t == idx);
        let mut steps: Vec<(CatalogueFrom, &str, &str)> = Vec::new();
        match here {
            None => steps.push((CatalogueFrom::Start, "", "")),
            Some(a) if *table == CUSTOM_TABLE => {
                steps.push((CatalogueFrom::AfterName, &a.k, &a.n));
                steps.push((CatalogueFrom::AfterKind, &a.k, ""));
            }
            Some(a) => steps.push((CatalogueFrom::AfterName, "", &a.n)),
        }
        let mut got = 0;
        for (from, kind, name) in steps {
            let need = need - got;
            if need == 0 {
                break;
            }
            let res = q::catalogue(db, table, from)
                .bind(("vault", vault.clone()))
                .bind(("limit", i64::try_from(need).unwrap_or(i64::MAX)))
                .bind(("kind", kind.to_string()))
                .bind(("name", name.to_string()))
                .await;
            let page: Vec<CatalogueRow> = match res {
                Err(e) if no_custom_table(&e) => Vec::new(),
                res => res?.take(0)?,
            };
            got += page.len();
            rows.extend(page.into_iter().map(|r| (idx, r)));
        }
    }
    let seen = rows.len();
    let next = rows.last().map(|(idx, r)| After { t: *idx, k: if r.id.table() == CUSTOM_TABLE { r.kind.clone().unwrap_or_default() } else { String::new() }, n: r.name.clone() });
    rows.retain(|(_, r)| page_uri(vault, &r.id).is_some());
    let unrenderable = seen - rows.len();

    let mut observations: HashMap<String, Observation> = HashMap::new();
    for chunk in rows.chunks(500) {
        let ids: Vec<RecordId> = chunk.iter().map(|(_, r)| r.id.clone()).collect();
        #[derive(Deserialize, SurrealValue)]
        struct Row {
            subject: RecordId,
            #[serde(default)]
            #[surreal(default)]
            text: String,
            #[serde(default)]
            #[surreal(default)]
            status: Option<String>,
            #[serde(default)]
            #[surreal(default)]
            updated_at: Option<surrealdb::types::Datetime>,
            #[serde(default)]
            #[surreal(default)]
            created_at: Option<surrealdb::types::Datetime>,
        }
        let found: Vec<Row> = q::OBSERVATIONS_OF.on(db).bind(("ids", ids)).await?.take(0)?;
        // a legacy entity can hold more than one observation: the most recently written one speaks
        let mut newest: HashMap<String, Option<chrono::DateTime<chrono::Utc>>> = HashMap::new();
        for r in found {
            let at = r.updated_at.or(r.created_at).map(|d| d.into_inner());
            let key = r.subject.to_string();
            if newest.get(&key).is_none_or(|seen| at > *seen) {
                newest.insert(key.clone(), at);
                observations.insert(key, Observation { text: r.text, status: r.status });
            }
        }
    }
    let entries = rows
        .into_iter()
        .map(|(table_idx, r)| {
            let description = describe(observations.get(&r.id.to_string()), &r.summary);
            let kind = r.kind.unwrap_or_else(|| r.id.table().to_string());
            CatalogueEntry { table_idx, id: r.id, kind, name: r.name, description }
        })
        .collect();
    Ok(CatalogueScan { entries, seen, next, unrenderable })
}

/// How many entities `vault` has across every entity table.
pub async fn count_entities(db: &OrgDb, vault: &RecordId) -> AppResult<usize> {
    let mut total = 0usize;
    for table in ENTITY_TABLES {
        let res = q::count_in_vault(db, table).bind(("vault", vault.clone())).await;
        #[derive(Deserialize, SurrealValue)]
        struct Count {
            n: i64,
        }
        let counted: Vec<Count> = match res {
            Err(e) if no_custom_table(&e) => Vec::new(),
            res => res?.take(0)?,
        };
        total += counted.first().map_or(0, |c| usize::try_from(c.n).unwrap_or(0));
    }
    Ok(total)
}

/// A space's index: its first [`INDEX_LIMIT`] entities in catalogue order and its entity total.
pub struct IndexPage {
    pub vault: RecordId,
    pub space_name: String,
    pub entries: Vec<CatalogueEntry>,
    pub total: usize,
}

pub async fn load_index(db: &OrgDb, vault: &RecordId, space_name: &str) -> AppResult<IndexPage> {
    let entries = catalogue_page(db, vault, None, INDEX_LIMIT).await?;
    let total = if entries.len() < INDEX_LIMIT { entries.len() } else { count_entities(db, vault).await?.max(entries.len()) };
    Ok(IndexPage { vault: vault.clone(), space_name: space_name.to_string(), entries, total })
}

/// The lines of an index for `entries` (in catalogue order): a heading when the kind changes from
/// `kind` (the kind of the line before, updated here), then one bullet each linking to `link(entry)`
/// (an entry with no link is left out). Called once for a whole index or once per chunk of a long one.
pub fn index_lines(entries: &[CatalogueEntry], kind: &mut Option<String>, link: &dyn Fn(&CatalogueEntry) -> Option<String>) -> String {
    let mut out = String::new();
    for e in entries {
        let Some(target) = link(e) else { continue };
        if kind.as_deref() != Some(e.kind.as_str()) {
            out.push_str(&format!("\n## {}\n\n", escape_md(&e.kind)));
            *kind = Some(e.kind.clone());
        }
        let description = if e.description.is_empty() { String::new() } else { format!(": {}", escape_md(&e.description)) };
        out.push_str(&format!("- [{}]({target}){description}\n", escape_md(&e.name)));
    }
    out
}

/// The markdown index of a space: its entities grouped by kind, each with a description and the URI of
/// its page, then the total (and a note when more exist than are listed).
pub fn render_index_md(index: &IndexPage) -> String {
    let space = escape_md(&index.space_name);
    let mut out = format!("# {space}: index\n\nPeople and topics in {space}. Read a page by its URI.\n");
    let mut kind = None;
    out.push_str(&index_lines(&index.entries, &mut kind, &|e| page_uri(&index.vault, &e.id)));
    out.push('\n');
    let word = if index.total == 1 { "entity" } else { "entities" };
    if index.total > index.entries.len() {
        out.push_str(&format!(
            "{} {word} in this space. The first {} are listed here; the other {} can be read by their page URIs.\n",
            index.total,
            index.entries.len(),
            index.total - index.entries.len()
        ));
    } else {
        out.push_str(&format!("{} {word} in this space.\n", index.total));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn segments_round_trip_and_refuse_traversal() {
        for s in ["abc", "a b/c", "AT&T", "é", "100%", "a.md", "~x-y_z"] {
            assert_eq!(decode_segment(&encode_segment(s)).as_deref(), if s.contains('/') { None } else { Some(s) }, "{s}");
        }
        assert_eq!(encode_segment("a/b"), "a%2Fb");
        for bad in ["", ".", "..", "a%2Fb", "%2e%2e/x", "a b", "%zz", "%4", "%C3", "a?b", "a#b", "%2E%2E%2F", "%2E", "%2e%2E"] {
            assert_eq!(decode_segment(bad), None, "{bad:?}");
        }
        // decoded once: %252F is the three characters %2F, not a slash
        assert_eq!(decode_segment("a%252Fb").as_deref(), Some("a%2Fb"));
        assert_eq!(decode_segment("%41").as_deref(), Some("A"));
    }

    #[test]
    fn uris_parse_to_the_resource_they_name() {
        let vault = RecordId::from_table_key("vault", "v 1");
        let entity = RecordId::from_table_key("person", "p 1?");
        let uri = page_uri(&vault, &entity).unwrap();
        assert_eq!(uri, "cupel://vaults/v%201/entities/person/p%201%3F.md");
        assert_eq!(parse_resource_uri(&uri), Some(ResourceRef::Page { vault: vault.clone(), entity }));
        // a key with a slash or a dot name has no page
        for key in ["a/b", ".", ".."] {
            assert_eq!(page_uri(&vault, &RecordId::from_table_key("person", key)), None, "{key}");
        }
        assert_eq!(parse_resource_uri(&index_uri(&vault)), Some(ResourceRef::Index { vault }));
        for bad in [
            "cupel://vaults/v/entities/person/../x.md",
            "cupel://vaults/v/entities/person/%2E%2E.md",
            "cupel://vaults/v/entities/person/a%2Fb.md",
            "cupel://vaults/v/entities/memory/a.md",
            "cupel://vaults/v/entities/person/a",
            "cupel://vaults/v/entities/person/a.md/",
            "cupel://vaults/v/entities/person/.md",
            "cupel://vaults/v/entities/person/a.md?x=1",
            "cupel://vaults//index.md",
            "cupel://vaults/v/index.md/x",
            "cupel://vaults/v",
            "cupel://other/v/index.md",
            "eunomia://skill",
        ] {
            assert_eq!(parse_resource_uri(bad), None, "{bad}");
        }
    }

    #[test]
    fn escaping_neutralises_markup_and_keeps_the_rest() {
        assert_eq!(escape_md("AT&T *x* _y_ `z` [a](b) <i>\\"), "AT&T \\*x\\* \\_y\\_ \\`z\\` \\[a\\](b) \\<i\\>\\\\");
        assert_eq!(escape_md("one\ntwo\r\nthree\u{2028}four"), "one two  three four");
        assert_eq!(escape_paragraph("---\nx"), "\\--- x");
        assert_eq!(escape_paragraph("# h"), "\\# h");
        assert_eq!(escape_paragraph("12. x"), "12\\. x");
        assert_eq!(escape_paragraph("plain"), "plain");
        assert_eq!(yaml_string("a\"b\n\u{2028}"), "\"a\\\"b\\n\\u2028\"");
    }

    #[test]
    fn descriptions_prefer_a_current_observation() {
        let obs = |text: &str, status: Option<&str>| Observation { text: text.into(), status: status.map(str::to_string) };
        assert_eq!(describe(Some(&obs("Line one\nline two", None)), "sum"), "Line one line two");
        assert_eq!(describe(Some(&obs("x", Some("stale"))), "sum"), STALE_DESCRIPTION);
        assert_eq!(describe(None, "sum"), "sum");
        assert_eq!(describe(None, ""), "");
        assert_eq!(describe(Some(&obs(&"é".repeat(300), Some("fresh"))), "").chars().count(), 120);
    }

    #[test]
    fn catalogue_sql_is_keyset_on_the_index_columns() {
        let sql = q::catalogue_sql("person", CatalogueFrom::AfterName);
        assert_eq!(sql, "SELECT id, name, summary FROM person WHERE vault = $vault AND name > $name ORDER BY name LIMIT $limit");
        assert!(q::catalogue_sql("entity", CatalogueFrom::Start).ends_with("ORDER BY kind, name LIMIT $limit"));
        assert!(q::catalogue_sql("entity", CatalogueFrom::AfterKind).contains("kind > $kind"));
        assert!(q::catalogue_sql("entity", CatalogueFrom::AfterName).contains("kind = $kind AND name > $name"));
    }
}
