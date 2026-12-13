use super::*;
use axum::http::StatusCode;

const HOST: &str = "guarded-host";
const ACTION: &str = "guarded-action";
const REQUEST: &str = "guarded-request";

fn snapshot(conn: &SharedConn) -> Vec<Vec<Vec<String>>> {
    let conn = conn.lock().unwrap();
    [
        "zcode_actions",
        "zcode_send_queue",
        "zcode_queue_operations",
        "zcode_queue_state",
    ]
    .iter()
    .map(|table| {
        let mut stmt = conn
            .prepare(&format!("SELECT * FROM {table} ORDER BY rowid"))
            .unwrap();
        let columns = stmt.column_count();
        let rows = stmt
            .query_map([], |row| {
                (0..columns)
                    .map(|i| Ok(format!("{:?}", row.get_ref(i)?)))
                    .collect()
            })
            .unwrap();
        rows.map(Result::unwrap).collect()
    })
    .collect()
}

async fn setup() -> (
    SharedConn,
    axum::Router,
    Arc<FakeOfficial>,
    impl Send + Sync,
) {
    let conn = shared_conn();
    seed(&conn);
    let (_tmp, home) = read_fixture();
    let mut state = read_state(&conn, &home);
    Arc::get_mut(&mut state).unwrap().host_source =
        Box::new(|| serde_json::json!({"host":{"hostId":HOST}}));
    let official = FakeOfficial::new(DeviceStore::Owned(conn.clone()), send_policy());
    let hub = Arc::new(ZcodeHub::with_parts(
        DeviceStore::Owned(conn.clone()),
        official.clone(),
        send_policy(),
    ));
    let queue = hub.evidence_install_queue().await;
    state.set_zcode_hub(hub);
    {
        let db = conn.lock().unwrap();
        db.execute("INSERT INTO zcode_actions (action_id,device_id,device_name,session_id,generation,kind,payload_hash,state,summary,created_at,updated_at) VALUES (?1,?2,'test',?3,7,'send','hash','accepted','summary',1,2)", rusqlite::params![ACTION, DEVICE_ID, SESSION]).unwrap();
        db.execute("INSERT INTO zcode_send_queue (request_id,item_id,payload_hash,device_id,session_id,device_name,workspace_path,prepared,receipt_queue_version,receipt_position,item_version) VALUES (?1,'item-1','hash',?2,?3,'test','/tmp','{}',12,3,4)", rusqlite::params![REQUEST, DEVICE_ID, SESSION]).unwrap();
    }
    (conn, router(state), official, queue)
}

async fn checked_get(
    conn: &SharedConn,
    app: axum::Router,
    official: &FakeOfficial,
    uri: &str,
    expected_status: StatusCode,
) -> (StatusCode, serde_json::Value) {
    let before = snapshot(conn);
    assert!(official.frames().is_empty());
    let result = get_json_expected(app, uri, expected_status).await;
    assert_eq!(snapshot(conn), before, "GET changed ledger: {uri}");
    assert!(
        official.frames().is_empty(),
        "GET dispatched a command: {uri}"
    );
    result
}

#[tokio::test]
async fn guarded_reads_reject_missing_or_wrong_host_without_changes() {
    let (conn, app, official, _queue) = setup().await;
    for route in [format!("/m/api/v1/zcode/actions/verify/guarded?sessionId={SESSION}&actionId={ACTION}&kind=send&generation=7"), format!("/m/api/v1/zcode/local-queue/operations/guarded?sessionId={SESSION}&requestId={REQUEST}")] {
        for suffix in ["", "&expectedHostId=wrong"] {
            let (status, body) = checked_get(&conn, app.clone(), &official, &format!("{route}{suffix}"), StatusCode::CONFLICT).await;
            assert_eq!(status, StatusCode::CONFLICT, "{body}");
            assert_eq!(body["error"], "host_changed");
        }
    }
}

#[tokio::test]
async fn guarded_action_rejects_non_send_kind() {
    let (conn, app, official, _queue) = setup().await;
    let uri = format!("/m/api/v1/zcode/actions/verify/guarded?expectedHostId={HOST}&sessionId={SESSION}&actionId={ACTION}&kind=steer&generation=7");
    let (status, body) = checked_get(&conn, app, &official, &uri, StatusCode::BAD_REQUEST).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"], codes::INVALID_ACTION);
}

#[tokio::test]
async fn guarded_reads_return_no_session_for_unregistered_identifiers() {
    let (conn, app, official, _queue) = setup().await;
    for uri in [format!("/m/api/v1/zcode/actions/verify/guarded?expectedHostId={HOST}&sessionId={SESSION}&actionId=missing&kind=send&generation=7"), format!("/m/api/v1/zcode/local-queue/operations/guarded?expectedHostId={HOST}&sessionId={SESSION}&requestId=missing")] {
        let (status, body) = checked_get(&conn, app.clone(), &official, &uri, StatusCode::NOT_FOUND).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
        assert_eq!(body["error"], codes::NO_SESSION);
    }
}

#[tokio::test]
async fn guarded_action_returns_registered_send_receipt() {
    let (conn, app, official, _queue) = setup().await;
    let uri = format!("/m/api/v1/zcode/actions/verify/guarded?expectedHostId={HOST}&sessionId={SESSION}&actionId={ACTION}&kind=send&generation=7");
    let (status, body) = checked_get(&conn, app, &official, &uri, StatusCode::OK).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["actionId"], ACTION);
    assert_eq!(body["sessionId"], SESSION);
    assert_eq!(body["generation"], 7);
    assert_eq!(body["kind"], "send");
    assert_eq!(body["state"], "accepted");
}

#[tokio::test]
async fn guarded_enqueue_returns_original_completed_receipt() {
    let (conn, app, official, _queue) = setup().await;
    let uri = format!("/m/api/v1/zcode/local-queue/operations/guarded?expectedHostId={HOST}&sessionId={SESSION}&requestId={REQUEST}");
    let (status, body) = checked_get(&conn, app, &official, &uri, StatusCode::OK).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body,
        serde_json::json!({"requestId":REQUEST,"sessionId":SESSION,"kind":"enqueue","state":"completed","receipt":{"itemId":"item-1","itemVersion":1,"queueVersion":12,"position":3}})
    );
}
