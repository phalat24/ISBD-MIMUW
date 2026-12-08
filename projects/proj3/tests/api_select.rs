mod support;

use std::time::Duration;

use axum::http::{Method, StatusCode};
use serde_json::{json, Value};
use support::{people, peoplemixed, pit_csv, TestServer};

async fn copy(s: &TestServer, table: &str, file: &str, mapping: Option<Value>) {
    let mut def = json!({
        "sourceFilepath": pit_csv(table, file),
        "destinationTableName": table,
        "doesCsvContainHeader": file == "data.csv"
    });
    if let Some(m) = mapping {
        def["destinationColumns"] = m;
    }
    let id = s.submit(def).await;
    assert_eq!(s.wait(&id).await["status"], "COMPLETED");
}

async fn select(s: &TestServer, table: &str, body: Option<Value>) -> (String, Value) {
    let id = s.submit(json!({ "tableName": table })).await;
    let q = s.wait(&id).await;
    assert_eq!(q["status"], "COMPLETED", "{q}");
    assert_eq!(q["isResultAvailable"], true);
    let body = body.map(|b| b.to_string());
    let (status, result) = s
        .send(Method::GET, &format!("/result/{id}"), body.as_deref())
        .await;
    assert_eq!(status, StatusCode::OK, "{result}");
    (id, result)
}

fn rows(result: &Value) -> Vec<Vec<Value>> {
    let batch = &result.as_array().unwrap()[0];
    let cols = batch["columns"].as_array().unwrap();
    let n = batch["rowCount"].as_u64().unwrap() as usize;
    for c in cols {
        assert_eq!(c.as_array().unwrap().len(), n);
    }
    (0..n).map(|i| cols.iter().map(|c| c[i].clone()).collect()).collect()
}

#[tokio::test]
async fn empty_table_returns_empty_columns() {
    let s = TestServer::new();
    s.create(people()).await;
    let (_, result) = select(&s, "people", None).await;
    assert_eq!(result, json!([{"rowCount": 0, "columns": [[], [], [], []]}]));
}

#[tokio::test]
async fn returns_all_rows_with_types() {
    let s = TestServer::new();
    s.create(people()).await;
    copy(&s, "people", "data.csv", None).await;
    let (_, result) = select(&s, "people", None).await;
    let rows = rows(&result);
    assert_eq!(rows.len(), 5);
    assert_eq!(rows[0], vec![json!(1), json!("Jan"), json!("Dzban"), json!(37)]);
}

#[tokio::test]
async fn mapping_puts_values_in_the_right_columns() {
    let s = TestServer::new();
    s.create(people()).await;
    s.create(peoplemixed()).await;
    copy(&s, "people", "data.csv", None).await;
    copy(&s, "peoplemixed", "data.csv", Some(json!(["id", "name", "surname", "age"]))).await;

    let (_, normal) = select(&s, "people", None).await;
    let (_, mixed) = select(&s, "peoplemixed", None).await;
    let reordered: Vec<Vec<Value>> = rows(&mixed)
        .into_iter()
        .map(|r| vec![r[0].clone(), r[2].clone(), r[3].clone(), r[1].clone()])
        .collect();
    assert_eq!(rows(&normal), reordered);
}

#[tokio::test]
async fn multiple_copies_appear_in_one_batch() {
    let s = TestServer::new();
    s.create(json!({"name": "stress_rows", "columns": [{"name": "id", "type": "INT64"}]}))
        .await;
    for _ in 0..3 {
        copy(&s, "stress_rows", "data-headless.csv", None).await;
    }
    let (_, result) = select(&s, "stress_rows", None).await;
    assert_eq!(result.as_array().unwrap().len(), 1);
    assert_eq!(rows(&result).len(), 3 * 8192);
}

