//! Entities: search, get, graph, neighbourhood (read-only), relate, update, delete and merge.
//! Part of the tool registry (see `registry/mod.rs`); one `register` call per tool.

use std::collections::HashMap;
use std::sync::Arc;

use serde_json::json;

use super::{register, bad_args, parse_rid, parse_opt_rid, parse_vault_ids, to_tool_value, vault_ids_schema, ToolSpec};
use super::kind_schema;
use crate::entities::neighbourhood;
use crate::entities::tools as entities_tools;

pub(super) fn register_all(registry: &mut HashMap<&'static str, ToolSpec>) {
    // -- entities::tools (read-only + mutating) ------------------------------

    #[derive(serde::Deserialize, Default)]
    struct EntitiesSearchArgs {
        query: String,
        #[serde(default)]
        kind: Option<String>,
        #[serde(default = "default_entities_search_limit")]
        limit: usize,
        #[serde(default)]
        offset: usize,
        #[serde(default)]
        vault_id: Option<String>,
        #[serde(default)]
        vault_ids: Option<Vec<String>>,
    }
    fn default_entities_search_limit() -> usize {
        50
    }

    register(
        registry,
        "entities_search",
        json!({
            "type": "object",
            "properties": {
                "query": {"type": "string"},
                "kind": kind_schema(),
                "limit": {"type": "integer"},
                "offset": {"type": "integer"},
                "vault_id": {"type": "string", "description": "search just this vault (a vault id or its name, e.g. \"Acme\"); omit to search your personal vault and every org vault you belong to"},
                "vault_ids": vault_ids_schema(),
            },
            "required": ["query"],
        }),
        Arc::new(|state, owner, args| {
            Box::pin(async move {
                let a: EntitiesSearchArgs = match serde_json::from_value(args) {
                    Ok(a) => a,
                    Err(e) => return Ok(bad_args(e)),
                };
                let vaults = match parse_vault_ids(&a.vault_id, &a.vault_ids) {
                    Ok(v) => v,
                    Err(e) => return Ok(e),
                };
                let result = entities_tools::entities_search(
                    &state.db,
                    owner,
                    &a.query,
                    a.kind.as_deref(),
                    a.limit,
                    a.offset,
                    &vaults,
                )
                .await;
                Ok(to_tool_value(result))
            })
        }),
    );

    #[derive(serde::Deserialize, Default)]
    struct EntityTypesArgs {
        #[serde(default)]
        vault_id: Option<String>,
        #[serde(default)]
        vault_ids: Option<Vec<String>>,
    }

    register(
        registry,
        "entity_types",
        json!({
            "type": "object",
            "properties": {
                "vault_id": {"type": "string", "description": "list the custom kinds of just this vault (a vault id or its name); omit for your personal vault and every org vault you belong to"},
                "vault_ids": vault_ids_schema(),
            },
        }),
        Arc::new(|state, owner, args| {
            Box::pin(async move {
                let a: EntityTypesArgs = match serde_json::from_value(args) {
                    Ok(a) => a,
                    Err(e) => return Ok(bad_args(e)),
                };
                let vaults = match parse_vault_ids(&a.vault_id, &a.vault_ids) {
                    Ok(v) => v,
                    Err(e) => return Ok(e),
                };
                Ok(to_tool_value(entities_tools::entity_types(&state.db, owner, &vaults).await))
            })
        }),
    );

    /// `entities_get`'s own arguments (the `get` tool keeps the shared `IdArgs`).
    #[derive(serde::Deserialize)]
    struct EntitiesGetArgs {
        id: String,
        #[serde(default)]
        run_id: Option<String>,
    }

    register(
        registry,
        "entities_get",
        json!({
            "type": "object",
            "properties": {
                "id": {"type": "string"},
                "run_id": {"type": "string", "description": "the `run_id` of the `dream` you are tidying with: read the entity as part of it. Reads as usual and adds nothing to the run; refused if the dream is not open for you in this entity's space"},
            },
            "required": ["id"],
        }),
        Arc::new(|state, owner, args| {
            Box::pin(async move {
                let a: EntitiesGetArgs = match serde_json::from_value(args) {
                    Ok(a) => a,
                    Err(e) => return Ok(bad_args(e)),
                };
                let rid = match parse_rid("id", &a.id) {
                    Ok(r) => r,
                    Err(e) => return Ok(e),
                };
                // run_id present: this read is the agent's own tidying, not the person's use of the entity, so it
                // records no heat (#275: whichever of the two issues merges second makes the heat call check this)
                let run = match &a.run_id {
                    Some(run_id) => match crate::dream::require_open(&state.db, owner, run_id).await {
                        Ok(run) => Some(run),
                        Err(e) => return Ok(e.to_tool_value()),
                    },
                    None => None,
                };
                if let Some(run) = &run {
                    match crate::entities::service::vault_of(&state.db, &rid).await {
                        Ok(Some(v)) if v == run.vault => {}
                        Ok(_) => return Ok(crate::dream::unavailable().to_tool_value()),
                        Err(e) => return Ok(e.to_tool_value()),
                    }
                }
                match entities_tools::entities_get(&state.db, &state.control, owner, &rid).await {
                    Ok(Some(entity)) => {
                        // opened: a use of it (only here, never in the loader the access checks share)
                        if run.is_none() {
                            crate::heat::note_entity_opened(&state.db, owner, &rid);
                        }
                        Ok(serde_json::to_value(entity).unwrap_or_else(|e| json!({ "error": e.to_string() })))
                    }
                    Ok(None) => Ok(crate::error::AppError::coded(crate::error::ErrorCode::EntityNotFound, "not found").to_tool_value()),
                    Err(e) => Ok(e.to_tool_value()),
                }
            })
        }),
    );

    #[derive(serde::Deserialize, Default)]
    struct EntitiesGraphArgs {
        #[serde(default)]
        kinds: Option<Vec<String>>,
        #[serde(default)]
        vault_id: Option<String>,
    }

    register(
        registry,
        "entities_graph",
        json!({
            "type": "object",
            "properties": {
                "kinds": {
                    "type": "array",
                    "items": kind_schema(),
                    "description": "restrict to these entity kinds (e.g. just the code kinds, or a custom kind); omit for the full graph",
                },
                "vault_id": {"type": "string", "description": "use this vault instead of your personal one (a vault id or its name, e.g. \"Acme\")"},
            },
        }),
        Arc::new(|state, owner, args| {
            Box::pin(async move {
                let a: EntitiesGraphArgs = match serde_json::from_value(args) {
                    Ok(a) => a,
                    Err(e) => return Ok(bad_args(e)),
                };
                let vault_id = match parse_opt_rid("vault_id", &a.vault_id) {
                    Ok(v) => v,
                    Err(e) => return Ok(e),
                };
                let result = entities_tools::entities_graph(&state.db, &state.control, owner, a.kinds.as_deref(), vault_id.as_ref()).await;
                Ok(to_tool_value(result))
            })
        }),
    );

    #[derive(serde::Deserialize)]
    struct NeighbourhoodArgs {
        entity_id: String,
        #[serde(default)]
        depth: Option<i64>,
        #[serde(default)]
        vault_id: Option<String>,
    }

    register(
        registry,
        "entities_neighbourhood",
        json!({
            "type": "object",
            "properties": {
                "entity_id": {"type": "string", "description": "the entity to start from (an id from `entities_search`)"},
                "depth": {"type": "integer", "minimum": 1, "maximum": neighbourhood::MAX_DEPTH, "description": format!("how many relations out to follow, in both directions (default {}, at most {})", neighbourhood::DEFAULT_DEPTH, neighbourhood::MAX_DEPTH)},
                "vault_id": {"type": "string", "description": "the vault the entity must be in (a vault id or its name); omit to use the entity's own vault"},
            },
            "required": ["entity_id"],
        }),
        Arc::new(|state, owner, args| {
            Box::pin(async move {
                let a: NeighbourhoodArgs = match serde_json::from_value(args) {
                    Ok(a) => a,
                    Err(e) => return Ok(bad_args(e)),
                };
                let rid = match parse_rid("entity_id", &a.entity_id) {
                    Ok(v) => v,
                    Err(e) => return Ok(e),
                };
                let vault_id = match parse_opt_rid("vault_id", &a.vault_id) {
                    Ok(v) => v,
                    Err(e) => return Ok(e),
                };
                Ok(to_tool_value(neighbourhood::neighbourhood(&state.db, owner, &rid, a.depth, vault_id.as_ref()).await))
            })
        }),
    );

    #[derive(serde::Deserialize)]
    struct EntityRelateArgs {
        from_id: String,
        label: String,
        to_id: String,
        #[serde(default)]
        reason: Option<String>,
        #[serde(default)]
        run_id: Option<String>,
    }

    register(
        registry,
        "entity_relate",
        json!({
            "type": "object",
            "properties": {
                "from_id": {"type": "string", "description": "the entity the link starts from, e.g. the truck"},
                "label": {"type": "string", "description": "lowercase words joined by _, read from_id label to_id, e.g. carries, supplied_by, ordered_by"},
                "to_id": {"type": "string", "description": "the entity it points to, e.g. the order"},
                "reason": {"type": "string", "description": "why they are linked, in one sentence; saved once as a fact on from_id; retries restore a missing reason. Not allowed with `run_id`"},
                "run_id": {"type": "string", "description": "the `run_id` of the `dream` you are tidying with: the new link is recorded in it so it can be undone together with the rest. Refused with `reason`, if the dream is not open for you in these entities' space, and past 50 changes"},
            },
            "required": ["from_id", "label", "to_id"],
        }),
        Arc::new(|state, owner, args| {
            Box::pin(async move {
                let a: EntityRelateArgs = match serde_json::from_value(args) {
                    Ok(a) => a,
                    Err(e) => return Ok(bad_args(e)),
                };
                let from_id = match parse_rid("from_id", &a.from_id) {
                    Ok(v) => v,
                    Err(e) => return Ok(e),
                };
                let to_id = match parse_rid("to_id", &a.to_id) {
                    Ok(v) => v,
                    Err(e) => return Ok(e),
                };
                // run_id present: the link is part of a dream (nothing here records heat; #275 skips this call)
                let result = match &a.run_id {
                    Some(run_id) => match crate::dream::parse_run(run_id) {
                        Ok(run) => entities_tools::entity_relate_in_run(&state.db, owner, &run, &from_id, &to_id, &a.label, a.reason.as_deref()).await,
                        Err(e) => Err(e),
                    },
                    None => entities_tools::entity_relate(&state.db, owner, &from_id, &to_id, &a.label, a.reason.as_deref()).await,
                };
                // linking uses both ends (the access checks inside the call add none); never for a dream's own link
                if result.is_ok() && a.run_id.is_none() {
                    crate::heat::note_entities_linked(&state.db, owner, &from_id, &to_id);
                }
                Ok(to_tool_value(result))
            })
        }),
    );

    #[derive(serde::Deserialize)]
    struct EntityUpdateArgs {
        entity_id: String,
        #[serde(default)]
        name: Option<String>,
        #[serde(default)]
        aliases: Option<Vec<String>>,
        #[serde(default)]
        summary: Option<String>,
        #[serde(default)]
        run_id: Option<String>,
    }

    register(
        registry,
        "entity_update",
        json!({
            "type": "object",
            "properties": {
                "entity_id": {"type": "string"},
                "name": {"type": "string"},
                "aliases": {"type": "array", "items": {"type": "string"}},
                "summary": {"type": "string"},
                "run_id": {"type": "string", "description": "the `run_id` of the `dream` you are tidying with: each field this changes is recorded in it, with its previous value, so it can be undone with the rest. Refused if the dream is not open for you in this entity's space, and past 50 changes"},
            },
            "required": ["entity_id"],
        }),
        Arc::new(|state, owner, args| {
            Box::pin(async move {
                let a: EntityUpdateArgs = match serde_json::from_value(args) {
                    Ok(a) => a,
                    Err(e) => return Ok(bad_args(e)),
                };
                let rid = match parse_rid("entity_id", &a.entity_id) {
                    Ok(v) => v,
                    Err(e) => return Ok(e),
                };
                // run_id present: the edit is part of a dream (nothing here records heat; #275 skips this call)
                let result = match &a.run_id {
                    Some(run_id) => match crate::dream::parse_run(run_id) {
                        Ok(run) => entities_tools::entity_update_in_run(&state.db, owner, &run, &rid, a.name.as_deref(), a.aliases, a.summary.as_deref()).await,
                        Err(e) => Err(e),
                    },
                    None => entities_tools::entity_update(&state.db, owner, &rid, a.name.as_deref(), a.aliases, a.summary.as_deref()).await,
                };
                Ok(to_tool_value(result.and_then(|e| e.ok_or_else(|| crate::error::AppError::coded(crate::error::ErrorCode::EntityNotFound, "entity not found")))))
            })
        }),
    );

    #[derive(serde::Deserialize)]
    struct EntityIdArgs {
        entity_id: String,
    }

    register(
        registry,
        "entity_delete",
        json!({"type": "object", "properties": {"entity_id": {"type": "string"}}, "required": ["entity_id"]}),
        Arc::new(|state, owner, args| {
            Box::pin(async move {
                let a: EntityIdArgs = match serde_json::from_value(args) {
                    Ok(a) => a,
                    Err(e) => return Ok(bad_args(e)),
                };
                let rid = match parse_rid("entity_id", &a.entity_id) {
                    Ok(v) => v,
                    Err(e) => return Ok(e),
                };
                let result = entities_tools::entity_delete(&state.db, owner, &rid).await;
                Ok(to_tool_value(result.map(|deleted| json!({ "deleted": deleted }))))
            })
        }),
    );

    #[derive(serde::Deserialize)]
    struct EntityMergeArgs {
        winner_id: String,
        loser_id: String,
        /// Declared only so the call can be refused: an undeclared field would be dropped and the merge would go ahead.
        #[serde(default)]
        run_id: Option<String>,
    }

    register(
        registry,
        "entity_merge",
        json!({
            "type": "object",
            "properties": {
                "winner_id": {"type": "string", "description": "the entity to keep"},
                "loser_id": {"type": "string", "description": "the duplicate to merge in and delete"},
                "run_id": {"type": "string", "description": "not allowed: a merge cannot be undone, so it is never part of a dream. Omit it"},
            },
            "required": ["winner_id", "loser_id"],
        }),
        Arc::new(|state, owner, args| {
            Box::pin(async move {
                let a: EntityMergeArgs = match serde_json::from_value(args) {
                    Ok(a) => a,
                    Err(e) => return Ok(bad_args(e)),
                };
                if a.run_id.is_some() {
                    return Ok(crate::error::AppError::bad_request(crate::dream::MERGE_REFUSAL).to_tool_value());
                }
                let winner_id = match parse_rid("winner_id", &a.winner_id) {
                    Ok(v) => v,
                    Err(e) => return Ok(e),
                };
                let loser_id = match parse_rid("loser_id", &a.loser_id) {
                    Ok(v) => v,
                    Err(e) => return Ok(e),
                };
                let result = entities_tools::entity_merge(&state.db, owner, &winner_id, &loser_id).await;
                Ok(to_tool_value(result))
            })
        }),
    );

    #[derive(serde::Deserialize)]
    struct DreamArgs {
        vault_id: String,
        #[serde(default)]
        focus: Option<String>,
        #[serde(default)]
        limit: Option<usize>,
    }

    register(
        registry,
        "dream",
        json!({
            "type": "object",
            "properties": {
                "vault_id": {"type": "string", "description": "the space to tidy (a vault id or its name)"},
                "focus": {"type": "string", "description": "an entity id: list only what involves it"},
                "limit": {"type": "integer", "minimum": 1, "maximum": crate::dream::MAX_LIMIT, "description": format!("most items to return (default {}, at most {})", crate::dream::DEFAULT_LIMIT, crate::dream::MAX_LIMIT)},
            },
            "required": ["vault_id"],
        }),
        Arc::new(|state, owner, args| {
            Box::pin(async move {
                let a: DreamArgs = match serde_json::from_value(args) {
                    Ok(a) => a,
                    Err(e) => return Ok(bad_args(e)),
                };
                let vault = match parse_rid("vault_id", &a.vault_id) {
                    Ok(v) => v,
                    Err(e) => return Ok(e),
                };
                let focus = match parse_opt_rid("focus", &a.focus) {
                    Ok(v) => v,
                    Err(e) => return Ok(e),
                };
                Ok(to_tool_value(crate::dream::dream(&state.db, owner, &vault, focus.as_ref(), a.limit).await))
            })
        }),
    );

    #[derive(serde::Deserialize)]
    struct DreamUndoArgs {
        vault_id: String,
        run_id: String,
    }

    register(
        registry,
        "dream_undo",
        json!({
            "type": "object",
            "properties": {
                "vault_id": {"type": "string", "description": "the space the dream was in (a vault id or its name)"},
                "run_id": {"type": "string", "description": "the `run_id` `dream` returned"},
            },
            "required": ["vault_id", "run_id"],
        }),
        Arc::new(|state, owner, args| {
            Box::pin(async move {
                let a: DreamUndoArgs = match serde_json::from_value(args) {
                    Ok(a) => a,
                    Err(e) => return Ok(bad_args(e)),
                };
                let vault = match parse_rid("vault_id", &a.vault_id) {
                    Ok(v) => v,
                    Err(e) => return Ok(e),
                };
                let run = match parse_rid("run_id", &a.run_id) {
                    Ok(v) => v,
                    Err(e) => return Ok(e),
                };
                Ok(to_tool_value(crate::dream::undo(&state.db, owner, &vault, &run).await))
            })
        }),
    );
}
