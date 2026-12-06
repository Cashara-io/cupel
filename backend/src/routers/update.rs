//! Self-update check/trigger -- reads/writes files in
//! `settings.update_status_dir` rather than running `git`/`docker` itself.
//! The privileged work (git, docker) happens in the separate `updater`
//! service, never in this web-facing process.
//!
//! Not configured (the directory doesn't exist) is a normal, expected
//! state, surfaced as `{"configured": false}` rather than an error.

use std::path::PathBuf;

use axum::{
    extract::State,
    routing::{get, post},
    Json, Router,
};
use serde::Serialize;
use serde_json::{json, Value};

use crate::error::{AppError, AppResult, ErrorCode};
use crate::models_user::User;
use crate::state::AppState;

/// Documents the body of `GET /update/status`. The handler merges the on-disk
/// `status.json` written by `scripts/auto-update.sh` verbatim, so every field
/// except `configured` is absent when the updater is not configured.
#[derive(Serialize, utoipa::ToSchema)]
#[allow(dead_code)] // schema only: the handler passes the file's JSON through
struct UpdateStatus {
    configured: bool,
    current_version: Option<String>,
    latest_version: Option<String>,
    update_available: Option<bool>,
    checked_at: Option<String>,
    applying: Option<bool>,
    error: Option<String>,
    /// While `applying`: what the updater is waiting on (e.g. a slow first boot it keeps retrying).
    progress: Option<String>,
}

/// Body of `POST /update/request` and `/update/check`.
#[derive(Serialize, utoipa::ToSchema)]
#[allow(dead_code)] // schema only: built with json! to keep the wire shape in one place
struct UpdateAck {
    configured: bool,
    /// Present only when the updater is configured.
    requested: Option<bool>,
}

/// `GET /settings/backups`: what the backup service last reported. Everything but `reporting` is
/// absent until it has written its status file.
#[derive(Serialize, Default, serde::Deserialize, utoipa::ToSchema)]
pub struct BackupStatus {
    /// `false`: no status file to read (the backup service is not running, or this server's compose
    /// file predates the status volume). The other fields are then absent.
    #[serde(default)]
    reporting: bool,
    /// When the backup service last started.
    #[serde(default)]
    started_at: Option<String>,
    /// When the last backup that worked finished, its name in the backup volume and its size.
    #[serde(default)]
    last_ok_at: Option<String>,
    #[serde(default)]
    last_ok_name: Option<String>,
    #[serde(default)]
    last_ok_kb: Option<u64>,
    /// When a backup last failed. Later than `last_ok_at` means the newest attempt failed.
    #[serde(default)]
    last_failed_at: Option<String>,
    /// How many backups the volume holds now.
    #[serde(default)]
    kept: Option<u64>,
    /// Where the encryption key is held: `env` (BACKUP_ENCRYPTION_KEY in .env) or `volume` (generated
    /// into the backup volume, beside the backups).
    #[serde(default)]
    key: Option<String>,
    /// The time zone the nightly 03:00 run uses.
    #[serde(default)]
    tz: Option<String>,
    #[serde(default)]
    keep_daily: Option<u64>,
    #[serde(default)]
    keep_weekly: Option<u64>,
}

/// The status file as the API reports it; unreadable or malformed is "not reporting", not an error.
fn read_backup_status(dir: &std::path::Path) -> BackupStatus {
    let parsed = std::fs::read_to_string(dir.join("status.json")).ok().and_then(|text| serde_json::from_str::<BackupStatus>(&text).ok());
    match parsed {
        Some(status) => BackupStatus { reporting: true, ..status },
        None => BackupStatus::default(),
    }
}

#[utoipa::path(
    operation_id = "getBackupStatus",
    get,
    path = "/api/settings/backups",
    tag = "update",
    summary = "Backup status",
    description = "Instance admins. What the backup service last wrote to its status file: when the last backup worked or failed, how many are kept and where the key is held. Never the backups or the key.",
    responses((status = 200, body = BackupStatus), (status = "default", description = "Error", body = crate::openapi::Problem, content_type = "application/problem+json")),
    security(("cookie" = []), ("bearer" = [])),
)]
async fn get_backup_status(State(state): State<AppState>, user: User) -> AppResult<Json<BackupStatus>> {
    require_admin(&state, &user, "see the backups").await?;
    Ok(Json(read_backup_status(std::path::Path::new(&state.settings.backup_status_dir))))
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/settings/backups", get(get_backup_status))
        .route("/update/status", get(get_status))
        .route("/update/request", post(request_update))
        .route("/update/check", post(check_now))
}

fn status_dir(state: &AppState) -> PathBuf {
    PathBuf::from(&state.settings.update_status_dir)
}

/// Merges the on-disk status JSON into `{"configured": true, ...}`.
fn merge_status(data: Value) -> Value {
    let mut merged = json!({ "configured": true });
    if let (Some(obj), Some(data_obj)) = (merged.as_object_mut(), data.as_object()) {
        for (k, v) in data_obj {
            obj.insert(k.clone(), v.clone());
        }
    }
    merged
}

#[utoipa::path(
    operation_id = "getUpdateStatus",
    get,
    path = "/api/update/status",
    tag = "update",
    summary = "Updater status",
    responses((status = 200, body = UpdateStatus), (status = "default", description = "Error", body = crate::openapi::Problem, content_type = "application/problem+json")),
    security(("cookie" = []), ("bearer" = [])),
)]
async fn get_status(State(state): State<AppState>, _user: User) -> AppResult<Json<Value>> {
    let status_file = status_dir(&state).join("status.json");
    if !status_file.exists() {
        return Ok(Json(json!({ "configured": false })));
    }

    let text = match std::fs::read_to_string(&status_file) {
        Ok(t) => t,
        Err(_) => return Ok(Json(json!({ "configured": false }))),
    };
    let data: Value = match serde_json::from_str(&text) {
        Ok(v) => v,
        Err(_) => return Ok(Json(json!({ "configured": false }))),
    };

    Ok(Json(merge_status(data)))
}

