mod support;

use std::time::Duration;

use axum::http::Method;
use serde_json::json;
use support::{people, pit_csv, TestServer};

async fn copy_people(s: &TestServer) {
    let id = s
        .submit(json!({
            "sourceFilepath": pit_csv("people", "data.csv"),
            "destinationTableName": "people",
            "doesCsvContainHeader": true
        }))
        .await;
    assert_eq!(s.wait(&id).await["status"], "COMPLETED");
}

async fn settle(s: &TestServer, expected: &[u64]) {
    let mut expected = expected.to_vec();
    expected.sort_unstable();
    for _ in 0..300 {
        let mut segs = s.segments("people");
        segs.sort_unstable();
        if segs == expected {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("segments {:?}, expected {expected:?}", s.segments("people"));
}

async fn table_files(s: &TestServer) -> usize {
    let dir = {
        let ms = s.state.engine.metastore.lock().unwrap();
        ms.table_dir(ms.get_by_name("people").unwrap().id)
    };
    let segments = s.segments("people").len();
    let mut files = 0;
    for _ in 0..100 {
        files = std::fs::read_dir(&dir).unwrap().count();
        if files == segments {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    files
}

async fn select_count(s: &TestServer) -> u64 {
    let id = s.submit(json!({"tableName": "people"})).await;
    s.wait(&id).await;
    let (_, result) = s.send(Method::GET, &format!("/result/{id}"), None).await;
    result[0]["rowCount"].as_u64().unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn factor_two_behaves_like_a_binary_counter() {
    let s = TestServer::with_compaction(2);
    s.create(people()).await;
    for n in 1..=8u64 {
        copy_people(&s).await;
        let expected: Vec<u64> = (0..4).filter(|b| n & (1 << b) != 0).map(|b| 5 << b).collect();
        settle(&s, &expected).await;
    }
    assert_eq!(s.segments("people"), vec![40]);
    assert_eq!(select_count(&s).await, 40);
    assert_eq!(table_files(&s).await, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn factor_four_keeps_at_most_three_per_tier() {
    let s = TestServer::with_compaction(4);
    s.create(people()).await;
    for _ in 0..7 {
        copy_people(&s).await;
    }
    settle(&s, &[20, 5, 5, 5]).await;
    assert_eq!(select_count(&s).await, 35);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn disabled_compaction_keeps_every_segment() {
    let s = TestServer::with_compaction(0);
    s.create(people()).await;
    for _ in 0..5 {
        copy_people(&s).await;
    }
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(s.segments("people"), vec![5; 5]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pending_compaction_runs_after_restart() {
    let s = TestServer::with_compaction(0);
    s.create(people()).await;
    for _ in 0..4 {
        copy_people(&s).await;
    }
    let s = s.restart();
    settle(&s, &[20]).await;
    assert_eq!(select_count(&s).await, 20);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn selects_during_compaction_always_see_every_row() {
    let s = TestServer::with_compaction(2);
    s.create(people()).await;
    let mut copies = 0u64;
    for _ in 0..16 {
        copy_people(&s).await;
        copies += 1;
        for _ in 0..3 {
            assert_eq!(select_count(&s).await, copies * 5);
        }
    }
    settle(&s, &[80]).await;
    assert_eq!(table_files(&s).await, 1);
}
