pub mod error;
pub mod models;
pub mod queries;
pub mod tables;

use std::sync::Arc;
use std::time::Instant;

use axum::extract::State;
use axum::routing::get;
use axum::{Json, Router};

use crate::metastore::Metastore;
use crate::query::Engine;
use models::SystemInformation;

pub const INTERFACE_VERSION: &str = "1.0.1";

pub struct AppState {
    pub engine: Arc<Engine>,
    pub started: Instant,
}

impl AppState {
    pub fn new(metastore: Metastore, compaction_factor: u64) -> std::io::Result<Arc<Self>> {
        Ok(Arc::new(Self {
            engine: Engine::new(metastore, compaction_factor)?,
            started: Instant::now(),
        }))
    }
}

pub fn router(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/system/info", get(system_info))
        .route("/tables", get(tables::list_tables))
        .route("/table", axum::routing::put(tables::create_table))
        .route(
            "/table/{table_id}",
            get(tables::get_table).delete(tables::delete_table),
        )
        .route("/query", axum::routing::post(queries::submit_query))
        .route("/queries", get(queries::list_queries))
        .route("/query/{query_id}", get(queries::get_query))
        .route("/error/{query_id}", get(queries::get_error))
        .route("/result/{query_id}", get(queries::get_result))
        .with_state(state)
}

async fn system_info(State(state): State<Arc<AppState>>) -> Json<SystemInformation> {
    Json(SystemInformation {
        interface_version: INTERFACE_VERSION,
        version: env!("CARGO_PKG_VERSION"),
        author: "phalat",
        uptime: state.started.elapsed().as_secs(),
    })
}
