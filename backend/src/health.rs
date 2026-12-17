//! The space health report: what in a space needs attention (issue #271; Karpathy's llm-wiki note calls
//! this pass "lint"). Links are what impact and what-if answers follow, so an entity with no links
//! quietly makes those answers wrong.
//!
//! Computed in the background by the `space_health` job (see [`due`] for what queues it and [`run`] for
//! what it does), stored in the `space_health` table (tenant 0047), one row per space, and read back by
//! `GET /api/vaults/{vault}/health` and the read-only `vault_health` tool ([`read`]). Neither the route
//! nor the tool ever runs a scan. The report only reports: nothing is fixed.
//!
//! **Checks**, all deterministic, no model call. A *fact* is a memory of type `world` or `experience`
//! whose status is not `superseded` (an observation is never a fact); a *link* is a `relates_to` edge
//! with the entity at either end and the other end in the same space; a *property* is a value of an
//! approved property.
//! - Thin: exactly one fact, no links, no properties.
//! - No links: no link, and not Thin.
//! - Stuck summary: an observation that is `stale` while the entity's newest fact is more than 24 hours
//!   old, or 5 or more facts and no observation. Skipped, with a note, when no active member of the space
//!   has a chat model (nothing then builds summaries).
//! - Structural: `vault_check`'s four categories as four named sub-results (record ids, not entity ids).
//! - Missing link (#272): a fact whose text names another entity its subject is not linked to.
//! - Likely duplicate (#272): two entities of one kind that read as the same thing by name or alias.
//!   Both text checks are in [`pairs`]; they consider only `person`, `organisation`, `location` and
//!   custom kinds. The job holds ids, names, aliases and at most 10,000 pairs per check; never whole rows
//!   or all the facts.
//!
//! **Adding a check**: compute it in [`Tally::page`] (one more batched query per page
//! if it needs one), store its result as a new `Option` field of [`StoredChecks`] (the `checks` column is
//! a free-form object, so no migration), mirror it in [`HealthReport`], and add its row to
//! `SpaceDetail.tsx`. [`due`] re-checks a space when one of its two counters moves, so a check that
//! reads other state must also move one of them (or run on its own job).

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, TimeDelta, Utc};
use serde::Serialize;
use surrealdb::types::{Datetime, RecordId, SurrealValue};

use crate::authz::{self, Action};
use crate::embeddings::service as embeddings;
use crate::entities::merge_alias;
use crate::entities::service::ENTITY_TABLES;
use crate::error::AppResult;
use crate::integrity;
use crate::pool::OrgDb;
use crate::rid::RecordIdExt;
use crate::state::OrgState;
use crate::store;

pub mod pairs;
use pairs::{Directory, Entry, Matcher, MissingLinkScan};

/// The tenant schema this report needs. An org below it has no table to read or write: the report is "pending".
pub const SCHEMA_VERSION: i64 = 47;
/// Entities read per page of the walk.
pub const PAGE: usize = 500;
/// Entity ids kept per check (`total` still counts them all).
pub const EXAMPLES: usize = 200;
/// A stale summary is "stuck" once the entity's newest fact is older than this.
pub const STUCK_AFTER: TimeDelta = TimeDelta::hours(24);
/// Facts that call for a summary.
pub const STUCK_FACTS: usize = 5;
/// A space is re-checked at most once per this many seconds (the job key's window).
pub const WINDOW_SECS: u64 = 6 * 3600;
/// What the Stuck summary row says when it was skipped.
pub const NO_CHAT_NOTE: &str = "Summaries are not being built: no chat model";

// ---- what is stored ----------------------------------------------------------------------------

/// One entity check: how many entities, and the first [`EXAMPLES`] of them in catalogue order.
#[derive(Debug, Clone, Default, PartialEq, SurrealValue)]
pub struct StoredCheck {
    pub total: i64,
    pub examples: Vec<RecordId>,
    #[surreal(default)]
    pub note: Option<String>,
}

/// One structural category: how many records (at most [`integrity::LIMIT`]), whether the list reached it, their ids.
#[derive(Debug, Clone, Default, PartialEq, SurrealValue)]
pub struct StoredRecords {
    pub count: i64,
    pub capped: bool,
    pub ids: Vec<String>,
}

/// The change-log counter, the fourth structural category: one line, no ids.
#[derive(Debug, Clone, Default, PartialEq, SurrealValue)]
pub struct StoredChangeLog {
    pub count: i64,
    pub behind: bool,
    pub top: i64,
    pub counter: i64,
}

#[derive(Debug, Clone, Default, PartialEq, SurrealValue)]
pub struct StoredStructural {
    pub dangling_memories: StoredRecords,
    pub misfiled_memories: StoredRecords,
    pub dangling_relations: StoredRecords,
    pub change_log: StoredChangeLog,
}

/// A fact that names an entity its subject is not linked to: ids only.
#[derive(Debug, Clone, PartialEq, SurrealValue)]
pub struct StoredMissing {
    pub from: RecordId,
    pub to: RecordId,
    pub fact: RecordId,
}

/// The missing-link check: how many pairs (at most 10,000), whether it stopped there, the names left out as
/// common words, and the first [`EXAMPLES`] in catalogue order of the fact's subject.
#[derive(Debug, Clone, Default, PartialEq, SurrealValue)]
pub struct StoredMissingLinks {
    pub total: i64,
    pub capped: bool,
    pub skipped_names: i64,
    pub examples: Vec<StoredMissing>,
}

