//! C04 / R05：新客户端连接旧宿主时使用的**新受保护路由**服务端契约（只补测试）。
//!
//! 背景：旧宿主（尚未实现 C04 主机门的历史版本）会忽略原端点上新增的
//! `expectedHostId` 字段——`DELETE /sessions-archived` 照常删除、`/session-close`、
//! `/session-hide`、`/session-unhide` 照常执行。新客户端因此不能复用原路由，必须改走
//! 旧宿主**未注册**的新受保护路由，由旧宿主的 nest fallback（403）或 404/405 失败关闭。
//!
//! 本文件锁定新宿主侧同一份路径契约（与前端红灯测试
//! `tests/mobile/C04LegacyHostRouteSkew.test.tsx` 的常量逐字一致）：
//!
//! - `DELETE /m/api/v1/sessions-archived/guarded`
//! - `POST   /m/api/v1/session-close/guarded`
//! - `POST   /m/api/v1/session-hide/guarded`
//! - `POST   /m/api/v1/session-unhide/guarded`
//!
//! 契约：
//! 1. 新受保护路由在任何副作用之前校验 `expectedHostId`：缺失 / 空串 / 外来主机
//!    一律 `409 host_changed`，删除/杀进程/隐藏/移回写缝零调用；
//! 2. 单删 `session_id` 为空或全空白 → `400`，**绝不**变成 `all=1` 清空全部；
//!    只有显式 `all=1` 才清空，且仍须通过主机门；
//! 3. 正确主机正例保留原语义（单删 `Some(sid)`、清空 `None`）。
//!
//! `RemoteState` 用内存库 + 记录型假缝，
//! 零真实 `~/.tuvis` / 零真实进程操作。

use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::Router;
use http_body_util::BodyExt;
use multi_agents_manager_lib::adapter::scan_bus::FreshSnapshot;
use multi_agents_manager_lib::database::SessionArchiveRow;
use multi_agents_manager_lib::inject::capability;
use multi_agents_manager_lib::inject::engine::RealInjector;
use multi_agents_manager_lib::inject::resume::SpawnSpec;
use multi_agents_manager_lib::remote::codex_ipc::CodexControlHub;
use multi_agents_manager_lib::remote::pairing::{persist_device, DeviceStore, NewDevice};
use multi_agents_manager_lib::remote::pin::PinRateLimiter;
use multi_agents_manager_lib::remote::server::{
    router, ArchiveDeleteFn, CreateTaskHub, RemoteState, SseRegistry,
};
use multi_agents_manager_lib::session::{
    AgentType, ProcessForm, Session, SessionStatus, SessionsResponse,
};
use tower::ServiceExt;

const DEVICE_ID: &str = "c04legacydevice0000000000000001";
const DEVICE_COOKIE: &str = "mam_device=c04legacydevice0000000000000001";
const HOST_ID: &str = "c04-guarded-host-stable";
const SESSION_ID: &str = "c04-guarded-session";

const GUARDED_ARCHIVE_DELETE: &str = "/m/api/v1/sessions-archived/guarded";
const GUARDED_CLOSE: &str = "/m/api/v1/session-close/guarded";
const GUARDED_HIDE: &str = "/m/api/v1/session-hide/guarded";
const GUARDED_UNHIDE: &str = "/m/api/v1/session-unhide/guarded";

/// 归档行夹具的 `last_seen`（单源）：T01 起单删必须携带用户确认的行版本，
/// 请求里的 `expected_last_seen` 必须与夹具行实际版本一致，否则端点按契约删除 0 行。
const ARCHIVE_VERSION: &str = "2026-12-01T00:00:00Z";
/// 同上（查询串编码形态：`:` → `%3A`；夹具版本无 `+`，无需 `%2B`）
const ARCHIVE_VERSION_QUERY: &str = "2026-12-01T00%3A00%3A00Z";

/// I6 / T01：删除缝实参 = «身份 + 版本条件描述»。`None` = 清空全部；
/// `Some` = (session_id, agent_type, project_path, expected_last_seen)。
type ArchiveDeleteCall = Option<(String, String, Option<String>, Option<String>)>;

/// 缝实参记录（与写缝共享同一份 `Arc<Mutex<Vec<_>>>`：闭包写入后断言侧立即可见）。
#[derive(Default, Clone)]
struct Probes {
    /// I6 / T01：None = 清空全部；Some = 四元条件组。
    archive_deletes: Arc<Mutex<Vec<ArchiveDeleteCall>>>,
    session_closes: Arc<Mutex<Vec<u32>>>,
    unread_mark_reads: Arc<Mutex<Vec<(String, String)>>>,
    hidden_hides: Arc<Mutex<Vec<String>>>,
    hidden_unhides: Arc<Mutex<Vec<String>>>,
}

