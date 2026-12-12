// C04 / R05：历史归档「单条删除 / 清空全部」受保护路由的主机门隔离测试。
//
// 契约：DELETE /m/api/v1/sessions-archived/guarded 是破坏性确认动作，必须携带与
// 当前宿主一致的稳定 `expectedHostId`；缺字段 / 空串 / null / 外来主机一律在
// **任何副作用之前** fail-closed（409 host_changed），`archive_delete` 缝零调用。
// 正确主机放行，且保留既有语义：`session_id` → `Some(id)`，`all=1` → `None`，
// 双参同在 all 优先。T01（2026-12-04）起单删还必须带 `expected_last_seen`
// （用户确认的行版本），本文件的正例按新契约携带；版本缺失/冲突由
// `tests/c04_tool_scoped_targets.rs` 负例覆盖。
//
// 旧宿主未注册 `/guarded` 子路径，新客户端不得回退原 `/sessions-archived`
// DELETE（该断言在 tests/mobile/C04LegacyHostRouteSkew.test.tsx，保留不动）。
//
// 独立文件：不改 server.rs 内既有归档用例，也不依赖真实 ~/.tuvis（test_state 的
// DeviceStore 是内存库）。
use super::*;
use std::sync::{Arc, Mutex};
use tower::ServiceExt;

const DEVICE_ID: &str = "c04-archive-delete-device";
const DEVICE_COOKIE: &str = "mam_device=c04-archive-delete-device";
const SESSION_ID: &str = "archive-c04-delete-target";
const GUARDED_PATH: &str = "/m/api/v1/sessions-archived/guarded";
/// 单删夹具的用户确认版本（编码前原文；查询串里 `+` 必须写成 `%2B`）
const SESSION_VERSION_RAW: &str = "2026-12-02T00:00:00+00:00";
const SESSION_VERSION_QUERY: &str = "2026-12-02T00%3A00%3A00%2B00%3A00";

/// `archive_delete` 缝的实参快照：`None` = 清空全部；`Some` = 四个条件字段。
type ArchiveDeleteCall = Option<(String, String, Option<String>, Option<String>)>;

/// `archive_delete` 缝的实参探针：被拒绝的请求必须留下空表（零副作用证据）。
struct ArchiveDeleteProbe {
    /// None = 清空全部；Some = (session_id, agent_type, project_path, expected_last_seen)。
    calls: Arc<Mutex<Vec<ArchiveDeleteCall>>>,
}

fn archive_delete_state() -> (Arc<RemoteState>, ArchiveDeleteProbe) {
    let mut state = test_state();
    let calls = Arc::new(Mutex::new(Vec::<ArchiveDeleteCall>::new()));
    {
        let s = Arc::get_mut(&mut state).expect("test_state 独占引用");
        let recorded = calls.clone();
        s.archive_delete = Arc::new(
            move |target: Option<&crate::database::ArchiveDeleteTarget>| {
                recorded
                    .lock()
                    .expect("测试单线程持锁")
                    .push(target.map(|target| {
                        (
                            target.session_id.clone(),
                            target.agent_type.clone(),
                            target.project_path.clone(),
                            target.expected_last_seen.clone(),
                        )
                    }));
                1 // 固定返回计数：正例断言响应 deleted 字段来源于缝返回值
            },
        );
    }
    persist_device(&state, DEVICE_ID);
    (state, ArchiveDeleteProbe { calls })
}

fn assert_zero_side_effects(probe: &ArchiveDeleteProbe) {
    assert!(
        probe.calls.lock().expect("测试单线程持锁").is_empty(),
        "主机门必须在 archive_delete 副作用之前短路"
    );
}

async fn delete_archived(app: &Router, query: &str) -> (u16, String) {
    let uri = format!("{GUARDED_PATH}{query}");
    let response = app
        .clone()
        .oneshot(req("DELETE", &uri, Some(DEVICE_COOKIE), None))
        .await
        .expect("oneshot");
    (response.status().as_u16(), body_string(response).await)
}

fn assert_host_changed(status: u16, body: &str, expected_host_id: &str) {
    assert_eq!(status, 409, "must reject: {body}");
    let value: serde_json::Value = serde_json::from_str(body).expect("valid JSON receipt");
    assert_eq!(value["error"], "host_changed", "{body}");
    assert_eq!(value["reasonCode"], "host_changed", "{body}");
    assert_eq!(value["expectedHostId"], expected_host_id, "{body}");
}

/// 拒绝路径先查副作用再查回执：RED 时第一现场是「缝已被调用」，而不是只看到 200。
fn assert_rejected_before_side_effect(
    status: u16,
    body: &str,
    expected_host_id: &str,
    probe: &ArchiveDeleteProbe,
) {
    assert_zero_side_effects(probe);
    assert_host_changed(status, body, expected_host_id);
}

/// 单删：缺 `expectedHostId`（旧客户端/旧页面形态）→ 409 且零副作用。
#[tokio::test]
async fn c04_archive_delete_single_without_expected_host_id_rejects_before_side_effect() {
    let (state, probe) = archive_delete_state();
    let app = router(state);
    let (status, body) = delete_archived(&app, &format!("?session_id={SESSION_ID}")).await;
    assert_rejected_before_side_effect(status, &body, "", &probe);
}

/// 单删：空串等同缺字段 → 409 且零副作用。
#[tokio::test]
async fn c04_archive_delete_single_with_empty_expected_host_id_rejects_before_side_effect() {
    let (state, probe) = archive_delete_state();
    let app = router(state);
    let (status, body) =
        delete_archived(&app, &format!("?session_id={SESSION_ID}&expectedHostId=")).await;
    assert_rejected_before_side_effect(status, &body, "", &probe);
}

