//! Saved answers: `answer_save` and `answer_delete` (both mutating, scope `memory:write`). Neither is
//! offered to the in-app chat model (`chat::service::chat_may_call`): a model's own answer stored as a
//! fact is exactly what that guard exists to stop, and a saved answer is a separate record that is never a
//! fact (`crate::answers`). Recall returns the matching ones in its own field.

use std::collections::HashMap;
use std::sync::Arc;

use serde_json::json;

use super::{bad_args, parse_opt_rid, parse_rid, register, to_tool_value, ToolSpec};

#[derive(serde::Deserialize)]
struct SaveArgs {
    question: String,
    answer: String,
    memory_ids: Vec<String>,
    #[serde(default)]
    vault_id: Option<String>,
}

#[derive(serde::Deserialize)]
struct DeleteArgs {
    answer_id: String,
}

pub(super) fn register_all(registry: &mut HashMap<&'static str, ToolSpec>) {
    register(
        registry,
        "answer_save",
        json!({
            "type": "object",
            "properties": {
                "question": {"type": "string", "description": "the question the answer is for, in the words someone would ask it again; recall finds saved answers by this text alone"},
                "answer": {"type": "string", "description": "the answer to keep"},
                "memory_ids": {"type": "array", "items": {"type": "string"}, "minItems": 1, "maxItems": crate::answers::MAX_CITED, "description": "the memories the answer rests on (their ids, as recall returns them): at least one, and every one must be a memory in the target space"},
                "vault_id": {"type": "string", "description": "keep it in this vault instead of your personal one (a vault id or its name, e.g. \"Acme\")"},
            },
            "required": ["question", "answer", "memory_ids"],
        }),
        Arc::new(|state, owner, args| {
            Box::pin(async move {
                let a: SaveArgs = match serde_json::from_value(args) {
                    Ok(a) => a,
                    Err(e) => return Ok(bad_args(e)),
                };
                let vault_id = match parse_opt_rid("vault_id", &a.vault_id) {
                    Ok(v) => v,
                    Err(e) => return Ok(e),
                };
                Ok(to_tool_value(crate::answers::save(&state.db, owner, vault_id.as_ref(), &a.question, &a.answer, &a.memory_ids).await))
            })
        }),
    );

    register(
        registry,
        "answer_delete",
        json!({"type": "object", "properties": {"answer_id": {"type": "string", "description": "a saved answer's id, as recall's `saved_answers` returns it"}}, "required": ["answer_id"]}),
        Arc::new(|state, owner, args| {
            Box::pin(async move {
                let a: DeleteArgs = match serde_json::from_value(args) {
                    Ok(a) => a,
                    Err(e) => return Ok(bad_args(e)),
                };
                let id = match parse_rid("answer_id", &a.answer_id) {
                    Ok(v) => v,
                    Err(e) => return Ok(e),
                };
                Ok(to_tool_value(crate::answers::delete(&state.db, owner, &id).await.map(|()| json!({ "deleted": true }))))
            })
        }),
    );
}