impl Probes {
    fn assert_zero_side_effects(&self, scene: &str) {
        assert!(
            self.archive_deletes.lock().unwrap().is_empty(),
            "{scene}: 主机门/参数门必须在 archive_delete 之前短路"
        );
        assert!(
            self.session_closes.lock().unwrap().is_empty(),
            "{scene}: 被拒绝的请求不得杀进程"
        );
        assert!(
            self.unread_mark_reads.lock().unwrap().is_empty(),
            "{scene}: 被拒绝的请求不得 mark_read"
        );
        assert!(
            self.hidden_hides.lock().unwrap().is_empty(),
            "{scene}: 被拒绝的请求不得写隐藏集"
        );
        assert!(
            self.hidden_unhides.lock().unwrap().is_empty(),
            "{scene}: 被拒绝的请求不得解除隐藏"
        );
    }
}

/// 隔离夹具：默认空/健康，按用例注入跨工具同 ID 会话、归档行、隐藏集与
/// 来源快照降级标记。既有零副作用用例走默认值，行为不变。
#[derive(Default)]
struct C04Fixture {
    sessions: Vec<Session>,
    archive_rows: Vec<SessionArchiveRow>,
    hidden_ids: Vec<String>,
    degraded: bool,
}

/// 跨工具同 ID 会话夹具：只构造端点判定所需字段，零真实进程/文件接触。
fn session(id: &str, tool: AgentType, pid: u32, form: ProcessForm) -> Session {
    Session {
        dsh_instance_id: None,
        dsh_subagent: None,
        pending_object_id: None,
        status_uncertain: None,
        status_reason: None,

        id: id.into(),
        agent_type: tool,
        project_name: "c04-ambiguity".into(),
        project_path: "/tmp/c04-ambiguity".into(),
        title: None,
        git_branch: None,
        github_url: None,
        status: SessionStatus::Idle,
        last_message: None,
        last_message_role: None,
        last_message_subagent_report: false,
        flap_from_subagent_activity: false,
        last_activity_at: "2026-12-01T00:00:00Z".into(),
        pid,
        cpu_usage: 0.0,
        active_subagent_count: 0,
        form,
        jump_supported: false,
        unread: false,
        turn_termination: Default::default(),
        unread_turned_green_at_ms: None,
    }
}

/// 历史归档行夹具：session_id 相同、agent_type 不同即构成跨工具同 ID 二义性。
fn archive_row(id: &str, tool: &str) -> SessionArchiveRow {
    SessionArchiveRow {
        form: Some(ProcessForm::Cli),
        dsh_instance_id: None,

        session_id: id.into(),
        agent_type: tool.into(),
        project_path: "/tmp/c04-ambiguity".into(),
        project_name: "c04-ambiguity".into(),
        title: None,
        last_status: "idle".into(),
        first_seen: "2026-12-01T00:00:00Z".into(),
        last_seen: ARCHIVE_VERSION.into(),
        updated_at: String::new(),
    }
}

/// 内存库 + 记录型假缝的最小 RemoteState（对齐 server.rs 测试装配的公开字段）。
fn state_with_probes() -> (Arc<RemoteState>, Probes) {
    state_with_probes_and(C04Fixture::default())
}

