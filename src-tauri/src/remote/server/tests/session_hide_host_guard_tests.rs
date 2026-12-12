// C04 / R05：`/session-hide/guarded` 的确认主机门隔离测试。
//
// 契约：归档属于确认类写动作，客户端只走 `/guarded` 受保护路由，必须携带与当前宿主
// 一致的稳定 `expectedHostId`；缺字段 / null / 空串 / 外来主机一律在**任何副作用
// 之前** fail-closed。副作用探针覆盖三处：活快照读取（早期短路证据）、未读已读
// 写缝、看板隐藏写缝。
//
// 本模块独立于 server.rs 内既有 hide 用例：不依赖真实 ~/.tuvis（`test_state` 的
// DeviceStore 是内存库），也不改动既有测试的夹具与断言。
use super::*;
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc, Mutex,
};
use tower::ServiceExt;

const SESSION_ID: &str = "app-c04-hide-guard";
const DEVICE_ID: &str = "c04-hide-device";
const DEVICE_COOKIE: &str = "mam_device=c04-hide-device";

/// 零副作用探针：会话快照读取次数 + 两处归档写缝的实参记录。
struct HideSideEffectProbe {
    snapshots: Arc<AtomicUsize>,
    reads: Arc<Mutex<Vec<(String, String)>>>,
    hides: Arc<Mutex<Vec<String>>>,
}

/// 一台可归档的 APP 会话 + 三路记录缝（零真实 DB / 零真实扫描）。
fn hide_side_effect_state() -> (Arc<RemoteState>, HideSideEffectProbe) {
    let sessions = vec![{
        let mut session = inj_sess(
            SESSION_ID,
            crate::session::AgentType::Codex,
            42,
            crate::session::SessionStatus::Idle,
        );
        session.form = crate::session::ProcessForm::App;
        session
    }];
    let mut state = test_state();
    let probe = HideSideEffectProbe {
        snapshots: Arc::new(AtomicUsize::new(0)),
        reads: Arc::new(Mutex::new(Vec::new())),
        hides: Arc::new(Mutex::new(Vec::new())),
    };
    {
        let s = Arc::get_mut(&mut state).expect("test_state 独占引用");
        let snapshot_sessions = sessions.clone();
        let snapshots = probe.snapshots.clone();
        s.fresh_session_snapshot = Box::new(move |_| {
            snapshots.fetch_add(1, Ordering::SeqCst);
            crate::adapter::scan_bus::FreshSnapshot::from(crate::session::SessionsResponse {
                total_count: snapshot_sessions.len(),
                waiting_count: 0,
                sessions: snapshot_sessions.clone(),
            })
        });
        let reads = probe.reads.clone();
        s.unread_mark_read = Arc::new(move |tool, id, _instance| {
            reads
                .lock()
                .expect("测试单线程持锁")
                .push((tool.to_string(), id.to_string()));
        });
        let hides = probe.hides.clone();
        s.board_hidden_hide = Arc::new(move |id| {
            hides.lock().expect("测试单线程持锁").push(id.to_string());
            1
        });
    }
    persist_device(&state, DEVICE_ID);
    (state, probe)
}

/// 拒绝路径必须三处全零：主机门先于快照读取，更先于任何写缝。
fn assert_zero_side_effects(probe: &HideSideEffectProbe) {
    assert_eq!(
        probe.snapshots.load(Ordering::SeqCst),
        0,
        "主机门必须在活快照读取之前短路"
    );
    assert!(
        probe.reads.lock().expect("测试单线程持锁").is_empty(),
        "被拒绝的归档不得 mark_read"
    );
    assert!(
        probe.hides.lock().expect("测试单线程持锁").is_empty(),
        "被拒绝的归档不得写隐藏集"
    );
}

async fn post_hide(app: &Router, body: &str) -> (u16, String) {
    let response = app
        .clone()
        .oneshot(req_raw(
            "POST",
            "/m/api/v1/session-hide/guarded",
            Some(DEVICE_COOKIE),
            Some(body),
        ))
        .await
        .expect("oneshot");
    (response.status().as_u16(), body_string(response).await)
}

/// 缺 `expectedHostId`（旧客户端形态）→ 409 host_changed，零副作用。
#[tokio::test]
async fn c04_session_hide_without_expected_host_id_rejects_before_side_effects() {
    let (state, probe) = hide_side_effect_state();
    let app = router(state);
    let body = serde_json::json!({ "sessionId": SESSION_ID }).to_string();
    let (status, response_body) = post_hide(&app, &body).await;
    assert_host_changed_receipt(status, &response_body, "");
    assert_zero_side_effects(&probe);
}

