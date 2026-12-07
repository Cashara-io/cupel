//! Per-person heat (#275): recall ranks the entities a person actually uses a little higher.
//!
//! What adds heat is only an act that shows an entity was used, never being returned by `recall` or
//! `search` (or whatever ranks first would rank first for ever):
//!
//! | act | adds |
//! |---|---|
//! | opening it (`entities_get`, `GET /api/entities/{id}`) | [`OPENED`] |
//! | a fact about it is cited in a `reflect` answer | [`CITED`], once per entity per answer |
//! | writing a fact about it (`memory_write`, `memory_write_batch`) | [`WRITTEN`] |
//! | linking it (`entity_relate`, both ends) | [`WRITTEN`] |
//!
//! Heat is recorded in the top-level tool and route handlers, through one small function per call
//! site ([`note_entity_opened`], [`note_entities_cited`], [`note_facts_written`],
//! [`note_entities_linked`]), never inside `entities::service::get_entity` or any other shared loader
//! (`get_entity` is also the access check on both ends of a new relation). One request adds at most
//! one increment per entity.
//!
//! The row (`entity_heat`, tenant 0049) holds the score as of its `updated_at`; it halves every
//! [`HALF_LIFE_SECS`] (14 days). A writer decays it and adds the increment in one statement
//! (`store::heat::RECORD`); a reader decays it to now ([`decay`]). Recording is off the request path
//! and best effort: spawned, a failure is logged, and nothing here can fail or slow the call.
//!
//! Ranking: `cache::recall` multiplies an item's boost by [`factor`], `1 + 0.2 s / (s + 5)`, `s` being
//! the caller's decayed score for the item's subject entity: at most 20%, against recency's 50%, so
//! heat breaks ties between close matches and never outranks a clearly better one.
//!
//! The person's setting `personalise_ranking` (default on) turns it all off: nothing is recorded and no
//! factor is applied. `recall` and `reflect` also take `personalise: false` for one call (no factor;
//! recording continues). On an org one schema behind this migration there is no table: recall applies
//! no factor and nothing is recorded.

use std::collections::HashMap;

use chrono::{DateTime, Utc};
use serde::Deserialize;
use surrealdb::types::{Datetime, RecordId, SurrealValue};

use crate::error::AppResult;
use crate::pool::OrgDb;
use crate::rid::RecordIdExt;
use crate::store;

/// The tenant schema that has `entity_heat` and the `personalise_ranking` setting.
pub const SCHEMA_VERSION: i64 = 49;

/// Seconds for a score to halve: 14 days.
pub const HALF_LIFE_SECS: f64 = 1_209_600.0;

/// What opening an entity adds.
pub const OPENED: f64 = 1.0;
/// What a fact about an entity being cited in a `reflect` answer adds.
pub const CITED: f64 = 1.0;
/// What writing a fact about an entity, or linking it, adds.
pub const WRITTEN: f64 = 2.0;

/// The most heat adds to an item's boost (20%): recency's is 50%.
pub const MAX_BOOST: f64 = 0.2;
/// The score at which heat adds half of [`MAX_BOOST`].
pub const HALF_BOOST_AT: f64 = 5.0;

/// Whether this org's schema has the heat table. Below it recall applies no factor and nothing is
/// recorded; every statement that would touch the table is the one without it.
pub fn enabled(db: &OrgDb) -> bool {
    db.schema_version() >= SCHEMA_VERSION
}

/// A score decayed over `elapsed_secs`: halved every [`HALF_LIFE_SECS`]. A negative elapsed time (a
/// clock step) counts as none.
pub fn decay(score: f64, elapsed_secs: f64) -> f64 {
    score * 0.5f64.powf(elapsed_secs.max(0.0) / HALF_LIFE_SECS)
}

/// The recall boost for a decayed score `s`: `1 + 0.2 s / (s + 5)`. 1 for no heat, rising towards but
/// never reaching 1.2.
pub fn factor(s: f64) -> f64 {
    let s = s.max(0.0);
    1.0 + MAX_BOOST * s / (s + HALF_BOOST_AT)
}

/// The caller's `app_settings` row, where their setting lives.
fn settings_id(user: &RecordId) -> RecordId {
    RecordId::from_table_key("app_settings", user.key().clone())
}

#[derive(Debug, Clone)]
struct Use {
    entity: RecordId,
    inc: f64,
}