/// 带隔离数据的同款 state：默认空/健康，按用例注入会话快照、归档行、
/// 隐藏集与 degraded 标记。零真实 `~/.tuvis` / 零真实进程操作。
fn state_with_probes_and(fixture: C04Fixture) -> (Arc<RemoteState>, Probes) {
    let probes = Probes::default();
    let C04Fixture {
        sessions,
        archive_rows,
        hidden_ids,
        degraded,
    } = fixture;
    let source_sessions = sessions.clone();
    let fresh_sessions = sessions;

    let archive_delete: Arc<ArchiveDeleteFn> = {
        let recorded = probes.archive_deletes.clone();
        Arc::new(
            move |target: Option<&multi_agents_manager_lib::database::ArchiveDeleteTarget>| {
                recorded.lock().unwrap().push(target.map(|target| {
                    (
                        target.session_id.clone(),
                        target.agent_type.clone(),
                        target.project_path.clone(),
                        target.expected_last_seen.clone(),
                    )
                }));
                1 // 固定返回计数：正例断言响应 deleted 来源于本缝
            },
        )
    };
    let session_close = {
        let recorded = probes.session_closes.clone();
        Arc::new(move |pid: u32| {
            recorded.lock().unwrap().push(pid);
            Ok(())
        })
    };
    let unread_mark_read = {
        let recorded = probes.unread_mark_reads.clone();
        Arc::new(move |tool: &str, id: &str, _: Option<&str>| {
            recorded
                .lock()
                .unwrap()
                .push((tool.to_string(), id.to_string()));
        })
    };
    let board_hidden_hide = {
        let recorded = probes.hidden_hides.clone();
        Arc::new(move |id: &str| {
            recorded.lock().unwrap().push(id.to_string());
            1
        })
    };
    let board_hidden_unhide = {
        let recorded = probes.hidden_unhides.clone();
        Arc::new(move |id: &str| {
            recorded.lock().unwrap().push(id.to_string());
            1
        })
    };

    let store = DeviceStore::memory();
    store.with(|conn| {
        persist_device(
            conn,
            &NewDevice {
                id: DEVICE_ID.to_string(),
                name: "c04-legacy-host".to_string(),
                ua: "c04-legacy-test".to_string(),
                origin_ip: "127.0.0.1".to_string(),
                via: "lan".to_string(),
                paired_at: chrono::Utc::now().timestamp_millis(),
            },
        )
        .expect("内存库播种设备");
    });

    let state = Arc::new(RemoteState {
        board_snapshot_source: None,
        dsh_control: multi_agents_manager_lib::services::dsh_control::disabled_arc(),
        dsh_console_mount: None,
        dsh_console_upstream_source: None,
        dsh_auto_adapt_source: std::sync::Arc::new(|| false),
        opencode_native: std::sync::Arc::new(
            multi_agents_manager_lib::services::opencode_native::NativeHub::new(store.clone()),
        ),

        ui_config_source: Box::new(|| None),
        subagent_source: std::collections::HashMap::new(),
        subagent_message_source: std::collections::HashMap::new(),
        capability_table: capability::new_table(),
        session_source: Box::new(move || SessionsResponse {
            total_count: source_sessions.len(),
            waiting_count: 0,
            sessions: source_sessions.clone(),
        }),
        // `From<SessionsResponse>` 只在 lib 的 `cfg(test)` 下存在；集成测试直接按
        // 公开字段构造快照。默认健康（epoch=0 / degraded=false），降级用例显式翻标记。
        fresh_session_snapshot: Box::new(move |_| FreshSnapshot {
            window_creations: Default::default(),
            version: 1,

            data: SessionsResponse {
                total_count: fresh_sessions.len(),
                waiting_count: 0,
                sessions: fresh_sessions.clone(),
            },
            epoch: 0,
            degraded,
            scanned_at: std::time::Instant::now(),
            relay_observations: Vec::new(),
        }),
        store,
        injector: Arc::new(RealInjector),
        resume_spawner: Arc::new(|_: &SpawnSpec| Ok(())),
        create_hub: Arc::new(CreateTaskHub::stub()),
        archive_source: Box::new(move || archive_rows.clone()),
        archive_delete,
        confirm_probe: Arc::new(|_, _, _| true),
        dialog_probe: Arc::new(|_, _| None),
        screen_probe: Arc::new(|_, _| None),
        host_source: Box::new(|| {
            serde_json::json!({
                "host": {
                    "hostId": HOST_ID,
                    "name": "c04-guarded-host",
                    "platform": "macos",
                    "version": "0.0.0-test"
                },
                "enabledTools": ["codex"]
            })
        }),
        confirm_source: Box::new(|_, _, _| Err("测试桩：未注入严格确认源".to_string())),
        message_source: Box::new(|_, _, _| Err("测试桩：未注入内容源".to_string())),
        path_source: Box::new(|_, _, _| (Vec::new(), false)),
        watcher_tx: tokio::sync::broadcast::channel(64).0,
        board_hidden_ids: Box::new(move || hidden_ids.clone()),
        board_hidden_hide,
        board_hidden_unhide,
        unread_mark_read,
        session_close,
        sse_registry: Arc::new(SseRegistry::default()),
        max_devices_source: Box::new(|| 3),
        pin_limiter: Mutex::new(PinRateLimiter::new()),
        global_pin_limiter: Mutex::new(PinRateLimiter::global()),
        pin_source: Box::new(|| Some("1234".to_string())),
        now_source: std::sync::Arc::new(|| chrono::Utc::now().timestamp_millis()),
        via_hosts_source: Box::new(|| None),
        rate_bucket_channels_source: Box::new(Vec::new),
        home_source: Box::new(|| None),
        pairing_counter: Box::new(Vec::new),
        codex_control: CodexControlHub::disabled_arc(),
        desktop_language: Default::default(),
    });

    (state, probes)
}

fn req(method: &str, uri: &str, body: Option<&str>) -> axum::http::Request<Body> {
    let mut builder = axum::http::Request::builder()
        .method(method)
        .uri(uri)
        .header("cookie", DEVICE_COOKIE);
    if body.is_some() {
        builder = builder.header("content-type", "application/json");
    }
    builder
        .body(Body::from(body.unwrap_or("").to_string()))
        .expect("构造请求")
}