/// 单删：查询串里的字面 `null`（前端把 null 直接序列化的形态）→ 409 且零副作用。
#[tokio::test]
async fn c04_archive_delete_single_with_null_expected_host_id_rejects_before_side_effect() {
    let (state, probe) = archive_delete_state();
    let app = router(state);
    let (status, body) = delete_archived(
        &app,
        &format!("?session_id={SESSION_ID}&expectedHostId=null"),
    )
    .await;
    assert_rejected_before_side_effect(status, &body, "null", &probe);
}

/// 单删：同 origin 换主机后的旧页面携带旧主机 id → 409 且零副作用。
#[tokio::test]
async fn c04_archive_delete_single_with_foreign_expected_host_id_rejects_before_side_effect() {
    let (state, probe) = archive_delete_state();
    let app = router(state);
    let (status, body) = delete_archived(
        &app,
        &format!("?session_id={SESSION_ID}&expectedHostId=other-host"),
    )
    .await;
    assert_rejected_before_side_effect(status, &body, "other-host", &probe);
}

/// 单删正例：与夹具宿主一致的 hostId 放行一次，缝收到带工具身份与用户确认版本的
/// 删除条件（I6：`agent_type` 参与条件；T01：`expected_last_seen` 同句核验）。
#[tokio::test]
async fn c04_archive_delete_single_with_matching_expected_host_id_deletes_once() {
    let (state, probe) = archive_delete_state();
    let app = router(state);
    let (status, body) = delete_archived(
        &app,
        &format!(
            "?session_id={SESSION_ID}&expectedHostId={TEST_HOST_ID}&agent_type=codex&expected_last_seen={SESSION_VERSION_QUERY}"
        ),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    let value: serde_json::Value = serde_json::from_str(&body).expect("valid JSON receipt");
    assert_eq!(
        value,
        serde_json::json!({ "ok": true, "deleted": 1 }),
        "{body}"
    );
    assert_eq!(
        probe.calls.lock().expect("测试单线程持锁").as_slice(),
        &[Some((
            SESSION_ID.to_string(),
            "codex".to_string(),
            None,
            Some(SESSION_VERSION_RAW.to_string())
        ))],
        "正确主机必须恰好删除请求指定的单条记录（带工具身份与用户确认版本）"
    );
}

/// 清空：缺 `expectedHostId` → 409 且零副作用。
#[tokio::test]
async fn c04_archive_delete_all_without_expected_host_id_rejects_before_side_effect() {
    let (state, probe) = archive_delete_state();
    let app = router(state);
    let (status, body) = delete_archived(&app, "?all=1").await;
    assert_rejected_before_side_effect(status, &body, "", &probe);
}

/// 清空：空串 → 409 且零副作用。
#[tokio::test]
async fn c04_archive_delete_all_with_empty_expected_host_id_rejects_before_side_effect() {
    let (state, probe) = archive_delete_state();
    let app = router(state);
    let (status, body) = delete_archived(&app, "?all=1&expectedHostId=").await;
    assert_rejected_before_side_effect(status, &body, "", &probe);
}

/// 清空：字面 null → 409 且零副作用。
#[tokio::test]
async fn c04_archive_delete_all_with_null_expected_host_id_rejects_before_side_effect() {
    let (state, probe) = archive_delete_state();
    let app = router(state);
    let (status, body) = delete_archived(&app, "?all=1&expectedHostId=null").await;
    assert_rejected_before_side_effect(status, &body, "null", &probe);
}

/// 清空：外来主机 id → 409 且零副作用（A 的旧确认不得清空 B 的历史）。
#[tokio::test]
async fn c04_archive_delete_all_with_foreign_expected_host_id_rejects_before_side_effect() {
    let (state, probe) = archive_delete_state();
    let app = router(state);
    let (status, body) = delete_archived(&app, "?all=1&expectedHostId=other-host").await;
    assert_rejected_before_side_effect(status, &body, "other-host", &probe);
}

/// 清空正例：与夹具宿主一致 → 200，缝收到 None（清空全部）。
#[tokio::test]
async fn c04_archive_delete_all_with_matching_expected_host_id_clears_once() {
    let (state, probe) = archive_delete_state();
    let app = router(state);
    let (status, body) = delete_archived(
        &app,
        &format!("?all=1&expectedHostId={TEST_HOST_ID}&agent_type=codex"),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    let value: serde_json::Value = serde_json::from_str(&body).expect("valid JSON receipt");
    assert_eq!(
        value,
        serde_json::json!({ "ok": true, "deleted": 1 }),
        "{body}"
    );
    assert_eq!(
        probe.calls.lock().expect("测试单线程持锁").as_slice(),
        &[Some((
            String::new(),
            "codex".to_string(),
            None,
            None // 批量清空不绑定行版本
        ))],
        "正确主机的清空必须恰好调用一次且限于 codex"
    );
}

/// 回归：主机门不得改变既有「双参同在 all 优先」语义。
#[tokio::test]
async fn c04_archive_delete_all_precedence_survives_host_guard() {
    let (state, probe) = archive_delete_state();
    let app = router(state);
    let (status, body) = delete_archived(
        &app,
        &format!("?all=1&session_id={SESSION_ID}&expectedHostId={TEST_HOST_ID}&agent_type=codex"),
    )
    .await;
    assert_eq!(status, 400, "{body}");
    assert!(
        probe.calls.lock().expect("测试单线程持锁").is_empty(),
        "冲突请求不得删除"
    );
}