/// Drops a marker file for `scripts/auto-update.sh` (run every 20s by the
/// `updater` service) -- acted on at its next run, not instantly.
fn drop_marker(state: &AppState, name: &str) -> AppResult<Json<Value>> {
    let dir = status_dir(state);
    if !dir.exists() {
        return Ok(Json(json!({ "configured": false })));
    }
    std::fs::File::create(dir.join(name)).map_err(|e| crate::error::AppError::internal(e.to_string()))?;
    Ok(Json(json!({ "configured": true, "requested": true })))
}

/// The updater restarts the stack and moves data: instance admins only. `what` completes
/// "Only an instance admin can ...". Shared with the HTTPS routes, which ask the same updater.
pub(crate) async fn require_admin(state: &AppState, user: &User, what: &str) -> AppResult<()> {
    if crate::authz::is_admin(&state.control, user).await? {
        Ok(())
    } else {
        Err(AppError::coded(ErrorCode::AuthForbidden, format!("Only an instance admin can {what}.")))
    }
}

/// "Update now": apply the newest release.
#[utoipa::path(
    operation_id = "requestUpdate",
    post,
    path = "/api/update/request",
    tag = "update",
    summary = "Ask the updater to update",
    responses((status = 200, body = UpdateAck), (status = "default", description = "Error", body = crate::openapi::Problem, content_type = "application/problem+json")),
    security(("cookie" = []), ("bearer" = [])),
)]
async fn request_update(State(state): State<AppState>, user: User) -> AppResult<Json<Value>> {
    require_admin(&state, &user, "update this server").await?;
    let out = drop_marker(&state, "requested")?;
    if out.0["configured"] == true {
        crate::audit::record_as_caller(&state.control, &user.id, "server.update", "", "ok").await;
    }
    Ok(out)
}

/// "Check now": ask GitHub for the newest release without waiting for the
/// 10-minute throttle.
#[utoipa::path(
    operation_id = "checkForUpdate",
    post,
    path = "/api/update/check",
    tag = "update",
    summary = "Ask the updater to check now",
    responses((status = 200, body = UpdateAck), (status = "default", description = "Error", body = crate::openapi::Problem, content_type = "application/problem+json")),
    security(("cookie" = []), ("bearer" = [])),
)]
async fn check_now(State(state): State<AppState>, user: User) -> AppResult<Json<Value>> {
    require_admin(&state, &user, "update this server").await?;
    drop_marker(&state, "check")
}

#[derive(utoipa::OpenApi)]
#[openapi(paths(
    get_status,
    get_backup_status,
    request_update,
    check_now,
))]
pub struct Doc;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merge_status_adds_configured_true_alongside_data() {
        let merged = merge_status(json!({
            "current_version": "v1.0.0",
            "latest_version": "v1.1.0",
            "update_available": true,
            "checked_at": "now"
        }));
        assert_eq!(merged["configured"], json!(true));
        assert_eq!(merged["current_version"], json!("v1.0.0"));
        assert_eq!(merged["update_available"], json!(true));
    }

    #[test]
    fn backup_status_is_not_reporting_without_a_readable_file() {
        let dir = std::env::temp_dir().join(format!("eunomia-backup-status-{}", uuid::Uuid::new_v4().simple()));
        assert!(!read_backup_status(&dir).reporting, "no directory");
        std::fs::create_dir_all(&dir).unwrap();
        assert!(!read_backup_status(&dir).reporting, "no file");
        std::fs::write(dir.join("status.json"), "{ half a file").unwrap();
        assert!(!read_backup_status(&dir).reporting, "a file cut off mid-write");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn backup_status_reads_what_the_service_wrote() {
        let dir = std::env::temp_dir().join(format!("eunomia-backup-status-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        // the line eunomia-backup.sh writes, with a field this build does not know
        std::fs::write(
            dir.join("status.json"),
            r#"{"started_at":"2026-12-01T00:00:00Z","last_ok_at":"2026-12-06T03:00:09Z","last_ok_name":"daily-20261206T030001Z","last_ok_kb":412,"last_failed_at":null,"kept":15,"key":"volume","tz":"Australia/Melbourne","keep_daily":14,"keep_weekly":8,"later":1}"#,
        )
        .unwrap();
        let status = read_backup_status(&dir);
        assert!(status.reporting);
        assert_eq!(status.last_ok_at.as_deref(), Some("2026-12-06T03:00:09Z"));
        assert_eq!((status.last_ok_kb, status.kept, status.last_failed_at), (Some(412), Some(15), None));
        assert_eq!(status.key.as_deref(), Some("volume"));
        // before the first backup: started, nothing else
        std::fs::write(dir.join("status.json"), r#"{"started_at":"2026-12-01T00:00:00Z","last_ok_at":null,"last_ok_name":null,"last_ok_kb":null,"last_failed_at":null,"kept":0,"key":"env","tz":"UTC","keep_daily":14,"keep_weekly":8}"#).unwrap();
        let status = read_backup_status(&dir);
        assert!(status.reporting && status.last_ok_at.is_none() && status.kept == Some(0));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn merge_status_with_empty_object_is_just_configured() {
        let merged = merge_status(json!({}));
        assert_eq!(merged, json!({ "configured": true }));
    }
}