/// Two entities that are probably the same thing, `left` having the smaller id.
#[derive(Debug, Clone, PartialEq, SurrealValue)]
pub struct StoredDuplicate {
    pub left: RecordId,
    pub right: RecordId,
}

#[derive(Debug, Clone, Default, PartialEq, SurrealValue)]
pub struct StoredDuplicates {
    pub total: i64,
    pub capped: bool,
    pub examples: Vec<StoredDuplicate>,
}

/// Every check's result: the `checks` column of the `space_health` row. The two text checks are optional
/// so a row written before they existed still reads.
#[derive(Debug, Clone, Default, PartialEq, SurrealValue)]
pub struct StoredChecks {
    pub thin: StoredCheck,
    pub no_links: StoredCheck,
    pub stuck_summary: StoredCheck,
    pub structural: StoredStructural,
    #[surreal(default)]
    pub missing_link: Option<StoredMissingLinks>,
    #[surreal(default)]
    pub likely_duplicate: Option<StoredDuplicates>,
}

#[derive(Debug, Clone, SurrealValue)]
struct StoredRow {
    vault: RecordId,
    change_seq: i64,
    ontology_seq: i64,
    computed_at: Datetime,
    checks: StoredChecks,
}

fn report_id(vault: &RecordId) -> RecordId {
    RecordId::from_table_key("space_health", vault.key().clone())
}

// ---- the checks --------------------------------------------------------------------------------

/// What one entity looks like to the checks.
#[derive(Debug, Clone, Default)]
pub struct Signals {
    pub facts: usize,
    /// When the newest fact was last written.
    pub newest_fact: Option<DateTime<Utc>>,
    /// `Some(stale?)` when the entity has an observation.
    pub observation: Option<bool>,
    pub links: usize,
    pub properties: usize,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Flags {
    pub thin: bool,
    pub no_links: bool,
    pub stuck_summary: bool,
}

/// The rules of the three entity checks. `chat`: some active member of the space has a chat model; without
/// one the stuck-summary check is skipped (nothing would rebuild the summary).
pub fn classify(s: &Signals, now: DateTime<Utc>, chat: bool) -> Flags {
    let thin = s.facts == 1 && s.links == 0 && s.properties == 0;
    let stale_and_old = s.observation == Some(true) && s.newest_fact.is_some_and(|t| now - t > STUCK_AFTER);
    let unsummarised = s.facts >= STUCK_FACTS && s.observation.is_none();
    Flags { thin, no_links: s.links == 0 && !thin, stuck_summary: chat && (stale_and_old || unsummarised) }
}

/// A fact: a raw memory that is not superseded.
fn is_fact(kind: &str, status: Option<&str>) -> bool {
    matches!(kind, "world" | "experience") && status != Some("superseded")
}

#[derive(Default)]
struct Counter {
    total: i64,
    examples: Vec<RecordId>,
}

impl Counter {
    fn add(&mut self, id: &RecordId) {
        self.total += 1;
        if self.examples.len() < EXAMPLES {
            self.examples.push(id.clone());
        }
    }
}

/// Counters and example ids only, however big the space.
struct Tally {
    now: DateTime<Utc>,
    chat: bool,
    thin: Counter,
    no_links: Counter,
    stuck: Counter,
    /// The considered entities (catalogue order) and what finds their names in a fact.
    dir: Directory,
    matcher: Matcher,
    missing: MissingLinkScan,
}

#[derive(serde::Deserialize, SurrealValue)]
struct FactRow {
    id: RecordId,
    subject: Option<RecordId>,
    vault: Option<RecordId>,
    #[serde(rename = "type")]
    #[surreal(rename = "type")]
    kind: String,
    #[serde(default)]
    #[surreal(default)]
    status: Option<String>,
    #[serde(default)]
    #[surreal(default)]
    at: Option<Datetime>,
    #[serde(default)]
    #[surreal(default)]
    text: Option<String>,
}

#[derive(serde::Deserialize, SurrealValue)]
struct PropertyRow {
    entity: Option<RecordId>,
    property: Option<RecordId>,
}

#[derive(serde::Deserialize, SurrealValue)]
struct EdgeRow {
    #[serde(rename = "in")]
    #[surreal(rename = "in")]
    from: RecordId,
    out: RecordId,
    #[serde(default)]
    #[surreal(default)]
    iv: Option<RecordId>,
    #[serde(default)]
    #[surreal(default)]
    ov: Option<RecordId>,
}

impl Tally {
    fn new(chat: bool, dir: Directory) -> Self {
        let matcher = Matcher::build(&dir);
        Tally { now: Utc::now(), chat, thin: Counter::default(), no_links: Counter::default(), stuck: Counter::default(), dir, matcher, missing: MissingLinkScan::default() }
    }