#[tokio::test]
async fn row_limit_and_flush() {
    let s = TestServer::new();
    s.create(people()).await;
    copy(&s, "people", "data.csv", None).await;

    let (id, result) = select(&s, "people", Some(json!({"rowLimit": 2}))).await;
    assert_eq!(result[0]["rowCount"], 2);
    assert_eq!(rows(&result).len(), 2);

    let (status, result) = s
        .send(Method::GET, &format!("/result/{id}"), Some(r#"{"flushResult": true}"#))
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(rows(&result).len(), 5);

    let (status, err) = s.send(Method::GET, &format!("/result/{id}"), None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(err["message"].is_string());
    let (_, q) = s.send(Method::GET, &format!("/query/{id}"), None).await;
    assert_eq!(q["status"], "COMPLETED");
    assert_eq!(q["isResultAvailable"], false);

    let (status, _) = s
        .send(Method::GET, &format!("/result/{id}"), Some(r#"{"rowLimit": -1}"#))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn result_errors() {
    let s = TestServer::new();
    s.create(people()).await;
    let copy_id = s
        .submit(json!({
            "sourceFilepath": pit_csv("people", "data.csv"),
            "destinationTableName": "people",
            "doesCsvContainHeader": true
        }))
        .await;
    s.wait(&copy_id).await;
    let (status, _) = s.send(Method::GET, &format!("/result/{copy_id}"), None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let (status, _) = s.send(Method::GET, "/result/nope", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn flushed_results_are_deleted_from_disk() {
    let s = TestServer::new();
    s.create(people()).await;
    let (id, _) = select(&s, "people", Some(json!({"flushResult": true}))).await;
    let path = s.dir.path().join("results").join(format!("{id}.isbd"));
    assert!(!path.exists());
}

#[tokio::test]
async fn deleted_table_files_wait_for_running_queries() {
    let s = TestServer::new();
    let (_, table_id) = s.create(people()).await;
    let table_id = table_id.as_str().unwrap().to_owned();
    copy(&s, "people", "data.csv", None).await;
    let table_dir = s.dir.path().join("tables").join(&table_id);

    let reader = {
        let ms = s.state.engine.metastore.lock().unwrap();
        ms.get_by_name("people").unwrap().files.clone().try_read_owned().unwrap()
    };
    let (status, _) = s.send(Method::DELETE, &format!("/table/{table_id}"), None).await;
    assert_eq!(status, StatusCode::OK);
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(table_dir.exists(), "files deleted while a query still reads them");

    let id = s.submit(json!({"tableName": "people"})).await;
    assert_eq!(s.wait(&id).await["status"], "FAILED");

    drop(reader);
    for _ in 0..100 {
        if !table_dir.exists() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("table files were not deleted after the last reader finished");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn selects_during_copy_see_all_or_nothing() {
    let s = TestServer::new();
    s.create(json!({"name": "stress_rows", "columns": [{"name": "id", "type": "INT64"}]}))
        .await;
    let copy_id = s
        .submit(json!({
            "sourceFilepath": pit_csv("stress_rows", "data-headless.csv"),
            "destinationTableName": "stress_rows"
        }))
        .await;
    let mut selects = Vec::new();
    loop {
        selects.push(s.submit(json!({"tableName": "stress_rows"})).await);
        let (_, q) = s.send(Method::GET, &format!("/query/{copy_id}"), None).await;
        if q["status"] == "COMPLETED" {
            break;
        }
    }
    selects.push(s.submit(json!({"tableName": "stress_rows"})).await);
    for id in &selects {
        s.wait(id).await;
        let (_, result) = s.send(Method::GET, &format!("/result/{id}"), None).await;
        let n = result[0]["rowCount"].as_u64().unwrap();
        assert!(n == 0 || n == 8192, "partial read: {n} rows");
    }
    let (_, last) = s
        .send(Method::GET, &format!("/result/{}", selects.last().unwrap()), None)
        .await;
    assert_eq!(last[0]["rowCount"], 8192);
}