/// One increment per entity per request: a repeat keeps the larger.
fn dedupe(uses: impl IntoIterator<Item = Use>) -> Vec<Use> {
    let mut out: Vec<Use> = Vec::new();
    for u in uses {
        match out.iter_mut().find(|o| o.entity == u.entity) {
            Some(o) => o.inc = o.inc.max(u.inc),
            None => out.push(u),
        }
    }
    out
}

// ---- call sites -----------------------------------------------------------------------------
// One function per call site, so a call made on behalf of a `dream` run (which must add no heat) can
// be skipped where the site calls it, and nowhere else.

/// `entities_get` (tool) and `GET /api/entities/{id}` returned the entity: it was opened.
pub fn note_entity_opened(db: &OrgDb, user: &RecordId, entity: &RecordId) {
    record_soon(db, user, vec![Use { entity: entity.clone(), inc: OPENED }]);
}

/// A `reflect` answer cited facts about these entities (ids as recall reports them: one entry per
/// cited fact, repeats allowed).
pub fn note_entities_cited(db: &OrgDb, user: &RecordId, entities: &[String]) {
    let uses = entities.iter().filter_map(|e| crate::rid::parse(e).ok()).map(|entity| Use { entity, inc: CITED });
    record_soon(db, user, dedupe(uses));
}

/// `memory_write` or `memory_write_batch` wrote facts about these entities (repeats allowed).
pub fn note_facts_written(db: &OrgDb, user: &RecordId, entities: &[String]) {
    let uses = entities.iter().filter_map(|e| crate::rid::parse(e).ok()).map(|entity| Use { entity, inc: WRITTEN });
    record_soon(db, user, dedupe(uses));
}

/// `entity_relate` linked these two entities (both ends).
pub fn note_entities_linked(db: &OrgDb, user: &RecordId, from: &RecordId, to: &RecordId) {
    record_soon(db, user, dedupe([Use { entity: from.clone(), inc: WRITTEN }, Use { entity: to.clone(), inc: WRITTEN }]));
}

/// The entities a `reflect` answer's citations are about (`entity`, as recall reports it): one entry
/// per cited fact. A recall-only reply has no citations, so none.
pub fn cited_entities(reply: &serde_json::Value) -> Vec<String> {
    reply["citations"].as_array().map(|c| c.iter().filter_map(|i| i["entity"].as_str().map(str::to_string)).collect()).unwrap_or_default()
}

// ---- recording ------------------------------------------------------------------------------

/// Spawns [`record`]: off the request path, a failure logged and nothing else.
fn record_soon(db: &OrgDb, user: &RecordId, uses: Vec<Use>) {
    if uses.is_empty() || !enabled(db) {
        return;
    }
    let (db, user) = (db.clone(), user.clone());
    #[cfg(feature = "test-support")]
    test_hooks::started();
    tokio::spawn(crate::authz::as_system(async move {
        if let Err(e) = record(&db, &user, &uses).await {
            tracing::warn!(error = %e.message, "recording heat failed; ranking is unaffected");
        }
        #[cfg(feature = "test-support")]
        test_hooks::finished();
    }));
}

/// Adds the increments in one query. Written only for entities that still exist, to a person who is
/// still an active member of their space and whose setting is still on (`store::heat::RECORD`).
async fn record(db: &OrgDb, user: &RecordId, uses: &[Use]) -> AppResult<()> {
    #[cfg(feature = "test-support")]
    if test_hooks::fail_next() {
        return Err(crate::error::AppError::internal("injected heat store error"));
    }
    let entities: Vec<RecordId> = uses.iter().map(|u| u.entity.clone()).collect();
    let incs: Vec<f64> = uses.iter().map(|u| u.inc).collect();
    crate::tx::with_retry(|| async {
        store::heat::RECORD
            .on(db)
            .bind(("user", user.clone()))
            .bind(("settings", settings_id(user)))
            .bind(("entities", entities.clone()))
            .bind(("incs", incs.clone()))
            .await?
            .check()
    })
    .await?;
    Ok(())
}

// ---- reading --------------------------------------------------------------------------------

