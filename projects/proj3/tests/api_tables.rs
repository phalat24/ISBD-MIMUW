mod support;

use axum::http::{Method, StatusCode};
use serde_json::json;
use support::{people, TestServer};

#[tokio::test]
async fn system_info() {
    let s = TestServer::new();
    let (status, body) = s.send(Method::GET, "/system/info", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["interfaceVersion"], "1.0.1");
    assert!(!body["author"].as_str().unwrap().is_empty());
}

#[tokio::test]
async fn create_list_get_delete() {
    let s = TestServer::new();
    let (status, body) = s.send(Method::GET, "/tables", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!([]));

    let (status, id) = s.create(people()).await;
    assert_eq!(status, StatusCode::OK);
    let id = id.as_str().unwrap().to_owned();

    let (_, tables) = s.send(Method::GET, "/tables", None).await;
    assert_eq!(tables, json!([{"tableId": id, "name": "people"}]));

    let (status, details) = s.send(Method::GET, &format!("/table/{id}"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(details, people());

    let (status, _) = s.send(Method::DELETE, &format!("/table/{id}"), None).await;
    assert_eq!(status, StatusCode::OK);
    let (status, body) = s.send(Method::DELETE, &format!("/table/{id}"), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(body["message"].is_string());
    let (status, _) = s.send(Method::GET, &format!("/table/{id}"), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (_, tables) = s.send(Method::GET, "/tables", None).await;
    assert_eq!(tables, json!([]));
}

#[tokio::test]
async fn recreate_after_delete_gets_new_id() {
    let s = TestServer::new();
    let (_, id1) = s.create(people()).await;
    s.send(Method::DELETE, &format!("/table/{}", id1.as_str().unwrap()), None)
        .await;
    let (status, id2) = s.create(people()).await;
    assert_eq!(status, StatusCode::OK);
    assert_ne!(id1, id2);
}

#[tokio::test]
async fn invalid_definitions_are_400_and_leave_no_state() {
    let s = TestServer::new();
    s.create(people()).await;

    let cases = [
        people(),
        json!({"name": "invalid_type_table", "columns": [{"name": "c", "type": "INVALID_TYPE"}]}),
        json!({"name": "", "columns": [{"name": "c", "type": "INT64"}]}),
        json!({"name": "empty_cols_table", "columns": []}),
        json!({"name": "dup_cols_table", "columns": [
            {"name": "c", "type": "INT64"}, {"name": "c", "type": "VARCHAR"}]}),
        json!({"name": "no_columns_field"}),
    ];
    for case in cases {
        let (status, body) = s.create(case.clone()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{case}");
        assert!(
            !body["problems"].as_array().unwrap().is_empty(),
            "{case} -> {body}"
        );
    }

    let (status, body) = s.send(Method::PUT, "/table", Some("{not json")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body["problems"][0]["error"].is_string());

    let (_, tables) = s.send(Method::GET, "/tables", None).await;
    assert_eq!(tables.as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn unknown_or_malformed_ids_are_404() {
    let s = TestServer::new();
    for id in ["not-a-uuid", "00000000-0000-0000-0000-000000000000"] {
        let (status, _) = s.send(Method::GET, &format!("/table/{id}"), None).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{id}");
        let (status, _) = s.send(Method::DELETE, &format!("/table/{id}"), None).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{id}");
    }
}

#[tokio::test]
async fn tables_survive_restart() {
    let s = TestServer::new();
    let (_, id) = s.create(people()).await;
    let s = s.restart();
    let (status, details) = s
        .send(Method::GET, &format!("/table/{}", id.as_str().unwrap()), None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(details, people());
}
