//! Saved answers (#274): an answer kept with the facts it cites, so exploring adds up.
//!
//! A saved answer is **never a memory and never evidence**. It is its own record (`saved_answer`,
//! tenant 0050) that supersede, consolidation, proof counts, `reflect` and the fact arms of recall
//! never read; nothing here writes a memory, raises a proof count or enters a fact's history. Recall
//! returns the live ones whose question matches, in a field of their own ([`matching`]), and leaves out
//! the stale ones.
//!
//! * **Saving is explicit**: the `answer_save` tool (scope `memory:write`), which the in-app chat model
//!   is not offered (`chat::service::chat_may_call` offers read-only tools and a short list of writes,
//!   and this is neither), so the guard against a model saving its own words as a fact is unchanged.
//! * **A citation is a memory id and nothing else.** A save is refused with no citation, or when any
//!   cited id is not a memory of the target space (one query, one transaction: `store::answers::SAVE`).
//!   That is a check on the citations, not a guarantee about the answer's text: a caller who may write
//!   to the space can already write any text there.
//! * **Staleness is the database's**: an event on `memory` (tenant 0050) marks the answers that cite a
//!   fact stale when the fact is deleted or its text, subject, space, type, status, either date or
//!   source changes (not on an embedding or any other maintenance write). A stale answer stays until it
//!   is deleted, listed in the space panel, and is never returned by recall.
//! * **Anyone who can write to the space can delete one** (`answer_delete`, `DELETE /api/answers/{id}`).
//!
//! On an org one schema behind tenant 0050 there is no table: a save or a delete is refused and says
//! so, a list is empty and recall returns no saved answers.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use surrealdb::types::{Datetime, RecordId, SurrealValue};

use crate::authz::{self, Action};
use crate::error::{AppError, AppResult, ErrorCode};
use crate::pool::OrgDb;
use crate::rid::RecordIdExt;
use crate::store;

/// The tenant schema that has `saved_answer`.
pub const SCHEMA_VERSION: i64 = 50;

/// Longest question and answer, in characters.
pub const MAX_QUESTION_CHARS: usize = 1_000;
pub const MAX_ANSWER_CHARS: usize = 20_000;
/// Most memories one answer cites.
pub const MAX_CITED: usize = 50;
/// Most answers a space's list returns.
pub const LIST_LIMIT: usize = 200;
/// Most saved answers one recall returns, and the most characters of each.
pub const RECALL_LIMIT: usize = 3;
pub const RECALL_ANSWER_CHARS: usize = 4_000;

/// Whether this org's schema has the saved-answer table. Below it every statement that names the table
/// is the one without it.
pub fn enabled(db: &OrgDb) -> bool {
    db.schema_version() >= SCHEMA_VERSION
}

fn behind() -> AppError {
    AppError::coded(ErrorCode::TenantSchemaBehind, "Saved answers are available once your workspace has finished upgrading. Try again in a few minutes.")
}

fn not_found() -> AppError {
    AppError::coded(ErrorCode::AnswerNotFound, "not found")
}

#[derive(Debug, Clone, Deserialize, SurrealValue)]
struct Row {
    id: RecordId,
    vault: RecordId,
    question: String,
    answer: String,
    author: RecordId,
    cited: Vec<RecordId>,
    stale: bool,
    created_at: Datetime,
}

/// A saved answer as a tool or route returns it.
#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub struct SavedAnswerOut {
    pub id: String,
    /// The space it is filed in (its id).
    pub vault: String,
    pub question: String,
    pub answer: String,
    /// The memories it rests on (their ids). Only ever memories.
    pub cited: Vec<String>,
    /// A cited memory was deleted or changed since the answer was saved: recall no longer returns it.
    pub stale: bool,
    /// Saved by the caller.
    pub mine: bool,
    #[schema(value_type = String)]
    pub created_at: Datetime,
}

fn out(row: Row, caller: &RecordId) -> SavedAnswerOut {
    SavedAnswerOut {
        id: row.id.to_string(),
        vault: row.vault.to_string(),
        question: row.question,
        answer: row.answer,
        cited: row.cited.iter().map(RecordId::to_string).collect(),
        stale: row.stale,
        mine: &row.author == caller,
        created_at: row.created_at,
    }
}