/// The caller's decayed heat for `entities` (ids as `table:key`) in `vaults`, in one query. `None`
/// when no factor is to be applied: the org's schema has no heat table, or the person's setting is off.
/// An entity with no row is simply absent (its heat is 0).
pub async fn load(db: &OrgDb, user: &RecordId, vaults: &[RecordId], entities: &[RecordId]) -> AppResult<Option<HashMap<String, f64>>> {
    if !enabled(db) {
        return Ok(None);
    }
    #[derive(Deserialize, SurrealValue)]
    struct Row {
        entity: RecordId,
        score: f64,
        updated_at: Datetime,
    }
    let mut res = store::heat::LOAD
        .on(db)
        .bind(("user", user.clone()))
        .bind(("settings", settings_id(user)))
        .bind(("vaults", vaults.to_vec()))
        .bind(("entities", entities.to_vec()))
        .await?;
    #[derive(Deserialize, SurrealValue)]
    struct Loaded {
        on: bool,
        rows: Vec<Row>,
    }
    let Some(loaded) = res.take::<Option<Loaded>>(store::heat::LOAD.slot)? else { return Ok(None) };
    if !loaded.on {
        return Ok(None);
    }
    let rows = loaded.rows;
    let now = Utc::now();
    Ok(Some(
        rows.into_iter()
            .map(|r| {
                let at: DateTime<Utc> = r.updated_at.into_inner();
                (r.entity.to_string(), decay(r.score, (now - at).num_milliseconds() as f64 / 1000.0))
            })
            .collect(),
    ))
}

/// Test-support builds only: wait for recording, and make it fail.
#[cfg(feature = "test-support")]
pub mod test_hooks {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    static IN_FLIGHT: AtomicUsize = AtomicUsize::new(0);
    static FAIL: AtomicBool = AtomicBool::new(false);

    pub(super) fn started() {
        IN_FLIGHT.fetch_add(1, Ordering::SeqCst);
    }
    pub(super) fn finished() {
        IN_FLIGHT.fetch_sub(1, Ordering::SeqCst);
    }
    pub(super) fn fail_next() -> bool {
        FAIL.load(Ordering::SeqCst)
    }

    /// Makes every recording fail with a store error until [`reset`] (a test of "a recording failure
    /// does not fail the call").
    pub fn fail_recording(on: bool) {
        FAIL.store(on, Ordering::SeqCst);
    }

    /// Waits until every spawned recording has finished (up to 10 s).
    pub async fn settle() {
        for _ in 0..1000 {
            if IN_FLIGHT.load(Ordering::SeqCst) == 0 {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        panic!("heat recording did not settle");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_score_halves_every_fourteen_days() {
        let day = 86_400.0;
        assert!((decay(8.0, 0.0) - 8.0).abs() < 1e-12);
        assert!((decay(8.0, 14.0 * day) - 4.0).abs() < 1e-9);
        assert!((decay(8.0, 28.0 * day) - 2.0).abs() < 1e-9);
        assert!((decay(8.0, 7.0 * day) - 8.0 * 0.5f64.sqrt()).abs() < 1e-9);
    }

    #[test]
    fn decay_never_grows_a_score() {
        assert_eq!(decay(3.0, -100.0), 3.0, "a clock step back counts as no time");
        assert!(decay(3.0, 1e12) >= 0.0 && decay(3.0, 1e12) < 1e-9);
    }

    #[test]
    fn the_factor_is_bounded_and_rises_with_heat() {
        assert_eq!(factor(0.0), 1.0, "no row: no change");
        assert_eq!(factor(-3.0), 1.0, "never below 1");
        assert!((factor(5.0) - 1.1).abs() < 1e-12, "half the maximum at s = 5");
        let mut last = 1.0;
        for s in [0.5, 1.0, 3.0, 10.0, 100.0, 1e6, 1e12] {
            let f = factor(s);
            assert!(f > last && f < 1.0 + MAX_BOOST + 1e-12, "{s}: {f}");
            last = f;
        }
        // recency can take 50%; heat takes at most 20%
        assert!(factor(f64::MAX / 4.0) <= 1.0 + MAX_BOOST);
    }

    #[test]
    fn one_increment_per_entity_per_request() {
        let a = RecordId::new("person", "a");
        let b = RecordId::new("person", "b");
        let uses = dedupe([
            Use { entity: a.clone(), inc: CITED },
            Use { entity: b.clone(), inc: WRITTEN },
            Use { entity: a.clone(), inc: WRITTEN },
            Use { entity: a.clone(), inc: CITED },
        ]);
        assert_eq!(uses.len(), 2);
        assert_eq!(uses.iter().find(|u| u.entity == a).unwrap().inc, WRITTEN);
        assert_eq!(uses.iter().find(|u| u.entity == b).unwrap().inc, WRITTEN);
    }
}