    /// One page of entities: one batched query each for facts, properties and relations, counted in memory.
    async fn page(&mut self, db: &OrgDb, vault: &RecordId, ids: &[RecordId], approved: &HashSet<String>) -> AppResult<()> {
        let mut signals: HashMap<String, Signals> = ids.iter().map(|i| (i.to_string(), Signals::default())).collect();

        // the facts whose text may name another entity: (subject's rank, fact, when, text)
        let mut mentioning: Vec<(usize, RecordId, Option<DateTime<Utc>>, String)> = Vec::new();
        let facts: Vec<FactRow> = store::health::FACTS.on(db).bind(("ids", ids.to_vec())).await?.take(0)?;
        for f in facts {
            let (Some(subject), Some(v)) = (f.subject, f.vault) else { continue };
            if &v != vault {
                continue; // filed in another space
            }
            let Some(s) = signals.get_mut(&subject.to_string()) else { continue };
            if f.kind == "observation" {
                s.observation = Some(s.observation.unwrap_or(false) || f.status.as_deref() == Some("stale"));
            } else if is_fact(&f.kind, f.status.as_deref()) {
                s.facts += 1;
                let at = f.at.map(Datetime::into_inner);
                if let Some(at) = at {
                    s.newest_fact = Some(s.newest_fact.map_or(at, |t| t.max(at)));
                }
                if let (Some(rank), Some(text), false) = (self.dir.rank(&subject), f.text, self.matcher.is_empty()) {
                    mentioning.push((rank, f.id, at, text));
                }
            }
        }

        let props: Vec<PropertyRow> = store::health::PROPERTIES.on(db).bind(("ids", ids.to_vec())).bind(("vault", vault.clone())).await?.take(0)?;
        for p in props {
            let (Some(entity), Some(property)) = (p.entity, p.property) else { continue };
            if approved.contains(&property.to_string())
                && let Some(s) = signals.get_mut(&entity.to_string())
            {
                s.properties += 1;
            }
        }

        let edges: Vec<EdgeRow> = store::health::RELATIONS.on(db).bind(("ids", ids.to_vec())).await?.take(1)?;
        let mut linked: HashSet<(usize, usize)> = HashSet::new();
        for e in edges.iter().filter(|e| e.iv.as_ref() == Some(vault) && e.ov.as_ref() == Some(vault)) {
            for end in [&e.from, &e.out] {
                if let Some(s) = signals.get_mut(&end.to_string()) {
                    s.links += 1;
                }
            }
            if let (Some(a), Some(b)) = (self.dir.rank(&e.from), self.dir.rank(&e.out)) {
                linked.insert(pairs::ordered(a, b)); // a link in either direction
            }
        }
        for (subject, fact, at, text) in mentioning {
            for mention in self.matcher.mentions(&text) {
                self.missing.add(subject, &fact, at, mention, &linked);
            }
        }

        for id in ids {
            let flags = classify(&signals[&id.to_string()], self.now, self.chat);
            if flags.thin {
                self.thin.add(id);
            }
            if flags.no_links {
                self.no_links.add(id);
            }
            if flags.stuck_summary {
                self.stuck.add(id);
            }
        }
        Ok(())
    }
}

/// What Thin and No links rest on, for `ids` as they are now: facts, links inside `vault` and values of
/// approved properties (the other signals stay empty). Three batched queries; `dream` re-checks the
/// report's stored examples with it, because the report can be hours old.
pub(crate) async fn signals_now(db: &OrgDb, vault: &RecordId, ids: &[RecordId]) -> AppResult<HashMap<String, Signals>> {
    let mut signals: HashMap<String, Signals> = ids.iter().map(|i| (i.to_string(), Signals::default())).collect();
    if ids.is_empty() {
        return Ok(signals);
    }
    #[derive(serde::Deserialize, SurrealValue)]
    struct Count {
        subject: RecordId,
        n: i64,
    }
    let counts: Vec<Count> = store::dream::FACT_COUNTS.on(db).bind(("ids", ids.to_vec())).await?.take(0)?;
    for c in counts {
        if let Some(s) = signals.get_mut(&c.subject.to_string()) {
            s.facts = c.n.max(0) as usize;
        }
    }
    let approved: HashSet<String> =
        store::health::APPROVED_PROPERTIES.on(db).bind(("vault", vault.clone())).await?.take::<Vec<RecordId>>(0)?.iter().map(|r| r.to_string()).collect();
    let props: Vec<PropertyRow> = store::health::PROPERTIES.on(db).bind(("ids", ids.to_vec())).bind(("vault", vault.clone())).await?.take(0)?;
    for p in props {
        if let (Some(entity), Some(property)) = (p.entity, p.property)
            && approved.contains(&property.to_string())
            && let Some(s) = signals.get_mut(&entity.to_string())
        {
            s.properties += 1;
        }
    }
    let edges: Vec<EdgeRow> = store::health::RELATIONS.on(db).bind(("ids", ids.to_vec())).await?.take(1)?;
    for e in edges.iter().filter(|e| e.iv.as_ref() == Some(vault) && e.ov.as_ref() == Some(vault)) {
        for end in [&e.from, &e.out] {
            if let Some(s) = signals.get_mut(&end.to_string()) {
                s.links += 1;
            }
        }
    }
    Ok(signals)
}

#[derive(serde::Deserialize, SurrealValue)]
struct NameRow {
    id: RecordId,
    name: String,
    #[serde(default)]
    #[surreal(default)]
    aliases: Vec<String>,
}

/// What a walk hands each page to: the directory of considered entities (first pass), or the checks (second).
enum Sink<'a> {
    Directory(&'a mut Directory),
    Checks { tally: &'a mut Tally, approved: &'a HashSet<String> },
}

impl Sink<'_> {
    async fn page(&mut self, db: &OrgDb, vault: &RecordId, kind: &str, rows: Vec<NameRow>) -> AppResult<()> {
        match self {
            Sink::Directory(dir) => {
                for r in rows {
                    dir.push(Entry::new(r.id, kind, &r.name, &merge_alias::visible(&r.aliases)));
                }
                Ok(())
            }
            Sink::Checks { tally, approved } => {
                let ids: Vec<RecordId> = rows.into_iter().map(|r| r.id).collect();
                tally.page(db, vault, &ids, approved).await
            }
        }
    }
}