fn parse_cited(cited: &[String]) -> AppResult<Vec<RecordId>> {
    if cited.is_empty() {
        return Err(AppError::bad_request("An answer must cite at least one memory (memory_ids). Nothing was saved."));
    }
    let mut out: Vec<RecordId> = Vec::with_capacity(cited.len());
    for c in cited {
        let id = crate::rid::parse(c).ok().filter(|id| id.table() == "memory").ok_or_else(outside)?;
        if !out.contains(&id) {
            out.push(id);
        }
    }
    if out.len() > MAX_CITED {
        return Err(AppError::bad_request(format!("An answer cites at most {MAX_CITED} memories. Nothing was saved.")));
    }
    Ok(out)
}

/// The same refusal for a cited id that is missing, is not a memory, or is filed in another space, so it
/// says nothing about what exists where.
fn outside() -> AppError {
    AppError::bad_request("Every cited id must be a memory in the space the answer is saved to. Nothing was saved.")
}

fn text(field: &str, value: &str, max: usize) -> AppResult<String> {
    let value = value.trim();
    if value.is_empty() {
        return Err(AppError::bad_request(format!("{field} must not be empty")));
    }
    if value.chars().count() > max {
        return Err(AppError::bad_request(format!("{field} is longer than {max} characters")));
    }
    // a secret pasted into an answer is redacted as it is in a fact
    let mut found = Vec::new();
    Ok(crate::redact::redact(value, &mut found))
}

/// Saves an answer in `vault` (the caller's personal space when `None`): `memory:write`, and the caller
/// must be able to write to the space.
pub async fn save(db: &OrgDb, owner: &RecordId, vault: Option<&RecordId>, question: &str, answer: &str, cited: &[String]) -> AppResult<SavedAnswerOut> {
    authz::require_scope(Action::WriteMemories.scope())?;
    let vault = match vault {
        None => crate::vaults::service::default_vault_for(db, owner, Action::WriteMemories).await?,
        Some(v) => authz::authorize(db, owner, Action::WriteMemories, v).await?.vault().clone(),
    };
    if !enabled(db) {
        return Err(behind());
    }
    let question = text("question", question, MAX_QUESTION_CHARS)?;
    let answer = text("answer", answer, MAX_ANSWER_CHARS)?;
    let cited = parse_cited(cited)?;
    let mut res = crate::tx::with_retry(|| async {
        store::answers::SAVE
            .on(db)
            .bind(("vault", vault.clone()))
            .bind(("question", question.clone()))
            .bind(("answer", answer.clone()))
            .bind(("author", owner.clone()))
            .bind(("cited", cited.clone()))
            .await
    })
    .await
    .map_err(|e| if e.to_string().contains("cited_outside_space") { outside() } else { e.into() })?;
    let row: Option<Row> = res.take(store::answers::SAVE.slot)?;
    row.map(|r| out(r, owner)).ok_or_else(|| AppError::internal("the saved answer was not returned"))
}

/// The answers filed in `vault`, newest first, stale ones included (the space panel offers them for
/// deletion). Needs read access to the space.
pub async fn list(db: &OrgDb, owner: &RecordId, vault: &RecordId) -> AppResult<Vec<SavedAnswerOut>> {
    authz::authorize(db, owner, Action::ReadMemories, vault).await?;
    if !enabled(db) {
        return Ok(Vec::new());
    }
    let rows: Vec<Row> = store::answers::LIST.on(db).bind(("vault", vault.clone())).bind(("limit", LIST_LIMIT as i64)).await?.take(0)?;
    Ok(rows.into_iter().map(|r| out(r, owner)).collect())
}

/// Deletes an answer. A missing one, and one in a space the caller cannot write to, are the same error.
pub async fn delete(db: &OrgDb, owner: &RecordId, id: &RecordId) -> AppResult<()> {
    authz::require_scope(Action::WriteMemories.scope())?;
    if id.table() != "saved_answer" {
        return Err(not_found());
    }
    if !enabled(db) {
        return Err(behind());
    }
    let rows: Vec<Row> = store::answers::GET.on(db).bind(("id", id.clone())).await?.take(0)?;
    let Some(row) = rows.into_iter().next() else { return Err(not_found()) };
    match authz::authorize(db, owner, Action::WriteMemories, &row.vault).await {
        Ok(_) => {}
        Err(e) if e.code == ErrorCode::VaultForbidden => return Err(not_found()),
        Err(e) => return Err(e),
    }
    crate::tx::with_retry(|| async { store::answers::DELETE.on(db).bind(("id", id.clone())).await?.check() }).await?;
    Ok(())
}

