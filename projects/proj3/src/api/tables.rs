use std::sync::Arc;

use axum::extract::{Path, State};
use axum::Json;
use uuid::Uuid;

use super::error::{ApiError, ApiJson};
use super::models::{ShallowTable, TableSchema};
use super::AppState;
use crate::data::Schema;
use crate::metastore::{Metastore, MetastoreError, TableId};

pub async fn list_tables(State(state): State<Arc<AppState>>) -> Json<Vec<ShallowTable>> {
    let ms = state.engine.metastore.lock().unwrap();
    let mut tables: Vec<ShallowTable> = ms
        .tables()
        .map(|t| ShallowTable {
            table_id: t.id,
            name: t.name.clone(),
        })
        .collect();
    tables.sort_by(|a, b| a.name.cmp(&b.name));
    Json(tables)
}

pub async fn get_table(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<TableSchema>, ApiError> {
    let id = parse_table_id(&id)?;
    let ms = state.engine.metastore.lock().unwrap();
    let table = ms.get(id).ok_or_else(|| not_found(id))?;
    Ok(Json(TableSchema {
        name: table.name.clone(),
        columns: table.schema.fields().to_vec(),
    }))
}

pub async fn create_table(
    State(state): State<Arc<AppState>>,
    ApiJson(req): ApiJson<TableSchema>,
) -> Result<Json<TableId>, ApiError> {
    let id = with_metastore(state, move |ms| {
        ms.create_table(&req.name, Schema::new(req.columns))
    })
    .await?;
    Ok(Json(id))
}

pub async fn delete_table(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<(), ApiError> {
    let id = parse_table_id(&id)?;
    Ok(state.engine.delete_table(id).await?)
}

async fn with_metastore<T: Send + 'static>(
    state: Arc<AppState>,
    f: impl FnOnce(&mut Metastore) -> Result<T, MetastoreError> + Send + 'static,
) -> Result<T, ApiError> {
    tokio::task::spawn_blocking(move || f(&mut state.engine.metastore.lock().unwrap()))
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))?
        .map_err(ApiError::from)
}

fn parse_table_id(raw: &str) -> Result<TableId, ApiError> {
    Uuid::parse_str(raw).map_err(|_| ApiError::NotFound(format!("table {raw} does not exist")))
}

fn not_found(id: TableId) -> ApiError {
    MetastoreError::TableNotFound(id).into()
}
