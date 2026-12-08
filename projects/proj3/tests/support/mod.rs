#![allow(dead_code)]

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use axum::Router;
use http_body_util::BodyExt;
use isbd::api::{self, AppState};
use isbd::metastore::Metastore;
use serde_json::{json, Value};
use tower::ServiceExt;

pub struct TestServer {
    pub dir: tempfile::TempDir,
    pub app: Router,
    pub state: Arc<AppState>,
}

impl TestServer {
    pub fn new() -> Self {
        Self::with_compaction(4)
    }

    pub fn with_compaction(factor: u64) -> Self {
        Self::open(tempfile::tempdir().unwrap(), factor)
    }

    pub fn restart(self) -> Self {
        let dir = self.dir;
        drop(self.app);
        drop(self.state);
        Self::open(dir, 4)
    }

    fn open(dir: tempfile::TempDir, factor: u64) -> Self {
        let state = AppState::new(Metastore::open(dir.path()).unwrap(), factor).unwrap();
        let app = api::router(state.clone());
        Self { dir, app, state }
    }

    pub fn segments(&self, table: &str) -> Vec<u64> {
        let ms = self.state.engine.metastore.lock().unwrap();
        ms.get_by_name(table).unwrap().segments.iter().map(|s| s.rows).collect()
    }

    pub fn committed_rows(&self, table: &str) -> u64 {
        let ms = self.state.engine.metastore.lock().unwrap();
        ms.get_by_name(table)
            .unwrap()
            .segments
            .iter()
            .map(|s| s.rows)
            .sum()
    }

    pub async fn send(&self, method: Method, uri: &str, body: Option<&str>) -> (StatusCode, Value) {
        let mut req = Request::builder().method(method).uri(uri);
        if body.is_some() {
            req = req.header("content-type", "application/json");
        }
        let req = req
            .body(body.map_or_else(Body::empty, |b| Body::from(b.to_owned())))
            .unwrap();
        let resp = self.app.clone().oneshot(req).await.unwrap();
        let status = resp.status();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        let value = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes).unwrap()
        };
        (status, value)
    }

    pub async fn create(&self, body: Value) -> (StatusCode, Value) {
        self.send(Method::PUT, "/table", Some(&body.to_string())).await
    }

    pub async fn submit(&self, definition: Value) -> String {
        let body = json!({ "queryDefinition": definition }).to_string();
        let (status, id) = self.send(Method::POST, "/query", Some(&body)).await;
        assert_eq!(status, StatusCode::OK, "{id}");
        id.as_str().unwrap().to_owned()
    }

    pub async fn wait(&self, query_id: &str) -> Value {
        for _ in 0..500 {
            let (status, q) = self.send(Method::GET, &format!("/query/{query_id}"), None).await;
            assert_eq!(status, StatusCode::OK);
            if q["status"] == "COMPLETED" || q["status"] == "FAILED" {
                return q;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("query {query_id} did not finish");
    }
}

pub fn people() -> Value {
    json!({
        "name": "people",
        "columns": [
            {"name": "id", "type": "INT64"},
            {"name": "name", "type": "VARCHAR"},
            {"name": "surname", "type": "VARCHAR"},
            {"name": "age", "type": "INT64"}
        ]
    })
}

pub fn pit_csv(table: &str, file: &str) -> String {
    let path: PathBuf = [env!("CARGO_MANIFEST_DIR"), "..", "..", "pit", "tables", table, file]
        .iter()
        .collect();
    path.to_str().unwrap().to_owned()
}

pub fn peoplemixed() -> Value {
    json!({
        "name": "peoplemixed",
        "columns": [
            {"name": "id", "type": "INT64"},
            {"name": "age", "type": "INT64"},
            {"name": "name", "type": "VARCHAR"},
            {"name": "surname", "type": "VARCHAR"}
        ]
    })
}