async fn call(app: &Router, request: axum::http::Request<Body>) -> (u16, String) {
    let response = app.clone().oneshot(request).await.expect("oneshot");
    let status = response.status().as_u16();
    let body = response
        .into_body()
        .collect()
        .await
        .expect("读响应体")
        .to_bytes();
    (
        status,
        String::from_utf8(body.to_vec()).expect("UTF-8 响应体"),
    )
}

fn assert_host_changed(status: u16, body: &str, expected_host_id: &str) {
    assert_eq!(status, 409, "必须拒绝（409 host_changed）：{body}");
    let value: serde_json::Value = serde_json::from_str(body).expect("合法 JSON 回执");
    assert_eq!(value["error"], "host_changed", "{body}");
    assert_eq!(value["reasonCode"], "host_changed", "{body}");
    assert_eq!(value["expectedHostId"], expected_host_id, "{body}");
}

#[tokio::test]
async fn c04_guarded_create_rejects_foreign_host_and_accepts_current_host_for_validation() {
    let (state, probes) = state_with_probes();
    let app = router(state);
    let path = "/m/api/v1/session-create/guarded";
    for host in ["", "other-host"] {
        let body = serde_json::json!({"expectedHostId": host}).to_string();
        let (status, response) = call(&app, req("POST", path, Some(&body))).await;
        assert_host_changed(status, &response, host);
    }
    let body = serde_json::json!({"expectedHostId": HOST_ID}).to_string();
    let (status, _) = call(&app, req("POST", path, Some(&body))).await;
    assert_eq!(status, 400, "当前主机应进入创建请求校验");
    probes.assert_zero_side_effects("新建请求校验");
}

#[tokio::test]
async fn c04_guarded_delete_route_exists_and_rejects_missing_host_before_side_effect() {
    let (state, probes) = state_with_probes();
    let app = router(state);

    let (status, body) = call(
        &app,
        req(
            "DELETE",
            &format!("{GUARDED_ARCHIVE_DELETE}?session_id={SESSION_ID}"),
            None,
        ),
    )
    .await;

    probes.assert_zero_side_effects("新受保护单删缺 expectedHostId");
    assert_host_changed(status, &body, "");
}

#[tokio::test]
async fn c04_guarded_delete_rejects_blank_or_foreign_host_before_side_effect() {
    let (state, probes) = state_with_probes();
    let app = router(state);

    for expected in ["", "other-host"] {
        let (status, body) = call(
            &app,
            req(
                "DELETE",
                &format!(
                    "{GUARDED_ARCHIVE_DELETE}?session_id={SESSION_ID}&expectedHostId={expected}"
                ),
                None,
            ),
        )
        .await;
        probes.assert_zero_side_effects(&format!("新受保护单删 expectedHostId={expected:?}"));
        assert_host_changed(status, &body, expected);
    }
}

#[tokio::test]
async fn c04_guarded_delete_empty_session_id_never_becomes_all() {
    let (state, probes) = state_with_probes();
    let app = router(state);

    for raw_session_id in ["", "%20%20"] {
        let (status, body) = call(
            &app,
            req(
                "DELETE",
                &format!(
                    "{GUARDED_ARCHIVE_DELETE}?session_id={raw_session_id}&expectedHostId={HOST_ID}"
                ),
                None,
            ),
        )
        .await;

        // 第一现场：空 session_id 不得落入清空分支（缝零调用）。
        probes.assert_zero_side_effects(&format!("单删 session_id={raw_session_id:?}"));
        assert_eq!(
            status, 400,
            "单删空 session_id 必须 400，不得改写为 all=1：{body}"
        );
    }
}

#[tokio::test]
async fn c04_guarded_delete_requires_explicit_all_flag() {
    let (state, probes) = state_with_probes();
    let app = router(state);

    // 既无 session_id 也无 all=1：必须 400，不得默认清空全部。
    let (status, body) = call(
        &app,
        req(
            "DELETE",
            &format!("{GUARDED_ARCHIVE_DELETE}?expectedHostId={HOST_ID}"),
            None,
        ),
    )
    .await;
    probes.assert_zero_side_effects("缺 session_id 且缺 all=1");
    assert_eq!(status, 400, "缺目标参数必须 400：{body}");
}