/// `expectedHostId: null` 是「身份未知」而非「无需核对」：必须 fail-closed。
/// 当前网关字段形态可能是 String（serde 422）或 Option<String>（门返回 409）——
/// 两种都属于副作用前拒绝；本用例只锁「拒绝 + 零副作用」，不锁具体拒绝层。
#[tokio::test]
async fn c04_session_hide_null_expected_host_id_rejects_before_side_effects() {
    let (state, probe) = hide_side_effect_state();
    let app = router(state);
    let body = serde_json::json!({
        "sessionId": SESSION_ID,
        "expectedHostId": serde_json::Value::Null,
    })
    .to_string();
    let (status, response_body) = post_hide(&app, &body).await;
    assert!(
        matches!(status, 409 | 422),
        "null expectedHostId must fail closed (409 host_changed or 422 deserialize reject), \
         got {status}: {response_body}"
    );
    assert_zero_side_effects(&probe);
}

/// 空串等同缺字段：409 host_changed，零副作用。
#[tokio::test]
async fn c04_session_hide_empty_expected_host_id_rejects_before_side_effects() {
    let (state, probe) = hide_side_effect_state();
    let app = router(state);
    let body = serde_json::json!({
        "sessionId": SESSION_ID,
        "expectedHostId": "",
    })
    .to_string();
    let (status, response_body) = post_hide(&app, &body).await;
    assert_host_changed_receipt(status, &response_body, "");
    assert_zero_side_effects(&probe);
}

/// 外来主机 id：同 origin 换主机后的旧页面不得归档当前主机的会话。
#[tokio::test]
async fn c04_session_hide_foreign_expected_host_id_rejects_before_side_effects() {
    let (state, probe) = hide_side_effect_state();
    let app = router(state);
    let body = serde_json::json!({
        "sessionId": SESSION_ID,
        "expectedHostId": "other-host",
    })
    .to_string();
    let (status, response_body) = post_hide(&app, &body).await;
    assert_host_changed_receipt(status, &response_body, "other-host");
    assert_zero_side_effects(&probe);
}

/// 正例：与夹具宿主一致的 `expectedHostId` 放行，既有软归档副作用照常发生
/// （mark_read + 隐藏集写入各一次）。
#[tokio::test]
async fn c04_session_hide_matching_expected_host_id_archives_app_session() {
    let (state, probe) = hide_side_effect_state();
    let app = router(state);
    let body = serde_json::json!({
        "sessionId": SESSION_ID,
        "expectedHostId": TEST_HOST_ID,
        "agentType":"codex",
    })
    .to_string();
    let (status, response_body) = post_hide(&app, &body).await;
    assert_eq!(status, 200, "{response_body}");
    let payload: serde_json::Value =
        serde_json::from_str(&response_body).expect("valid JSON receipt");
    assert_eq!(
        payload,
        serde_json::json!({ "ok": true }),
        "{response_body}"
    );
    assert_eq!(
        probe.snapshots.load(Ordering::SeqCst),
        1,
        "正确主机必须进入活快照读取"
    );
    let reads = probe.reads.lock().expect("测试单线程持锁");
    assert_eq!(
        reads
            .iter()
            .map(|(tool, id)| (tool.as_str(), id.as_str()))
            .collect::<Vec<_>>(),
        vec![("codex", SESSION_ID)],
        "正例必须 mark_read 一次"
    );
    drop(reads);
    let hides = probe.hides.lock().expect("测试单线程持锁");
    assert_eq!(
        hides.iter().map(String::as_str).collect::<Vec<_>>(),
        vec![SESSION_ID],
        "正例必须写隐藏集一次"
    );
}

#[tokio::test]
async fn c04_session_hide_missing_tool_refuses_before_scan() {
    let (state, probe) = hide_side_effect_state();
    let app = router(state);
    let body =
        serde_json::json!({"sessionId":SESSION_ID,"expectedHostId":TEST_HOST_ID}).to_string();
    let (status, body) = post_hide(&app, &body).await;
    assert_eq!(status, 400, "{body}");
    assert!(body.contains("tool_required"));
    assert_zero_side_effects(&probe);
}
