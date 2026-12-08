use std::sync::Arc;

use axum::body::{Body, Bytes};
use axum::extract::{Path, State};
use axum::http::header;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use tokio_stream::wrappers::ReceiverStream;
use uuid::Uuid;

use super::error::{ApiError, ApiJson, Problem, ProblemsBody};
use super::models::{ExecuteQueryRequest, QueryInfo, ShallowQuery};
use super::AppState;
use crate::query::result::write_json;
use crate::query::{QueryEntry, QueryId};

pub async fn submit_query(
    State(state): State<Arc<AppState>>,
    ApiJson(req): ApiJson<ExecuteQueryRequest>,
) -> Json<QueryId> {
    Json(state.engine.submit(req.query_definition))
}

pub async fn list_queries(State(state): State<Arc<AppState>>) -> Json<Vec<ShallowQuery>> {
    Json(
        state
            .engine
            .queries()
            .iter()
            .map(|q| ShallowQuery {
                query_id: q.id,
                status: q.status(),
            })
            .collect(),
    )
}

pub async fn get_query(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<QueryInfo>, ApiError> {
    let q = find(&state, &id)?;
    Ok(Json(QueryInfo {
        query_id: q.id,
        status: q.status(),
        is_result_available: q.is_result_available(),
        query_definition: q.definition.clone(),
    }))
}

pub async fn get_error(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<ProblemsBody>, ApiError> {
    let q = find(&state, &id)?;
    let problems = q
        .problems()
        .ok_or_else(|| ApiError::NotAvailable(format!("query {id} has not failed")))?;
    Ok(Json(ProblemsBody { problems }))
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GetQueryResultRequest {
    row_limit: Option<i64>,
    flush_result: Option<bool>,
}

pub async fn get_result(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let q = find(&state, &id)?;
    let req: GetQueryResultRequest = if body.is_empty() {
        GetQueryResultRequest::default()
    } else {
        serde_json::from_slice(&body).map_err(|e| {
            ApiError::BadRequest(vec![Problem::with_context("invalid request body", e.to_string())])
        })?
    };
    let row_limit = match req.row_limit {
        Some(l) if l < 0 => {
            return Err(ApiError::BadRequest(vec![Problem::new("rowLimit must not be negative")]));
        }
        l => l.map(|l| l as u64),
    };
    let file = q
        .result()
        .ok_or_else(|| ApiError::NotAvailable(format!("query {id} has no result available")))?;
    if req.flush_result == Some(true) {
        q.flush_result();
    }

    let (tx, rx) = tokio::sync::mpsc::channel::<Result<Bytes, std::io::Error>>(4);
    tokio::task::spawn_blocking(move || {
        let sent = write_json(&file, row_limit, |chunk| tx.blocking_send(Ok(chunk.into())).is_ok());
        if let Err(e) = sent {
            let _ = tx.blocking_send(Err(std::io::Error::other(e)));
        }
    });
    Ok((
        [(header::CONTENT_TYPE, "application/json")],
        Body::from_stream(ReceiverStream::new(rx)),
    )
        .into_response())
}

fn find(state: &AppState, raw: &str) -> Result<Arc<QueryEntry>, ApiError> {
    Uuid::parse_str(raw)
        .ok()
        .and_then(|id| state.engine.query(id))
        .ok_or_else(|| ApiError::NotFound(format!("query {raw} does not exist")))
}