/// **I6 契约演进（2026-12-02）**：归档删除不再只按 `session_id` 出手——单删必须携带
/// 用户看到且仍匹配的身份（`agent_type` 必填，`project_path` 可选），批量清空同样
/// 要求 `agent_type`。原「`?session_id=X` → 缝收到 `Some(X)`」的映射已作废：
/// 裸 id 删除会在「确认后、删除前」被另一工具的行替换时误删新行。本用例保留原
/// 「唯一命中删除一次 / 显式 all=1 才清空」的**意图**，只把断言换成身份条件形态。
#[tokio::test]
async fn c04_guarded_delete_single_and_all_keep_legacy_mapping() {
    let (state, probes) = state_with_probes();
    let app = router(state);

    // 单删正例：身份条件 (sid, codex, 无目录) + 用户确认版本 → 缝收到 Some(target)。
    let (status, body) = call(
        &app,
        req(
            "DELETE",
            &format!(
                "{GUARDED_ARCHIVE_DELETE}?session_id={SESSION_ID}&expectedHostId={HOST_ID}&agent_type=codex&expected_last_seen={ARCHIVE_VERSION_QUERY}"
            ),
            None,
        ),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&body).unwrap(),
        serde_json::json!({ "ok": true, "deleted": 1 }),
        "{body}"
    );
    assert_eq!(
        probes.archive_deletes.lock().unwrap().as_slice(),
        &[Some((
            SESSION_ID.to_string(),
            "codex".to_string(),
            None,
            Some(ARCHIVE_VERSION.to_string())
        ))],
        "单删正例必须恰好删除请求指定的单条（带工具身份与用户确认版本）"
    );

    // 清空正例：显式 all=1 且 agent_type=all → None
    let (status, body) = call(
        &app,
        req(
            "DELETE",
            &format!("{GUARDED_ARCHIVE_DELETE}?all=1&expectedHostId={HOST_ID}&agent_type=all"),
            None,
        ),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        probes.archive_deletes.lock().unwrap().as_slice(),
        &[
            Some((
                SESSION_ID.to_string(),
                "codex".to_string(),
                None,
                Some(ARCHIVE_VERSION.to_string())
            )),
            None
        ],
        "显式 all=1 才允许清空全部（批量不绑定行版本）"
    );
}

/// **I6 负例**：单删缺 `agent_type` → 400 `identity_required`，删除缝零调用。
/// 这是旧客户端（只带 session_id + host）会看到的形态：可识别原因，绝不按裸 id 删。
#[tokio::test]
async fn c04_guarded_delete_single_without_agent_type_rejects_before_side_effect() {
    let (state, probes) = state_with_probes();
    let app = router(state);

    let (status, body) = call(
        &app,
        req(
            "DELETE",
            &format!("{GUARDED_ARCHIVE_DELETE}?session_id={SESSION_ID}&expectedHostId={HOST_ID}"),
            None,
        ),
    )
    .await;

    probes.assert_zero_side_effects("单删缺 agent_type");
    assert_eq!(status, 400, "缺工具身份必须 400：{body}");
    let value: serde_json::Value = serde_json::from_str(&body).expect("合法 JSON 回执");
    assert_eq!(value["error"], "identity_required", "{body}");
    assert_eq!(value["reasonCode"], "identity_required", "{body}");
}

/// **I6 负例**：批量清空缺 `agent_type` → 400，删除缝零调用（批量同样不得跨工具清空）。
#[tokio::test]
async fn c04_guarded_delete_all_without_agent_type_rejects_before_side_effect() {
    let (state, probes) = state_with_probes();
    let app = router(state);

    let (status, body) = call(
        &app,
        req(
            "DELETE",
            &format!("{GUARDED_ARCHIVE_DELETE}?all=1&expectedHostId={HOST_ID}"),
            None,
        ),
    )
    .await;

    probes.assert_zero_side_effects("批量清空缺 agent_type");
    assert_eq!(status, 400, "缺工具身份必须 400：{body}");
    let value: serde_json::Value = serde_json::from_str(&body).expect("合法 JSON 回执");
    assert_eq!(value["error"], "identity_required", "{body}");
}

#[tokio::test]
async fn c04_guarded_close_hide_unhide_reject_missing_host_before_side_effect() {
    let (state, probes) = state_with_probes();
    let app = router(state);

    for path in [GUARDED_CLOSE, GUARDED_HIDE, GUARDED_UNHIDE] {
        let body = serde_json::json!({ "sessionId": SESSION_ID }).to_string();
        let (status, response_body) = call(&app, req("POST", path, Some(&body))).await;
        probes.assert_zero_side_effects(&format!("{path} 缺 expectedHostId"));
        assert_host_changed(status, &response_body, "");
    }
}

#[tokio::test]
async fn c04_guarded_close_hide_unhide_reject_foreign_host_before_side_effect() {
    let (state, probes) = state_with_probes();
    let app = router(state);

    for path in [GUARDED_CLOSE, GUARDED_HIDE, GUARDED_UNHIDE] {
        let body = serde_json::json!({
            "sessionId": SESSION_ID,
            "expectedHostId": "other-host",
        })
        .to_string();
        let (status, response_body) = call(&app, req("POST", path, Some(&body))).await;
        probes.assert_zero_side_effects(&format!("{path} 外来 expectedHostId"));
        assert_host_changed(status, &response_body, "other-host");
    }
}