/// The live saved answers whose question matches `query`, for recall's `saved_answers` field: at most
/// [`RECALL_LIMIT`], in the spaces recall searched (`vaults`, with their names). Matched on the
/// question text only, a term at a time like the fact arms, an answer needing half the query's terms.
/// Stale answers are never returned. Empty when the schema is behind, nothing matches or the read fails:
/// recall never fails for them.
pub async fn matching(db: &OrgDb, vaults: &[RecordId], names: &std::collections::HashMap<String, String>, query: &str) -> Vec<Value> {
    if !enabled(db) || vaults.is_empty() {
        return Vec::new();
    }
    match matching_inner(db, vaults, names, query).await {
        Ok(found) => found,
        Err(e) => {
            tracing::warn!(error = %e.message, "recall: reading saved answers failed; returning none");
            Vec::new()
        }
    }
}

async fn matching_inner(db: &OrgDb, vaults: &[RecordId], names: &std::collections::HashMap<String, String>, query: &str) -> AppResult<Vec<Value>> {
    let terms = crate::cache::search::search_terms(query);
    if terms.is_empty() {
        return Ok(Vec::new());
    }
    let any: Vec<RecordId> = store::answers::ANY_LIVE.on(db).bind(("vaults", vaults.to_vec())).await?.take(0)?;
    if any.is_empty() {
        return Ok(Vec::new());
    }
    #[derive(Deserialize, SurrealValue)]
    struct Hit {
        id: RecordId,
        #[serde(default)]
        #[surreal(default)]
        score: f64,
    }
    let mut per_term: Vec<Vec<(String, f64)>> = Vec::with_capacity(terms.len());
    for term in &terms {
        let hits: Vec<Hit> = store::answers::MATCH_TERM
            .on(db)
            .bind(("term", term.clone()))
            .bind(("vaults", vaults.to_vec()))
            .bind(("limit", 20i64))
            .await?
            .take(0)?;
        per_term.push(hits.into_iter().map(|h| (h.id.to_string(), h.score)).collect());
    }
    // an answer must match at least half the query's terms
    let need = terms.len().div_ceil(2);
    let ranked: Vec<String> = crate::cache::search::rank_term_hits(per_term.clone(), 20)
        .into_iter()
        .filter(|id| per_term.iter().filter(|l| l.iter().any(|(k, _)| k == id)).count() >= need)
        .take(RECALL_LIMIT)
        .collect();
    if ranked.is_empty() {
        return Ok(Vec::new());
    }
    let ids: Vec<RecordId> = ranked.iter().filter_map(|k| crate::rid::parse(k).ok()).collect();
    let mut rows: Vec<Row> = store::answers::BY_IDS.on(db).bind(("ids", ids)).await?.take(0)?;
    rows.sort_by_key(|r| ranked.iter().position(|k| *k == r.id.to_string()).unwrap_or(usize::MAX));
    Ok(rows
        .into_iter()
        .map(|r| {
            let vault = r.vault.to_string();
            json!({
                "id": r.id.to_string(),
                "question": r.question,
                "answer": r.answer.chars().take(RECALL_ANSWER_CHARS).collect::<String>(),
                "vault": vault,
                "vault_name": names.get(&vault).cloned().unwrap_or_default(),
                "cited": r.cited.iter().map(RecordId::to_string).collect::<Vec<_>>(),
                "saved_at": r.created_at,
                "evidence": false,
            })
        })
        .collect())
}

/// The note that rides with recall's `saved_answers`.
pub const RECALL_NOTE: &str = "Earlier answers kept for reference. They are not facts and not evidence: check the cited memories before relying on one.";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn citations_must_be_memory_ids_and_are_deduplicated() {
        assert!(parse_cited(&[]).is_err(), "no citation");
        assert!(parse_cited(&["person:abc".into()]).is_err(), "an entity is not a memory");
        assert!(parse_cited(&["not an id".into()]).is_err());
        let ok = parse_cited(&["memory:a".into(), "memory:b".into(), "memory:a".into()]).unwrap();
        assert_eq!(ok.len(), 2);
        let many: Vec<String> = (0..=MAX_CITED).map(|i| format!("memory:m{i}")).collect();
        assert!(parse_cited(&many).is_err(), "more than {MAX_CITED}");
    }

    #[test]
    fn text_is_trimmed_bounded_and_redacted() {
        assert!(text("question", "   ", 10).is_err());
        assert!(text("question", &"x".repeat(11), 10).is_err());
        assert_eq!(text("question", "  hello  ", 10).unwrap(), "hello");
        let secret = text("answer", "key ghp_Ab1Cd2Ef3GAb1Cd2Ef3GAb1Cd2Ef3GAb1Cd2", 100).unwrap();
        assert!(!secret.contains("ghp_Ab1"), "{secret}");
    }
}