/// Walks one entity table (or one kind of the custom table) a page at a time, in name order, handing each
/// page to the sink. Names are unique per space and table, so `name > last` resumes exactly.
async fn walk(db: &OrgDb, vault: &RecordId, table: &str, kind: Option<&str>, sink: &mut Sink<'_>) -> AppResult<()> {
    let Some((first, after)) = store::health::pages(table) else { return Ok(()) };
    let mut cursor: Option<String> = None;
    loop {
        let q = match &cursor {
            None => first.on(db),
            Some(name) => after.on(db).bind(("after", name.clone())),
        };
        let q = q.bind(("vault", vault.clone())).bind(("limit", PAGE as i64));
        let q = match kind {
            Some(k) => q.bind(("kind", k.to_string())),
            None => q,
        };
        let rows: Vec<NameRow> = q.await?.take(0)?;
        let full = rows.len() >= PAGE;
        let last = rows.last().map(|r| r.name.clone());
        if !rows.is_empty() {
            sink.page(db, vault, kind.unwrap_or(table), rows).await?;
        }
        match (full, last) {
            (true, Some(last)) => cursor = Some(last),
            _ => return Ok(()),
        }
    }
}

/// The tables the two text checks consider: not the code entities.
const CONSIDERED: &[&str] = &["person", "organisation", "location", "entity"];

/// Every entity of `tables` in the space in catalogue order: `ENTITY_TABLES` order, then name; in the custom table, kind then name.
async fn walk_space(db: &OrgDb, vault: &RecordId, only_considered: bool, sink: &mut Sink<'_>) -> AppResult<()> {
    for table in ENTITY_TABLES {
        if only_considered && !CONSIDERED.contains(table) {
            continue;
        }
        if *table != "entity" {
            walk(db, vault, table, None, sink).await?;
            continue;
        }
        let mut kind = String::new();
        loop {
            let mut res = store::health::NEXT_KIND.on(db).bind(("vault", vault.clone())).bind(("kind", kind.clone())).await?;
            let Some(next) = res.take::<Vec<String>>(0)?.into_iter().next() else { break };
            walk(db, vault, table, Some(&next), sink).await?;
            kind = next;
        }
    }
    Ok(())
}

/// `vault_check`'s four categories as four named sub-results.
async fn structural(db: &OrgDb, vault: &RecordId) -> AppResult<StoredStructural> {
    let r = integrity::scan(db, vault).await?;
    let ids = |v: Vec<String>| StoredRecords { count: v.len() as i64, capped: v.len() as i64 >= integrity::LIMIT, ids: v };
    Ok(StoredStructural {
        dangling_memories: ids(r.dangling_memories),
        misfiled_memories: ids(r.misfiled_memories),
        dangling_relations: ids(r.dangling_relations),
        change_log: StoredChangeLog { count: i64::from(r.change_log_behind), behind: r.change_log_behind, top: r.change_log_top, counter: r.change_log_counter },
    })
}

// ---- who may run it ----------------------------------------------------------------------------

#[derive(Debug, Clone, SurrealValue)]
pub struct MemberRow {
    pub vault: RecordId,
    pub user: RecordId,
    pub role: String,
}

/// Active members of the spaces in `vaults`, longest-standing first.
pub async fn members(db: &OrgDb, vaults: &[RecordId]) -> AppResult<Vec<MemberRow>> {
    Ok(store::health::MEMBERS.on(db).bind(("vaults", vaults.to_vec())).await?.take(0)?)
}

/// The job's owner and whether anyone in the space has a chat model: the longest-standing member for whom
/// `chat_available` is true, else the longest-standing owner. `known` remembers each user's answer.
pub async fn pick_owner(state: &OrgState, members: &[&MemberRow], known: &mut HashMap<String, bool>) -> (Option<RecordId>, bool) {
    for m in members {
        // the job writes the space's report: never as someone who cannot write to it (a viewer, a contributor)
        if !crate::authz::permits(crate::authz::Role::parse(&m.role), Action::WriteMemories) {
            continue;
        }
        let key = m.user.to_string();
        let chat = match known.get(&key) {
            Some(c) => *c,
            None => {
                let c = embeddings::chat_available(&state.db, &state.settings, &m.user).await;
                known.insert(key, c);
                c
            }
        };
        if chat {
            return (Some(m.user.clone()), true);
        }
    }
    (members.iter().find(|m| m.role == "owner").map(|m| m.user.clone()), false)
}

// ---- the job -----------------------------------------------------------------------------------