// ==== 跨工具同 sessionId 二义性 / 来源快照降级（只补测试）====
//
// 会话 id 只在工具内唯一（与 watcher / inject queue 的复合键口径一致）：快照或
// 归档里出现同 id 不同工具时，关闭/隐藏/取消隐藏/历史删除都不得按 `.find`
// 撞到的第一个对象出手。二义性用例先断言副作用缝零调用，再看回执；正例用唯一
// id 锁既有语义。具体拒绝码不锁死（400/404/409 均可），安全面只看「出手前拒绝」。

fn assert_ambiguity_fail_closed(status: u16, body: &str, scene: &str) {
    assert!(
        matches!(status, 400 | 404 | 409),
        "{scene}: 跨工具同 ID 二义性必须在副作用前 fail-closed（400/404/409 均可），\
         实际 {status}: {body}"
    );
}

/// 关闭：同 id 的 codex/claude 两个 CLI 会话并存 → 不得按第一个匹配杀进程。
#[tokio::test]
async fn c04_guarded_close_same_session_id_across_tools_never_kills_decoy() {
    let (state, probes) = state_with_probes_and(C04Fixture {
        sessions: vec![
            session(SESSION_ID, AgentType::Codex, 7301, ProcessForm::Cli),
            session(SESSION_ID, AgentType::Claude, 7302, ProcessForm::Cli),
        ],
        ..C04Fixture::default()
    });
    let app = router(state);
    let body = serde_json::json!({
        "sessionId": SESSION_ID,
        "expectedHostId": HOST_ID,
    })
    .to_string();

    let (status, response_body) = call(&app, req("POST", GUARDED_CLOSE, Some(&body))).await;

    probes.assert_zero_side_effects("跨工具同 ID 关闭二义性");
    assert_ambiguity_fail_closed(status, &response_body, "跨工具同 ID 关闭二义性");
    assert_eq!(status, 400, "{response_body}");
    assert!(response_body.contains("tool_required"), "{response_body}");
    let scoped =
        serde_json::json!({"sessionId":SESSION_ID,"expectedHostId":HOST_ID,"agentType":"claude"})
            .to_string();
    let (status, body) = call(&app, req("POST", GUARDED_CLOSE, Some(&scoped))).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        probes.session_closes.lock().unwrap().as_slice(),
        &[7302],
        "必须关闭请求指定的工具，不能选第一张卡"
    );
}

/// 关闭正例：唯一 id 的 CLI 会话仍按原语义杀一次（防止「一律拒绝」的假修复）。
#[tokio::test]
async fn c04_guarded_close_unique_cli_session_still_kills_once() {
    let (state, probes) = state_with_probes_and(C04Fixture {
        sessions: vec![session(
            SESSION_ID,
            AgentType::Claude,
            7303,
            ProcessForm::Cli,
        )],
        ..C04Fixture::default()
    });
    let app = router(state);
    let body = serde_json::json!({
        "sessionId": SESSION_ID,
        "expectedHostId": HOST_ID,
        "agentType":"claude",
    })
    .to_string();

    let (status, response_body) = call(&app, req("POST", GUARDED_CLOSE, Some(&body))).await;

    assert_eq!(status, 200, "{response_body}");
    assert_eq!(
        probes.session_closes.lock().unwrap().as_slice(),
        &[7303u32],
        "唯一命中时 pid 应取自活快照且只杀一次"
    );
}

/// 关闭前来源快照降级：数据里即使有匹配会话，也不得作为杀进程证据。
#[tokio::test]
async fn c04_guarded_close_degraded_source_snapshot_never_kills() {
    let (state, probes) = state_with_probes_and(C04Fixture {
        sessions: vec![session(
            SESSION_ID,
            AgentType::Claude,
            7304,
            ProcessForm::Cli,
        )],
        degraded: true,
        ..C04Fixture::default()
    });
    let app = router(state);
    let body = serde_json::json!({
        "sessionId": SESSION_ID,
        "expectedHostId": HOST_ID,
        "agentType":"claude",
    })
    .to_string();

    let (status, response_body) = call(&app, req("POST", GUARDED_CLOSE, Some(&body))).await;

    let kills = probes.session_closes.lock().unwrap();
    assert!(
        kills.is_empty(),
        "降级来源快照不得作为杀进程证据，实际 pid={:?}",
        kills.as_slice()
    );
    drop(kills);
    assert_eq!(status, 409, "{response_body}");
    assert!(response_body.contains("not_ready"), "{response_body}");
}

