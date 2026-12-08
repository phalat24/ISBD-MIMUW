mod support;

use axum::http::{Method, StatusCode};
use serde_json::json;
use support::{people, peoplemixed, pit_csv, TestServer};

#[tokio::test]
async fn copy_to_missing_table_fails_with_problems() {
    let s = TestServer::new();
    let def = json!({"sourceFilepath": "/data/x.csv", "destinationTableName": "nope"});
    let id = s.submit(def.clone()).await;

    let q = s.wait(&id).await;
    assert_eq!(q["status"], "FAILED");
    assert_eq!(q["queryId"], id);
    assert_eq!(q["isResultAvailable"], false);
    assert_eq!(q["queryDefinition"], def);

    let (status, err) = s.send(Method::GET, &format!("/error/{id}"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(err["problems"][0]["context"], "nope");
}

#[tokio::test]
async fn select_from_missing_table_fails() {
    let s = TestServer::new();
    let id = s.submit(json!({"tableName": "nope"})).await;
    assert_eq!(s.wait(&id).await["status"], "FAILED");
}

#[tokio::test]
async fn bad_mapping_reports_every_problem() {
    let s = TestServer::new();
    s.create(people()).await;
    let id = s
        .submit(json!({
            "sourceFilepath": "/data/x.csv",
            "destinationTableName": "people",
            "destinationColumns": ["id", "id", "bogus"]
        }))
        .await;
    assert_eq!(s.wait(&id).await["status"], "FAILED");
    let (_, err) = s.send(Method::GET, &format!("/error/{id}"), None).await;
    assert_eq!(err["problems"].as_array().unwrap().len(), 5, "{err}");
}

#[tokio::test]
async fn queries_are_listed_in_submission_order() {
    let s = TestServer::new();
    let a = s.submit(json!({"tableName": "a"})).await;
    let b = s.submit(json!({"tableName": "b"})).await;
    s.wait(&b).await;
    let (status, list) = s.send(Method::GET, "/queries", None).await;
    assert_eq!(status, StatusCode::OK);
    let ids: Vec<_> = list
        .as_array()
        .unwrap()
        .iter()
        .map(|q| q["queryId"].as_str().unwrap())
        .collect();
    assert_eq!(ids, vec![a.as_str(), b.as_str()]);
    assert!(list[0]["status"].is_string());
}

#[tokio::test]
async fn malformed_requests_are_400() {
    let s = TestServer::new();
    for body in [
        "{not json",
        r#"{"queryDefinition": {"columnClauses": []}}"#,
        r#"{"queryDefinition": {"sourceFilepath": "/x.csv"}}"#,
        r#"{}"#,
    ] {
        let (status, err) = s.send(Method::POST, "/query", Some(body)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert!(err["problems"].is_array());
    }
    let (_, list) = s.send(Method::GET, "/queries", None).await;
    assert_eq!(list, json!([]));
}

#[tokio::test]
async fn unknown_query_is_404() {
    let s = TestServer::new();
    for uri in ["/query/nope", "/error/nope", "/query/00000000-0000-0000-0000-000000000000"] {
        let (status, _) = s.send(Method::GET, uri, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{uri}");
    }
}

#[tokio::test]
async fn queries_are_forgotten_on_restart() {
    let s = TestServer::new();
    s.submit(json!({"tableName": "nope"})).await;
    let s = s.restart();
    let (_, list) = s.send(Method::GET, "/queries", None).await;
    assert_eq!(list, json!([]));
}

#[tokio::test]
async fn copy_pit_people_with_and_without_header() {
    let s = TestServer::new();
    s.create(people()).await;
    for (file, header) in [("data.csv", true), ("data-headless.csv", false)] {
        let id = s
            .submit(json!({
                "sourceFilepath": pit_csv("people", file),
                "destinationTableName": "people",
                "doesCsvContainHeader": header
            }))
            .await;
        let q = s.wait(&id).await;
        assert_eq!(q["status"], "COMPLETED", "{q}");
        assert_eq!(q["isResultAvailable"], false);

        let (status, err) = s.send(Method::GET, &format!("/error/{id}"), None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(err["message"].is_string());
    }
    assert_eq!(s.committed_rows("people"), 10);
}

#[tokio::test]
async fn copy_pit_peoplemixed_with_mapping() {
    let s = TestServer::new();
    s.create(peoplemixed()).await;
    let id = s
        .submit(json!({
            "sourceFilepath": pit_csv("peoplemixed", "data.csv"),
            "destinationTableName": "peoplemixed",
            "destinationColumns": ["id", "name", "surname", "age"],
            "doesCsvContainHeader": true
        }))
        .await;
    assert_eq!(s.wait(&id).await["status"], "COMPLETED");
    assert_eq!(s.committed_rows("peoplemixed"), 5);
}

#[tokio::test]
async fn copy_from_missing_file_fails_and_keeps_data() {
    let s = TestServer::new();
    s.create(people()).await;
    let ok = s
        .submit(json!({
            "sourceFilepath": pit_csv("people", "data.csv"),
            "destinationTableName": "people",
            "doesCsvContainHeader": true
        }))
        .await;
    s.wait(&ok).await;
    let bad = s
        .submit(json!({
            "sourceFilepath": "/nonexistent/path/data.csv",
            "destinationTableName": "people"
        }))
        .await;
    assert_eq!(s.wait(&bad).await["status"], "FAILED");
    assert_eq!(s.committed_rows("people"), 5);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_copies_all_commit() {
    let s = TestServer::new();
    s.create(json!({"name": "stress_rows", "columns": [{"name": "id", "type": "INT64"}]}))
        .await;
    let def = json!({
        "sourceFilepath": pit_csv("stress_rows", "data-headless.csv"),
        "destinationTableName": "stress_rows"
    });
    let mut ids = Vec::new();
    for _ in 0..3 {
        ids.push(s.submit(def.clone()).await);
    }
    for id in &ids {
        assert_eq!(s.wait(id).await["status"], "COMPLETED");
    }
    assert_eq!(s.committed_rows("stress_rows"), 3 * 8192);
    let s = s.restart();
    assert_eq!(s.committed_rows("stress_rows"), 3 * 8192);
}