/// A space whose report is missing or was computed at other counters, with whom to run it as.
#[derive(Debug, Clone)]
pub struct Due {
    pub vault: RecordId,
    pub owner: RecordId,
    pub change_seq: i64,
    pub ontology_seq: i64,
}

#[derive(SurrealValue)]
struct CounterRow {
    id: RecordId,
    #[surreal(default)]
    n: Option<i64>,
}

#[derive(SurrealValue)]
struct OntologyRow {
    id: RecordId,
    #[surreal(default)]
    ontology_seq: Option<i64>,
}

#[derive(SurrealValue)]
struct StoredCounters {
    vault: RecordId,
    change_seq: i64,
    ontology_seq: i64,
}

/// Spaces where either counter (the change log's, or the ontology's that property writes move instead)
/// differs from the stored report's, or that have none. Empty below the schema this report needs.
pub async fn due(state: &OrgState) -> AppResult<Vec<Due>> {
    let db = &state.db;
    if db.schema_version() < SCHEMA_VERSION {
        return Ok(Vec::new());
    }
    let change: HashMap<String, i64> = store::changes::ALL_COUNTERS
        .on(db)
        .await?
        .take::<Vec<CounterRow>>(0)?
        .into_iter()
        .map(|r| (RecordId::from_table_key("vault", r.id.key().clone()).to_string(), r.n.unwrap_or(0)))
        .collect();
    let ontology: Vec<OntologyRow> = store::health::VAULT_COUNTERS.on(db).await?.take(0)?;
    let stored: HashMap<String, (i64, i64)> = store::health::STORED_COUNTERS
        .on(db)
        .await?
        .take::<Vec<StoredCounters>>(0)?
        .into_iter()
        .map(|r| (r.vault.to_string(), (r.change_seq, r.ontology_seq)))
        .collect();
    let moved: Vec<(RecordId, i64, i64)> = ontology
        .into_iter()
        .filter_map(|v| {
            let key = v.id.to_string();
            let counters = (change.get(&key).copied().unwrap_or(0), v.ontology_seq.unwrap_or(0));
            (stored.get(&key) != Some(&counters)).then_some((v.id, counters.0, counters.1))
        })
        .collect();
    if moved.is_empty() {
        return Ok(Vec::new());
    }
    let ids: Vec<RecordId> = moved.iter().map(|m| m.0.clone()).collect();
    let all = members(db, &ids).await?;
    let mut known = HashMap::new();
    let mut out = Vec::new();
    for (vault, change_seq, ontology_seq) in moved {
        let mine: Vec<&MemberRow> = all.iter().filter(|m| m.vault == vault).collect();
        if let (Some(owner), _) = pick_owner(state, &mine, &mut known).await {
            out.push(Due { vault, owner, change_seq, ontology_seq });
        }
    }
    Ok(out)
}

/// Computes the space's checks now (used by the job and by tests; nothing else calls it).
pub async fn compute(state: &OrgState, vault: &RecordId) -> AppResult<StoredChecks> {
    let db = &state.db;
    let mine = members(db, std::slice::from_ref(vault)).await?;
    let mine: Vec<&MemberRow> = mine.iter().collect();
    let (_, chat) = pick_owner(state, &mine, &mut HashMap::new()).await;
    let approved: HashSet<String> = store::health::APPROVED_PROPERTIES
        .on(db)
        .bind(("vault", vault.clone()))
        .await?
        .take::<Vec<RecordId>>(0)?
        .iter()
        .map(|r| r.to_string())
        .collect();
    // first pass: who the text checks consider, then the duplicates, which need no facts
    let mut dir = Directory::default();
    walk_space(db, vault, true, &mut Sink::Directory(&mut dir)).await?;
    let dups = pairs::likely_duplicates(&dir, EXAMPLES);
    let duplicates = StoredDuplicates {
        total: dups.total,
        capped: dups.capped,
        examples: dups.pairs.iter().map(|(l, r)| StoredDuplicate { left: dir.entry(*l).id.clone(), right: dir.entry(*r).id.clone() }).collect(),
    };
    // second pass: every entity, page by page; each page's facts are matched against the directory
    let mut tally = Tally::new(chat, dir);
    walk_space(db, vault, false, &mut Sink::Checks { tally: &mut tally, approved: &approved }).await?;
    let note = (!chat).then(|| NO_CHAT_NOTE.to_string());
    let check = |c: Counter, note: Option<String>| StoredCheck { total: c.total, examples: c.examples, note };
    let missing = tally.missing.finish(EXAMPLES);
    let missing_link = StoredMissingLinks {
        total: missing.total,
        capped: missing.capped,
        skipped_names: missing.skipped_names,
        examples: missing
            .found
            .iter()
            .map(|f| StoredMissing { from: tally.dir.entry(f.from).id.clone(), to: tally.dir.entry(f.to).id.clone(), fact: f.fact.clone() })
            .collect(),
    };
    Ok(StoredChecks {
        thin: check(tally.thin, None),
        no_links: check(tally.no_links, None),
        stuck_summary: check(tally.stuck, note),
        structural: structural(db, vault).await?,
        missing_link: Some(missing_link),
        likely_duplicate: Some(duplicates),
    })
}