/// 隐藏：同 id 的 codex/claude 两个 APP 会话并存 → 不得 mark_read/隐藏任一。
#[tokio::test]
async fn c04_guarded_hide_same_session_id_across_tools_never_hides_decoy() {
    let (state, probes) = state_with_probes_and(C04Fixture {
        sessions: vec![
            session(SESSION_ID, AgentType::Codex, 7305, ProcessForm::App),
            session(SESSION_ID, AgentType::Claude, 7306, ProcessForm::App),
        ],
        ..C04Fixture::default()
    });
    let app = router(state);
    let body = serde_json::json!({
        "sessionId": SESSION_ID,
        "expectedHostId": HOST_ID,
        "agentType":"codex",
    })
    .to_string();

    let (status, response_body) = call(&app, req("POST", GUARDED_HIDE, Some(&body))).await;

    probes.assert_zero_side_effects("跨工具同 ID 隐藏二义性");
    assert_ambiguity_fail_closed(status, &response_body, "跨工具同 ID 隐藏二义性");
}

/// 隐藏正例：唯一 id 的 APP 会话仍 mark_read + 写隐藏集各一次。
#[tokio::test]
async fn c04_guarded_hide_unique_app_session_still_hides_once() {
    let (state, probes) = state_with_probes_and(C04Fixture {
        sessions: vec![session(
            SESSION_ID,
            AgentType::Codex,
            7307,
            ProcessForm::App,
        )],
        ..C04Fixture::default()
    });
    let app = router(state);
    let body = serde_json::json!({
        "sessionId": SESSION_ID,
        "expectedHostId": HOST_ID,
        "agentType":"codex",
    })
    .to_string();

    let (status, response_body) = call(&app, req("POST", GUARDED_HIDE, Some(&body))).await;

    assert_eq!(status, 200, "{response_body}");
    assert_eq!(
        probes.unread_mark_reads.lock().unwrap().as_slice(),
        &[("codex".to_string(), SESSION_ID.to_string())],
        "唯一命中时 mark_read 必须用命中会话的工具 id"
    );
    assert_eq!(
        probes.hidden_hides.lock().unwrap().as_slice(),
        &[SESSION_ID.to_string()],
        "唯一命中时隐藏集只写一次"
    );
}

/// 取消隐藏：同 id 的 codex/claude 两个 APP 会话并存 → 不得解除隐藏。
#[tokio::test]
async fn c04_guarded_unhide_same_session_id_across_tools_never_unhides_decoy() {
    let (state, probes) = state_with_probes_and(C04Fixture {
        sessions: vec![
            session(SESSION_ID, AgentType::Codex, 7308, ProcessForm::App),
            session(SESSION_ID, AgentType::Claude, 7309, ProcessForm::App),
        ],
        hidden_ids: vec![SESSION_ID.to_string()],
        ..C04Fixture::default()
    });
    let app = router(state);
    let body = serde_json::json!({
        "sessionId": SESSION_ID,
        "expectedHostId": HOST_ID,
        "agentType":"codex",
    })
    .to_string();

    let (status, response_body) = call(&app, req("POST", GUARDED_UNHIDE, Some(&body))).await;

    probes.assert_zero_side_effects("跨工具同 ID 取消隐藏二义性");
    assert_ambiguity_fail_closed(status, &response_body, "跨工具同 ID 取消隐藏二义性");
}

/// 取消隐藏正例：唯一 id 仍按原语义解除一次（removed=1）。
#[tokio::test]
async fn c04_guarded_unhide_unique_session_still_unhides_once() {
    let (state, probes) = state_with_probes_and(C04Fixture {
        sessions: vec![session(
            SESSION_ID,
            AgentType::Codex,
            7310,
            ProcessForm::App,
        )],
        hidden_ids: vec![SESSION_ID.to_string()],
        ..C04Fixture::default()
    });
    let app = router(state);
    let body = serde_json::json!({
        "sessionId": SESSION_ID,
        "expectedHostId": HOST_ID,
        "agentType":"codex",
    })
    .to_string();

    let (status, response_body) = call(&app, req("POST", GUARDED_UNHIDE, Some(&body))).await;

    assert_eq!(status, 200, "{response_body}");
    assert_eq!(
        probes.hidden_unhides.lock().unwrap().as_slice(),
        &[SESSION_ID.to_string()],
        "唯一命中时解除隐藏只写一次"
    );
}

