//! Saved-answer REST surface: a space's list (for the space panel) and delete. Thin wrappers over
//! `answers`, the same functions the `answer_delete` tool calls. Saving is a tool only: the server
//! can verify an answer's citations only when the caller names them.

use axum::{
    extract::{Path, Query, State},
    routing::{delete, get},
    Json, Router,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::answers::{self, SavedAnswerOut};
use crate::error::{AppError, AppResult};
use crate::models_user::User;
use crate::state::AppState;

pub fn router() -> Router<AppState> {
    Router::new().route("/answers", get(list_answers)).route("/answers/{answer_id}", delete(delete_answer))
}

#[derive(Debug, Deserialize)]
struct ListQuery {
    vault_id: String,
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
struct AnswerList {
    results: Vec<SavedAnswerOut>,
}

#[utoipa::path(
    operation_id = "listSavedAnswers",
    get,
    path = "/api/answers",
    tag = "answers",
    summary = "The answers saved in a space",
    description = "Newest first, stale ones included. A saved answer is never a fact and never evidence.",
    params(("vault_id" = String, Query, description = "the space")),
    responses((status = 200, body = AnswerList), (status = "default", description = "Error", body = crate::openapi::Problem, content_type = "application/problem+json")),
    security(("cookie" = []), ("bearer" = [])),
)]
async fn list_answers(State(state): State<AppState>, user: User, Query(q): Query<ListQuery>) -> AppResult<Json<AnswerList>> {
    let state = state.org(&user.org).await?;
    let vault = crate::rid::parse(&q.vault_id).map_err(|_| AppError::bad_request("invalid vault_id"))?;
    Ok(Json(AnswerList { results: answers::list(&state.db, &user.id, &vault).await? }))
}

#[utoipa::path(
    operation_id = "deleteSavedAnswer",
    delete,
    path = "/api/answers/{answer_id}",
    tag = "answers",
    summary = "Delete a saved answer",
    params(("answer_id" = String, Path)),
    responses((status = 200, body = crate::openapi::DeletedBody), (status = "default", description = "Error", body = crate::openapi::Problem, content_type = "application/problem+json")),
    security(("cookie" = []), ("bearer" = [])),
)]
async fn delete_answer(State(state): State<AppState>, user: User, Path(answer_id): Path<String>) -> AppResult<Json<Value>> {
    let state = state.org(&user.org).await?;
    let id = crate::rid::parse(&answer_id).map_err(|_| AppError::coded(crate::error::ErrorCode::AnswerNotFound, "not found"))?;
    answers::delete(&state.db, &user.id, &id).await?;
    Ok(Json(json!({ "deleted": true })))
}

#[derive(utoipa::OpenApi)]
#[openapi(paths(list_answers, delete_answer))]
pub struct Doc;