/// The `space_health` job: checks the space and replaces its stored report, filed under the two counters
/// the job was queued at (a space that moved during the run is picked up in the next window). A space that
/// no longer exists ends the job without error and without a row.
pub async fn run(state: &OrgState, vault: &RecordId, change_seq: i64, ontology_seq: i64) -> AppResult<()> {
    let db = &state.db;
    if db.schema_version() < SCHEMA_VERSION {
        return Ok(());
    }
    let exists = store::health::VAULT_EXISTS.on(db).bind(("vault", vault.clone())).await?.take::<Vec<RecordId>>(0)?;
    if exists.is_empty() {
        return Ok(());
    }
    let checks = compute(state, vault).await?;
    crate::tx::with_retry(|| async {
        store::health::SAVE
            .on(db)
            .bind(("id", report_id(vault)))
            .bind(("vault", vault.clone()))
            .bind(("change_seq", change_seq))
            .bind(("ontology_seq", ontology_seq))
            .bind(("checks", checks.clone()))
            .await?
            .check()
    })
    .await?;
    Ok(())
}

// ---- what is read ------------------------------------------------------------------------------

/// An entity named in a check, as it is now.
#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub struct ExampleEntity {
    pub id: String,
    pub name: String,
    pub kind: String,
}

#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub struct EntityCheck {
    /// Every entity the check found.
    pub total: i64,
    /// The first 200 of them in catalogue order (table, then name), as named now; one deleted since is left out.
    pub examples: Vec<ExampleEntity>,
    /// Why the check says nothing, when it was skipped.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub struct RecordsCheck {
    pub count: i64,
    /// The list reached its limit (1,000): there may be more.
    pub capped: bool,
    /// Record ids (memories or relations), not entity ids.
    pub ids: Vec<String>,
}

#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub struct ChangeLogCheck {
    /// 1 when the counter is behind the log, else 0.
    pub count: i64,
    pub behind: bool,
    pub top: i64,
    pub counter: i64,
}

#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub struct StructuralChecks {
    pub dangling_memories: RecordsCheck,
    pub misfiled_memories: RecordsCheck,
    pub dangling_relations: RecordsCheck,
    pub change_log: ChangeLogCheck,
}

/// An entity named in a pair, as it is now, with its visible aliases.
#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub struct PairEntity {
    pub id: String,
    pub name: String,
    pub kind: String,
    /// The aliases a person set (never the internal merge redirects).
    pub aliases: Vec<String>,
}

/// The fact a missing link was found in, as it is now.
#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub struct FactRef {
    pub id: String,
    /// Untrusted text: written by anyone who could write to the space, or extracted from a document.
    pub text: String,
}

/// A fact on `from` that names `to`, which `from` is not linked to.
#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub struct MissingLinkExample {
    pub from: PairEntity,
    pub to: PairEntity,
    pub fact: FactRef,
}

#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub struct MissingLinkCheck {
    /// Pairs found, less the examples dropped since (a pair linked, or an entity or fact gone, since the run).
    pub total: i64,
    /// The check stopped at 10,000 pairs: there may be more.
    pub capped: bool,
    /// Names left out because facts of more than 50 different subjects use them: a common word, not a reference.
    pub skipped_names: i64,
    /// The first 200 in catalogue order of the fact's subject, as they are now.
    pub examples: Vec<MissingLinkExample>,
}

/// Two entities of one kind that are probably the same thing; `left` has the smaller id.
#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub struct DuplicateExample {
    pub left: PairEntity,
    pub right: PairEntity,
}

#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub struct DuplicateCheck {
    /// Pairs found, less the examples dropped since (an entity gone).
    pub total: i64,
    /// The check stopped at 10,000 pairs: there may be more.
    pub capped: bool,
    pub examples: Vec<DuplicateExample>,
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum HealthStatus {
    /// No report yet (a new space, or an organisation not yet on the schema that stores one).
    Pending,
    Ready,
}

/// The stored report with each example's current name and kind, or `{"status": "pending"}`.
#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub struct HealthReport {
    pub status: HealthStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vault: Option<String>,
    /// When the checks ran (RFC 3339).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub computed_at: Option<String>,
    /// The space's change-log counter when the run was queued.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub change_seq: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ontology_seq: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thin: Option<EntityCheck>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub no_links: Option<EntityCheck>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stuck_summary: Option<EntityCheck>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub structural: Option<StructuralChecks>,
    /// Facts that name an entity their subject is not linked to (a report from before this check has none).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub missing_link: Option<MissingLinkCheck>,
    /// Entities of one kind that are probably the same thing.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub likely_duplicate: Option<DuplicateCheck>,
}

impl HealthReport {
    pub fn pending() -> Self {
        HealthReport {
            status: HealthStatus::Pending,
            vault: None,
            computed_at: None,
            change_seq: None,
            ontology_seq: None,
            thin: None,
            no_links: None,
            stuck_summary: None,
            structural: None,
            missing_link: None,
            likely_duplicate: None,
        }
    }
}

#[derive(SurrealValue)]
struct NamedRow {
    id: RecordId,
    name: String,
    #[surreal(default)]
    kind: Option<String>,
    #[surreal(default)]
    aliases: Vec<String>,
}

#[derive(SurrealValue)]
struct FactTextRow {
    id: RecordId,
    #[surreal(default)]
    text: Option<String>,
    #[surreal(default)]
    status: Option<String>,
}

