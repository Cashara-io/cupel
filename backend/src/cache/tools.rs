//! `recall`/`reflect` tool-facing wrappers, owner-scoped.
//!
//! The tool registration lives in `tools::registry`. This module holds the logic
//! on top of `recall`/`reflect`: coercing a `[since, until]` JSON array into the
//! `(since, until)` tuple `cache::recall::recall` expects, and shaping the
//! `recall` response as `{"results": [...]}`.
//!

use serde_json::{json, Value};
use surrealdb::types::RecordId;

use crate::cache::recall::{self, MemoryType};
use crate::cache::reflect;
use crate::config::Settings;
use crate::pool::OrgDb;
use crate::error::{AppError, AppResult};

/// Why `semantic` is `"off"` in a recall result.
pub const SEMANTIC_OFF_NOTE: &str = "Search by meaning is off: no embedding model is set up (Settings, AI provider), \
so these results match on words and links only. A fact worded differently from the question may be missing; \
try the words it would use, or a person's or project's name.";

/// Coerces a 2-element `[since, until]` JSON array into a `(since, until)` tuple; any other length
/// is a 400 rather than a silently ignored range.
fn time_range_tuple(time_range: Option<&[String]>) -> AppResult<Option<(&str, &str)>> {
    match time_range {
        None => Ok(None),
        Some([since, until]) => Ok(Some((since.as_str(), until.as_str()))),
        Some(_) => Err(AppError::bad_request("time_range must be exactly two ISO 8601 dates: [since, until]")),
    }
}

#[allow(clippy::too_many_arguments)]
pub async fn recall_tool(
    db: &OrgDb,
    settings: &Settings,
    owner: &RecordId,
    query: &str,
    time_range: Option<&[String]>,
    limit: usize,
    max_tokens: Option<usize>,
    types: Option<&[MemoryType]>,
    vault_ids: &[RecordId],
    history: bool,
    personalise: bool,
) -> AppResult<Value> {
    let recalled =
        recall::recall_with(db, settings, owner, query, time_range_tuple(time_range)?, limit, max_tokens, types, vault_ids, history, personalise).await?;
    let mut out = json!({ "results": recalled.items });
    // saved answers (#274) ride beside the facts in a field of their own: matched on the question only,
    // never mixed into `results`, and the field is absent when there are none so a client that ignores
    // it sees the same shape
    let saved = crate::answers::matching(db, &recalled.searched, &recalled.space_names, query).await;
    if !saved.is_empty() {
        out["saved_answers"] = json!(saved);
        out["saved_answers_note"] = json!(crate::answers::RECALL_NOTE);
    }
    // only when the search could not finish, so a client that ignores it sees the same shape
    if !recalled.incomplete.is_empty() {
        out["incomplete"] = json!(recalled.incomplete);
    }
    // no embedding model: say so, so the agent can tell the person a paraphrase may have missed
    // (absent when search by meaning ran, the same shape as before)
    if !query.trim().is_empty() && !crate::embeddings::service::available(db, settings, owner).await {
        out["semantic"] = json!("off");
        out["semantic_note"] = json!(SEMANTIC_OFF_NOTE);
    }
    // a space that has piled up findings: two cheap queries over the searched spaces, never a failure of the recall
    match crate::dream::tidy_hint(db, owner, &recalled.searched).await {
        Ok(Some(hint)) => out["tidy_hint"] = json!(hint),
        Ok(None) => {}
        Err(e) => tracing::debug!(error = %e.message, "tidy hint failed"),
    }
    Ok(out)
}

pub async fn reflect_tool(
    db: &OrgDb,
    settings: &Settings,
    owner: &RecordId,
    query: &str,
    vault_ids: &[RecordId],
    limit: usize,
    personalise: bool,
) -> AppResult<Value> {
    reflect::reflect(db, settings, owner, query, vault_ids, limit, personalise).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn time_range_tuple_converts_two_element_array() {
        let v = vec!["2024-01-01".to_string(), "2024-02-01".to_string()];
        assert_eq!(time_range_tuple(Some(&v)).unwrap(), Some(("2024-01-01", "2024-02-01")));
    }

    #[test]
    fn time_range_tuple_is_none_when_absent_and_an_error_when_the_wrong_length() {
        assert_eq!(time_range_tuple(None).unwrap(), None);
        let one = vec!["2024-01-01".to_string()];
        assert!(time_range_tuple(Some(&one)).is_err());
    }
}