/// 同名会话可以按工具和实例并存，同一个三元主键不可重复。
#[test]
fn c04_archive_is_unique_by_session_instance_and_tool() {
    let store = DeviceStore::memory();
    store.with(|conn| {
        let insert = "INSERT INTO session_archive (session_id, instance_key, agent_type, project_path, project_name, last_status, first_seen, last_seen, updated_at) VALUES (?1, ?2, ?3, '', '', '', '', '', '')";
        for (instance,tool) in [("","codex"),("","claude"),("host-a","dsh"),("host-b","dsh")] {
            assert_eq!(conn.execute(insert,[SESSION_ID,instance,tool]).unwrap(),1);
            assert!(conn.execute(insert,[SESSION_ID,instance,tool]).is_err());
        }
        let count:i64=conn.query_row("SELECT COUNT(*) FROM session_archive WHERE session_id=?1",[SESSION_ID],|row|row.get(0)).unwrap();
        assert_eq!(count,4);
    });
}

/// 历史删除正例：唯一 id 的归档行仍按原语义删除一次。
/// **I6 契约演进（2026-12-02）**：请求必须带 `agent_type`（身份条件）；「唯一命中
/// 删除一次」的意图不变。旧形态 `?session_id=X&expectedHostId=X` 现在会得到 400。
/// **T01（2026-12-04）**：单删还必须带 `expected_last_seen`（= 夹具行实际
/// `last_seen`，单源常量 `ARCHIVE_VERSION`），版本随 target 透传到删除缝。
#[tokio::test]
async fn c04_guarded_archive_delete_unique_session_still_deletes_once() {
    let (state, probes) = state_with_probes_and(C04Fixture {
        archive_rows: vec![archive_row(SESSION_ID, "codex")],
        ..C04Fixture::default()
    });
    let app = router(state);
    let uri = format!(
        "{GUARDED_ARCHIVE_DELETE}?session_id={SESSION_ID}&expectedHostId={HOST_ID}&agent_type=codex&expected_last_seen={ARCHIVE_VERSION_QUERY}"
    );

    let (status, response_body) = call(&app, req("DELETE", &uri, None)).await;

    assert_eq!(status, 200, "{response_body}");
    let value: serde_json::Value = serde_json::from_str(&response_body).expect("合法 JSON 回执");
    assert_eq!(
        value,
        serde_json::json!({ "ok": true, "deleted": 1 }),
        "{response_body}"
    );
    assert_eq!(
        probes.archive_deletes.lock().unwrap().as_slice(),
        &[Some((
            SESSION_ID.to_string(),
            "codex".to_string(),
            None,
            Some(ARCHIVE_VERSION.to_string())
        ))],
        "唯一命中时归档删除缝收到请求指定的单条（带工具身份与用户确认版本）"
    );
}

#[tokio::test]
async fn visibility_requires_live_tool_and_dsh_instance_before_any_write() {
    for route in [GUARDED_HIDE, GUARDED_UNHIDE] {
        let mut dsh = session(SESSION_ID, AgentType::Dsh, 7400, ProcessForm::App);
        dsh.dsh_instance_id = Some("instance-a".into());
        let (state, probes) = state_with_probes_and(C04Fixture {
            sessions: vec![dsh],
            ..Default::default()
        });
        let app = router(state);
        for (agent, instance, expected) in [
            ("", None, 400),
            ("claude", None, 409),
            ("dsh", None, 409),
            ("dsh", Some("instance-b"), 409),
            ("dsh", Some(" "), 409),
        ] {
            let body=serde_json::json!({"sessionId":SESSION_ID,"agentType":agent,"instanceId":instance,"expectedHostId":HOST_ID}).to_string();
            let (status, body) = call(&app, req("POST", route, Some(&body))).await;
            assert_eq!(status, expected, "{route}: {body}");
            probes.assert_zero_side_effects(route);
        }
        let body=serde_json::json!({"sessionId":SESSION_ID,"agentType":"dsh","instanceId":"instance-a","expectedHostId":HOST_ID}).to_string();
        let (status, body) = call(&app, req("POST", route, Some(&body))).await;
        assert_eq!(status, 200, "{body}");
        assert_eq!(
            probes.hidden_hides.lock().unwrap().len() + probes.hidden_unhides.lock().unwrap().len(),
            1
        );
    }
}

#[tokio::test]
async fn unhide_missing_live_session_never_removes_hidden_record() {
    let (state, probes) = state_with_probes_and(C04Fixture {
        sessions: vec![],
        hidden_ids: vec![SESSION_ID.into()],
        ..Default::default()
    });
    let app = router(state);
    let body =
        serde_json::json!({"sessionId":SESSION_ID,"agentType":"codex","expectedHostId":HOST_ID})
            .to_string();
    let (status, body) = call(&app, req("POST", "/m/api/v1/session-unhide", Some(&body))).await;
    assert_eq!(status, 404, "{body}");
    probes.assert_zero_side_effects("缺少活会话");
}