/// Both text checks as they are now: each example's entities, aliases and fact text from current rows in
/// batched queries, and an example dropped when an entity or the fact is gone or the pair is now linked.
async fn fill_pairs(
    db: &OrgDb,
    vault: &RecordId,
    missing: Option<StoredMissingLinks>,
    duplicates: Option<StoredDuplicates>,
    names: &HashMap<String, Named>,
) -> AppResult<(Option<MissingLinkCheck>, Option<DuplicateCheck>)> {
    let fact_ids: Vec<RecordId> = missing.iter().flat_map(|m| m.examples.iter().map(|e| e.fact.clone())).collect();
    let mut facts: HashMap<String, String> = HashMap::new();
    if !fact_ids.is_empty() {
        let rows: Vec<FactTextRow> = store::health::FACT_TEXTS.on(db).bind(("ids", fact_ids)).bind(("vault", vault.clone())).await?.take(0)?;
        for r in rows.into_iter().filter(|r| r.status.as_deref() != Some("superseded")) {
            if let Some(text) = r.text {
                facts.insert(r.id.to_string(), text);
            }
        }
    }
    // the pairs the run found that are linked now: one batched read of the relations of the missing-link ends
    let mut linked: HashSet<(String, String)> = HashSet::new();
    if let Some(m) = &missing {
        let ends: Vec<RecordId> = m.examples.iter().flat_map(|e| [e.from.clone(), e.to.clone()]).collect();
        if !ends.is_empty() {
            let edges: Vec<EdgeRow> = store::health::RELATIONS.on(db).bind(("ids", ends)).await?.take(1)?;
            for e in edges {
                let (a, b) = (e.from.to_string(), e.out.to_string());
                linked.insert(if a <= b { (a, b) } else { (b, a) });
            }
        }
    }
    let entity = |id: &RecordId| names.get(&id.to_string()).map(|n| PairEntity { id: id.to_string(), name: n.name.clone(), kind: n.kind.clone(), aliases: n.aliases.clone() });
    let missing = missing.map(|m| {
        let examples: Vec<MissingLinkExample> = m
            .examples
            .iter()
            .filter_map(|e| {
                let (a, b) = (e.from.to_string(), e.to.to_string());
                if linked.contains(&if a <= b { (a, b) } else { (b, a) }) {
                    return None;
                }
                Some(MissingLinkExample { from: entity(&e.from)?, to: entity(&e.to)?, fact: FactRef { id: e.fact.to_string(), text: facts.get(&e.fact.to_string())?.clone() } })
            })
            .collect();
        let dropped = m.examples.len() - examples.len();
        MissingLinkCheck { total: (m.total - dropped as i64).max(0), capped: m.capped, skipped_names: m.skipped_names, examples }
    });
    let duplicates = duplicates.map(|d| {
        let examples: Vec<DuplicateExample> =
            d.examples.iter().filter_map(|e| Some(DuplicateExample { left: entity(&e.left)?, right: entity(&e.right)? })).collect();
        let dropped = d.examples.len() - examples.len();
        DuplicateCheck { total: (d.total - dropped as i64).max(0), capped: d.capped, examples }
    });
    Ok((missing, duplicates))
}

/// An entity as it is now.
struct Named {
    name: String,
    kind: String,
    aliases: Vec<String>,
}

