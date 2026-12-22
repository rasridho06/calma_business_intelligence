//! `GET /api/v1/health` — the liveness/readiness probe (`NFR-6`).

use axum::extract::State;
use axum::Json;
use serde::Serialize;

use crate::state::AppState;

/// The health payload of the spec: `{ status, db, version }`.
#[derive(Debug, Clone, Serialize)]
pub struct HealthResponse {
    /// `ok` when the process is up.
    pub status: String,
    /// `ok` or `error`, depending on the database probe.
    pub db: String,
    /// The semantic version of the binary.
    pub version: String,
}

/// Probe the API and the metadata store.
pub async fn health(State(state): State<AppState>) -> Json<HealthResponse> {
    let db = match state.store().ping().await {
        Ok(()) => "ok".to_string(),
        Err(err) => {
            tracing::warn!(error = %err, "health probe: database is not reachable");
            "error".to_string()
        }
    };

    Json(HealthResponse {
        status: "ok".to_string(),
        db,
        version: env!("CARGO_PKG_VERSION").to_string(),
    })
}