/// The stored report of `vault` as `user` (any member: it names only what they can already read). Never
/// scans: no report yet, or an org one schema behind, is `{"status": "pending"}`.
pub async fn read(db: &OrgDb, user: &RecordId, vault: &RecordId) -> AppResult<HealthReport> {
    authz::authorize(db, user, Action::ReadMemories, vault).await?;
    if db.schema_version() < SCHEMA_VERSION {
        return Ok(HealthReport::pending());
    }
    let Some(row) = store::health::LOAD.on(db).bind(("id", report_id(vault))).await?.take::<Vec<StoredRow>>(0)?.into_iter().next() else {
        return Ok(HealthReport::pending());
    };
    let c = row.checks;
    // every entity any example names, once each (keyed by its string: a record id is not a good hash key)
    let mut wanted: HashMap<String, RecordId> = HashMap::new();
    let named = [&c.thin, &c.no_links, &c.stuck_summary].into_iter().flat_map(|k| k.examples.iter().cloned());
    let in_missing = c.missing_link.iter().flat_map(|m| m.examples.iter().flat_map(|e| [e.from.clone(), e.to.clone()]));
    let in_duplicates = c.likely_duplicate.iter().flat_map(|d| d.examples.iter().flat_map(|e| [e.left.clone(), e.right.clone()]));
    for id in named.chain(in_missing).chain(in_duplicates) {
        wanted.insert(id.to_string(), id);
    }
    let mut names: HashMap<String, Named> = HashMap::new();
    if !wanted.is_empty() {
        let found: Vec<NamedRow> = store::health::NAMES.on(db).bind(("ids", wanted.into_values().collect::<Vec<_>>())).bind(("vault", vault.clone())).await?.take(0)?;
        for n in found {
            let kind = n.kind.clone().unwrap_or_else(|| n.id.table().to_string());
            names.insert(n.id.to_string(), Named { name: n.name, kind, aliases: merge_alias::visible(&n.aliases) });
        }
    }
    let (missing_link, likely_duplicate) = fill_pairs(db, vault, c.missing_link, c.likely_duplicate, &names).await?;
    let entities = |k: StoredCheck| EntityCheck {
        total: k.total,
        examples: k
            .examples
            .iter()
            .filter_map(|id| names.get(&id.to_string()).map(|n| ExampleEntity { id: id.to_string(), name: n.name.clone(), kind: n.kind.clone() }))
            .collect(),
        note: k.note,
    };
    let recs = |r: StoredRecords| RecordsCheck { count: r.count, capped: r.capped, ids: r.ids };
    let s = c.structural;
    Ok(HealthReport {
        status: HealthStatus::Ready,
        vault: Some(row.vault.to_string()),
        computed_at: Some(row.computed_at.into_inner().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)),
        change_seq: Some(row.change_seq),
        ontology_seq: Some(row.ontology_seq),
        thin: Some(entities(c.thin)),
        no_links: Some(entities(c.no_links)),
        stuck_summary: Some(entities(c.stuck_summary)),
        structural: Some(StructuralChecks {
            dangling_memories: recs(s.dangling_memories),
            misfiled_memories: recs(s.misfiled_memories),
            dangling_relations: recs(s.dangling_relations),
            change_log: ChangeLogCheck { count: s.change_log.count, behind: s.change_log.behind, top: s.change_log.top, counter: s.change_log.counter },
        }),
        missing_link,
        likely_duplicate,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now() -> DateTime<Utc> {
        "2026-12-07T12:00:00Z".parse().unwrap()
    }
    fn ago(hours: i64) -> Option<DateTime<Utc>> {
        Some(now() - TimeDelta::hours(hours))
    }
    fn s(facts: usize, links: usize, properties: usize) -> Signals {
        Signals { facts, newest_fact: ago(1), observation: None, links, properties }
    }

    #[test]
    fn thin_is_one_fact_and_nothing_else() {
        assert!(classify(&s(1, 0, 0), now(), true).thin);
        assert!(!classify(&s(1, 1, 0), now(), true).thin, "a link");
        assert!(!classify(&s(1, 0, 1), now(), true).thin, "a property");
        assert!(!classify(&s(2, 0, 0), now(), true).thin, "two facts");
        assert!(!classify(&s(0, 0, 0), now(), true).thin, "no facts");
    }

    #[test]
    fn no_links_leaves_out_what_is_thin() {
        let thin = classify(&s(1, 0, 0), now(), true);
        assert!(thin.thin && !thin.no_links, "a thin entity is under Thin only");
        assert!(classify(&s(1, 0, 1), now(), true).no_links, "one fact and a property is not thin");
        assert!(classify(&s(3, 0, 0), now(), true).no_links);
        assert!(classify(&s(0, 0, 0), now(), true).no_links, "no facts, no links");
        assert!(!classify(&s(3, 2, 0), now(), true).no_links);
    }

    #[test]
    fn a_stale_summary_is_stuck_only_once_the_newest_fact_is_a_day_old() {
        let stale = |hours| Signals { facts: 2, newest_fact: ago(hours), observation: Some(true), links: 1, properties: 0 };
        assert!(classify(&stale(25), now(), true).stuck_summary);
        assert!(!classify(&stale(24), now(), true).stuck_summary, "exactly 24 hours is not more than 24");
        assert!(!classify(&stale(2), now(), true).stuck_summary, "the leader is about to rebuild it");
        let fresh = Signals { observation: Some(false), ..stale(100) };
        assert!(!classify(&fresh, now(), true).stuck_summary, "a fresh summary is never stuck");
        let none = Signals { facts: 0, newest_fact: None, ..stale(0) };
        assert!(!classify(&none, now(), true).stuck_summary, "no facts, nothing to wait for");
    }

    #[test]
    fn five_facts_and_no_summary_is_stuck() {
        assert!(classify(&s(5, 1, 0), now(), true).stuck_summary);
        assert!(!classify(&s(4, 1, 0), now(), true).stuck_summary);
        let summarised = Signals { observation: Some(false), ..s(9, 1, 0) };
        assert!(!classify(&summarised, now(), true).stuck_summary);
    }

    #[test]
    fn without_a_chat_model_the_stuck_check_reports_nothing() {
        assert!(!classify(&s(9, 1, 0), now(), false).stuck_summary);
        let stale = Signals { facts: 2, newest_fact: ago(99), observation: Some(true), links: 1, properties: 0 };
        assert!(!classify(&stale, now(), false).stuck_summary);
    }

    #[test]
    fn only_raw_facts_that_still_hold_count() {
        assert!(is_fact("world", None));
        assert!(is_fact("experience", Some("fresh")));
        assert!(!is_fact("world", Some("superseded")));
        assert!(!is_fact("observation", None));
    }

    #[test]
    fn a_counter_keeps_the_total_but_only_the_first_examples() {
        let mut c = Counter::default();
        for i in 0..(EXAMPLES + 50) {
            c.add(&RecordId::new("person", format!("p{i}")));
        }
        assert_eq!(c.total as usize, EXAMPLES + 50);
        assert_eq!(c.examples.len(), EXAMPLES);
        assert_eq!(c.examples[0], RecordId::new("person", "p0"));
    }
}
