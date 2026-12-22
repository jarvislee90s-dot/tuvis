//! C04 / C-6 + I6 + C-1：会话目标身份（host + tool + session_id）在**生产入口**的契约。
//!
//! 背景（2026-12-02 复审 C-6 / I6 / C-1）：`session_id` 只在工具内唯一，队列行本身
//! 携带 `agent_type`，归档主键还包括工具和实例。只按
//! `session_id` 出手的端点会在「同 id 不同工具」时混列、错写、误删。
//!
//! 本文件锁定三类事实，全部在真实 router + 真实 DAO/内存库上取数：
//! 1. **C-6 通用发送与队列**：请求缺 `agentType` → 400 `tool_required` 且零入队；
//!    同 id 另一工具的会话 → 409 `tool_mismatch` 且零入队；同 id 双工具并存时
//!    列表按工具隔离、交换枚举顺序后仍不混列，点名操作点不中别人的行。
//! 2. **C-1 附件上传**：缺宿主 → 409 `host_changed`；缺工具 → 400 `tool_required`；
//!    同 id 属于别的工具 → 409 `tool_mismatch`；三者都必须在落盘之前（目标目录里
//!    **零文件**）。
//! 3. **I6 归档删除**：缺 `agent_type` → 400 `identity_required` 且删除缝零调用；
//!    同名会话被另一工具重用后，旧身份删除影响 0 行、新行仍在；
//!    正确身份删除恰好一次。
//!
//! 隔离纪律：`DeviceStore::memory()` + 注入式 host/session 源；附件用例在
//! `test_support::temp_dir` 下建临时项目目录（零真实 `~/.tuvis`、零真实进程）。

use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::Router;
use http_body_util::BodyExt;
use multi_agents_manager_lib::database::ArchiveDeleteTarget;
use multi_agents_manager_lib::remote::pairing::{persist_device, DeviceStore, NewDevice};
use multi_agents_manager_lib::remote::server::{
    router, ArchiveDeleteFn, CreateTaskHub, RemoteState, SseRegistry,
};
use multi_agents_manager_lib::session::{
    AgentType, ProcessForm, Session, SessionStatus, SessionsResponse,
};
use tower::ServiceExt;

/// 本地临时目录（唯一性 = pid + 进程内原子序号；Drop 时清理）。集成测试不能访问
/// crate-private 的 `test_support`，这里按同口径自带一份最小实现。
struct TempDir(std::path::PathBuf);

impl TempDir {
    fn new(prefix: &str) -> Self {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQ: AtomicU64 = AtomicU64::new(1);
        let dir = std::env::temp_dir().join(format!(
            "{prefix}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).expect("建临时目录");
        Self(dir)
    }

    fn path(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

const DEVICE_COOKIE: &str = "mam_device=c04scopeddevice000000000001";
const DEVICE_ID: &str = "c04scopeddevice000000000001";
const HOST_ID: &str = "c04-scoped-host-stable";
const SHARED_SID: &str = "c04-scoped-shared";

fn session(id: &str, tool: AgentType, pid: u32, cwd: &str) -> Session {
    Session {
        dsh_instance_id: None,
        dsh_subagent: None,
        pending_object_id: None,
        status_uncertain: None,
        status_reason: None,

        id: id.into(),
        agent_type: tool,
        project_name: "c04-scoped".into(),
        project_path: cwd.into(),
        title: None,
        git_branch: None,
        github_url: None,
        status: SessionStatus::Idle,
        last_message: None,
        last_message_role: None,
        last_message_subagent_report: false,
        flap_from_subagent_activity: false,
        last_activity_at: "2026-12-02T00:00:00Z".into(),
        pid,
        cpu_usage: 0.0,
        active_subagent_count: 0,
        form: ProcessForm::Cli,
        jump_supported: false,
        unread: false,
        turn_termination: Default::default(),
        unread_turned_green_at_ms: None,
    }
}

/// I6 / T01：删除缝实参 = «身份 + 版本条件描述»。`None` = 清空全部；
/// `Some` = (sid, tool, 可选目录, 可选版本原文)。
type ArchiveDeleteCall = Option<(String, String, Option<String>, Option<String>)>;

/// 生产装配的最小变体：内存库 + 注入式会话/宿主源 + 记录型注入器与归档缝。
struct Harness {
    state: Arc<RemoteState>,
    injector: Arc<RecordingInjector>,
    archive_deletes: Arc<Mutex<Vec<ArchiveDeleteCall>>>,
}

fn harness(sessions: Vec<Session>) -> Harness {
    let store = DeviceStore::memory();
    store.with(|conn| {
        persist_device(
            conn,
            &NewDevice {
                id: DEVICE_ID.into(),
                name: "c04-scoped".into(),
                ua: "c04-scoped-test".into(),
                origin_ip: "127.0.0.1".into(),
                via: "lan".into(),
                paired_at: chrono::Utc::now().timestamp_millis(),
            },
        )
        .expect("种子设备");
    });
    let injector = Arc::new(RecordingInjector::default());
    let archive_deletes = Arc::new(Mutex::new(Vec::new()));
    let recorded = archive_deletes.clone();
    let archive_delete: Arc<ArchiveDeleteFn> =
        Arc::new(move |target: Option<&ArchiveDeleteTarget>| {
            recorded
                .lock()
                .expect("测试单线程持锁")
                .push(target.map(|t| {
                    (
                        t.session_id.clone(),
                        t.agent_type.clone(),
                        t.project_path.clone(),
                        t.expected_last_seen.clone(),
                    )
                }));
            1
        });
    let src = sessions.clone();
    let fresh = sessions;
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
        capability_table: multi_agents_manager_lib::inject::capability::new_table(),
        session_source: Box::new(move || SessionsResponse {
            total_count: src.len(),
            waiting_count: 0,
            sessions: src.clone(),
        }),
        fresh_session_snapshot: Box::new(move |_| {
            multi_agents_manager_lib::adapter::scan_bus::FreshSnapshot {
                window_creations: Default::default(),
                version: 1,

                data: SessionsResponse {
                    total_count: fresh.len(),
                    waiting_count: 0,
                    sessions: fresh.clone(),
                },
                epoch: 0,
                degraded: false,
                scanned_at: std::time::Instant::now(),
                relay_observations: Vec::new(),
            }
        }),
        store,
        injector: injector.clone(),
        resume_spawner: Arc::new(|_: &multi_agents_manager_lib::inject::resume::SpawnSpec| Ok(())),
        create_hub: Arc::new(CreateTaskHub::stub()),
        archive_source: Box::new(Vec::new),
        archive_delete,
        confirm_probe: Arc::new(|_, _, _| true),
        dialog_probe: Arc::new(|_, _| None),
        screen_probe: Arc::new(|_, _| None),
        host_source: Box::new(|| {
            serde_json::json!({
                "host": {
                    "hostId": HOST_ID,
                    "name": "c04-scoped-host",
                    "platform": "macos",
                    "version": "0.0.0-test"
                },
                "enabledTools": ["claude", "codex", "kimi"]
            })
        }),
        confirm_source: Box::new(|_, _, _| Err("测试桩：未注入严格确认源".to_string())),
        message_source: Box::new(|_, _, _| Err("测试桩：未注入内容源".to_string())),
        path_source: Box::new(|_, _, _| (Vec::new(), false)),
        watcher_tx: tokio::sync::broadcast::channel(64).0,
        board_hidden_ids: Box::new(Vec::new),
        board_hidden_hide: Arc::new(|_| 0usize),
        board_hidden_unhide: Arc::new(|_| 0usize),
        unread_mark_read: Arc::new(|_, _, _| ()),
        session_close: Arc::new(|_| Ok(())),
        sse_registry: Arc::new(SseRegistry::default()),
        max_devices_source: Box::new(|| 3),
        pin_limiter: Mutex::new(multi_agents_manager_lib::remote::pin::PinRateLimiter::new()),
        global_pin_limiter: Mutex::new(
            multi_agents_manager_lib::remote::pin::PinRateLimiter::global(),
        ),
        pin_source: Box::new(|| Some("1234".to_string())),
        now_source: std::sync::Arc::new(|| chrono::Utc::now().timestamp_millis()),
        via_hosts_source: Box::new(|| None),
        rate_bucket_channels_source: Box::new(Vec::new),
        home_source: Box::new(|| None),
        pairing_counter: Box::new(Vec::new),
        codex_control: multi_agents_manager_lib::remote::codex_ipc::CodexControlHub::disabled_arc(),
        desktop_language: Default::default(),
    });
    Harness {
        state,
        injector,
        archive_deletes,
    }
}

/// 记录型注入器：任何一次真实注入都会留下 (pid, text)——「零投递」的第一现场证据。
#[derive(Default)]
struct RecordingInjector {
    calls: Mutex<Vec<(u32, String)>>,
}

impl multi_agents_manager_lib::inject::engine::Injector for RecordingInjector {
    fn name(&self) -> &'static str {
        "c04-recording"
    }
    fn locate_and_inject(&self, pid: u32, text: &str) -> Result<(), String> {
        self.calls
            .lock()
            .expect("测试单线程持锁")
            .push((pid, text.into()));
        Ok(())
    }
    fn locate_and_send_key_inner(&self, pid: u32, key: &str) -> Result<(), String> {
        self.calls.lock().unwrap().push((pid, format!("key:{key}")));
        Ok(())
    }
}

impl RecordingInjector {
    fn calls(&self) -> Vec<(u32, String)> {
        self.calls.lock().expect("测试单线程持锁").clone()
    }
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

// ============================================================
// C-6：通用发送 / 列表 / 点名操作的工具隔离
// ============================================================

/// 发送缺 `agentType`（旧客户端形态）→ 400 `tool_required`，且零入队、零注入。
#[tokio::test]
async fn send_without_agent_type_is_rejected_before_any_write() {
    let h = harness(vec![session(SHARED_SID, AgentType::Claude, 9001, "/tmp/a")]);
    let app = router(h.state.clone());
    let body = serde_json::json!({
        "sessionId": SHARED_SID,
        "text": "旧客户端消息",
        "expectedHostId": HOST_ID,
    })
    .to_string();

    let (status, response) = call(&app, req("POST", "/m/api/v1/session-send", Some(&body))).await;

    assert_eq!(status, 400, "缺工具身份必须 400：{response}");
    let value: serde_json::Value = serde_json::from_str(&response).expect("合法 JSON");
    assert_eq!(value["error"], "tool_required", "{response}");
    assert!(
        h.injector.calls().is_empty(),
        "被拒绝的发送不得注入任何正文"
    );
    // 队列也必须为空（零入队）：走工具范围的列表接口读。
    let q = format!("/m/api/v1/session-queue?session_id={SHARED_SID}&expected_host_id={HOST_ID}&agent_type=claude");
    let (qstatus, qbody) = call(&app, req("GET", &q, None)).await;
    assert_eq!(qstatus, 200, "{qbody}");
    let items: serde_json::Value = serde_json::from_str(&qbody).expect("合法 JSON");
    assert_eq!(
        items["items"].as_array().map(Vec::len),
        Some(0),
        "拒绝的发送不得留下队列行：{qbody}"
    );
}

/// 发送指向同 id 但属于另一工具的会话 → 409 `tool_mismatch`，零注入、零入队。
#[tokio::test]
async fn send_to_other_tools_session_is_tool_mismatch_and_writes_nothing() {
    let h = harness(vec![session(SHARED_SID, AgentType::Codex, 9002, "/tmp/b")]);
    let app = router(h.state.clone());
    let body = serde_json::json!({
        "sessionId": SHARED_SID,
        "text": "本应写进 claude 的正文",
        "expectedHostId": HOST_ID,
        "agentType": "claude",
    })
    .to_string();

    let (status, response) = call(&app, req("POST", "/m/api/v1/session-send", Some(&body))).await;

    assert_eq!(status, 409, "工具不符必须 409：{response}");
    let value: serde_json::Value = serde_json::from_str(&response).expect("合法 JSON");
    assert_eq!(value["error"], "tool_mismatch", "{response}");
    assert!(h.injector.calls().is_empty(), "错工具的会话不得收到正文");
    let q = format!("/m/api/v1/session-queue?session_id={SHARED_SID}&expected_host_id={HOST_ID}&agent_type=claude");
    let (status, qbody) = call(&app, req("GET", &q, None)).await;
    assert_eq!(
        status, 404,
        "没有对应工具的活会话或队列行，不得泄露其他工具的数据：{qbody}"
    );
    let total: i64 = h.state.store.with(|conn| {
        conn.query_row(
            "SELECT COUNT(*) FROM inject_queue WHERE session_id=?1",
            [SHARED_SID],
            |row| row.get(0),
        )
        .unwrap()
    });
    assert_eq!(total, 0, "错工具发送不得在任一队列留行");
}

/// 支持终端的主机经真实发送入口排队。Linux 先证实平台拒绝且无写入，
/// 再用同一 DAO 构造已有队列，列表与撤回仍全程走受保护的 HTTP 路由。
async fn enqueue_for_scope_test(h: &Harness, app: &Router, tool: &str, text: &str) -> i64 {
    let body = serde_json::json!({
        "sessionId": SHARED_SID,
        "text": text,
        "expectedHostId": HOST_ID,
        "agentType": tool,
        "queueOnly": true,
    })
    .to_string();
    let (status, response) = call(app, req("POST", "/m/api/v1/session-send", Some(&body))).await;
    let receipt: serde_json::Value = serde_json::from_str(&response).expect("合法 JSON");
    if cfg!(any(windows, target_os = "macos")) {
        assert_eq!(status, 200, "{tool} 入队失败：{response}");
        return receipt["itemId"].as_i64().expect("queued 必须带 itemId");
    }
    assert_eq!(status, 403, "{response}");
    assert_eq!(receipt["reasonCode"], "platform");
    assert!(h.injector.calls().is_empty());
    h.state.store.with(|conn| {
        use multi_agents_manager_lib::database::dao::inject_queue;
        assert!(inject_queue::visible_for_session_tool_conn(conn, SHARED_SID, tool).is_empty());
        let id =
            inject_queue::enqueue_conn(conn, SHARED_SID, tool, DEVICE_ID, "c04-scoped", text, 1000);
        assert!(id > 0);
        id
    })
}

/// 同 id 双工具并存、交换枚举顺序：列表按工具隔离，**两个方向都不混列**。
#[tokio::test]
async fn queue_list_isolates_same_session_id_across_tools_in_both_orders() {
    // 顺序 1：claude 在前；顺序 2：codex 在前。两次都必须只看到本工具的行。
    for sessions in [
        vec![
            session(SHARED_SID, AgentType::Claude, 9101, "/tmp/claude-dir"),
            session(SHARED_SID, AgentType::Codex, 9102, "/tmp/codex-dir"),
        ],
        vec![
            session(SHARED_SID, AgentType::Codex, 9102, "/tmp/codex-dir"),
            session(SHARED_SID, AgentType::Claude, 9101, "/tmp/claude-dir"),
        ],
    ] {
        let h = harness(sessions);
        let app = router(h.state.clone());

        // 分别向两个工具各入队一条（模拟两端各自的发送）。
        for (tool, text) in [("claude", "claude 的消息"), ("codex", "codex 的消息")] {
            enqueue_for_scope_test(&h, &app, tool, text).await;
        }

        for (tool, own, forbidden) in [
            ("claude", "claude 的消息", "codex 的消息"),
            ("codex", "codex 的消息", "claude 的消息"),
        ] {
            let uri = format!("/m/api/v1/session-queue?session_id={SHARED_SID}&expected_host_id={HOST_ID}&agent_type={tool}");
            let (status, body) = call(&app, req("GET", &uri, None)).await;
            assert_eq!(status, 200, "{body}");
            let value: serde_json::Value = serde_json::from_str(&body).expect("合法 JSON");
            let items = value["items"].as_array().expect("items 数组");
            assert_eq!(items.len(), 1, "{tool} 队列必须只有一条：{body}");
            let content = items[0]["content"].as_str().unwrap_or("");
            assert!(content.contains(own), "{tool} 队列必须含本工具正文：{body}");
            assert!(
                !content.contains(forbidden),
                "{tool} 队列混入了另一工具的正文：{body}"
            );
            assert_eq!(items[0]["position"], 1, "位次必须按本工具队列计算：{body}");
        }
    }
}

/// 队列视图缺 `agent_type` → 400 `tool_required`（不回退混列视图）。
#[tokio::test]
async fn queue_list_without_agent_type_is_rejected() {
    let h = harness(vec![session(SHARED_SID, AgentType::Claude, 9201, "/tmp/a")]);
    let app = router(h.state.clone());
    let uri = format!("/m/api/v1/session-queue?session_id={SHARED_SID}&expected_host_id={HOST_ID}");
    let (status, body) = call(&app, req("GET", &uri, None)).await;
    assert_eq!(status, 400, "缺工具身份必须 400：{body}");
    let value: serde_json::Value = serde_json::from_str(&body).expect("合法 JSON");
    assert_eq!(value["error"], "tool_required", "{body}");
}

/// 点名撤回：同 id 双工具并存时，用错工具只能得到 404，另一工具的行原样保留。
#[tokio::test]
async fn retract_with_wrong_tool_cannot_touch_other_tools_row() {
    let h = harness(vec![
        session(SHARED_SID, AgentType::Claude, 9301, "/tmp/claude-dir"),
        session(SHARED_SID, AgentType::Codex, 9302, "/tmp/codex-dir"),
    ]);
    let app = router(h.state.clone());

    // codex 侧入队一条，取到它的 itemId。
    let item_id = enqueue_for_scope_test(&h, &app, "codex", "codex 独占的行").await;

    // 用 claude 的身份撤回 codex 的行 → 404（归属不含该行）。
    let retract = serde_json::json!({
        "sessionId": SHARED_SID,
        "itemId": item_id,
        "expectedHostId": HOST_ID,
        "agentType": "claude",
    })
    .to_string();
    let (status, response) = call(
        &app,
        req("POST", "/m/api/v1/session-queue/retract", Some(&retract)),
    )
    .await;
    assert_eq!(status, 404, "错工具不得撤回别人的行：{response}");

    // codex 的行必须仍在（同工具列表可见）。
    let uri = format!("/m/api/v1/session-queue?session_id={SHARED_SID}&expected_host_id={HOST_ID}&agent_type=codex");
    let (_, body) = call(&app, req("GET", &uri, None)).await;
    let value: serde_json::Value = serde_json::from_str(&body).expect("合法 JSON");
    let items = value["items"].as_array().expect("items 数组");
    assert_eq!(items.len(), 1, "codex 的行必须保留：{body}");
    assert_eq!(items[0]["id"], item_id, "{body}");

    // 正确工具撤回 → 200 且行消失（控制组：证明拒绝不是「一律拒绝」的假修复）。
    let retract_ok = serde_json::json!({
        "sessionId": SHARED_SID,
        "itemId": item_id,
        "expectedHostId": HOST_ID,
        "agentType": "codex",
    })
    .to_string();
    let (status, response) = call(
        &app,
        req("POST", "/m/api/v1/session-queue/retract", Some(&retract_ok)),
    )
    .await;
    assert_eq!(status, 200, "{response}");
    let (_, body) = call(&app, req("GET", &uri, None)).await;
    let value: serde_json::Value = serde_json::from_str(&body).expect("合法 JSON");
    assert_eq!(
        value["items"].as_array().map(Vec::len),
        Some(0),
        "正确工具撤回后行必须消失：{body}"
    );
}

// ============================================================
// C-1：附件上传的 host + tool 身份门（落盘前拒绝）
// ============================================================

fn attachment_dir(project: &std::path::Path, sid: &str) -> std::path::PathBuf {
    project.join(".tuvis-attachments").join(sid)
}

fn attachments_written(project: &std::path::Path) -> usize {
    let root = project.join(".tuvis-attachments");
    if !root.exists() {
        return 0;
    }
    let mut count = 0;
    if let Ok(children) = std::fs::read_dir(&root) {
        for child in children.flatten() {
            if let Ok(entries) = std::fs::read_dir(child.path()) {
                count += entries.flatten().count();
            }
        }
    }
    count
}

/// 缺 `expected_host_id` → 409 `host_changed`，目标目录零文件。
#[tokio::test]
async fn attachment_without_host_is_rejected_before_any_write() {
    let project = TempDir::new("c04-attach-no-host");
    let h = harness(vec![session(
        SHARED_SID,
        AgentType::Claude,
        9401,
        &project.path().to_string_lossy(),
    )]);
    let app = router(h.state.clone());
    let uri = format!(
        "/m/api/v1/session-attachment?session_id={SHARED_SID}&name=a.png&agent_type=claude"
    );
    let (status, body) = call(&app, req("POST", &uri, Some("bytes"))).await;

    assert_eq!(status, 409, "缺宿主必须 409：{body}");
    let value: serde_json::Value = serde_json::from_str(&body).expect("合法 JSON");
    assert_eq!(value["error"], "host_changed", "{body}");
    assert_eq!(
        attachments_written(project.path()),
        0,
        "拒绝的请求必须零落盘"
    );
}

/// 缺 `agent_type` → 400 `tool_required`，目标目录零文件。
#[tokio::test]
async fn attachment_without_agent_type_is_rejected_before_any_write() {
    let project = TempDir::new("c04-attach-no-tool");
    let h = harness(vec![session(
        SHARED_SID,
        AgentType::Claude,
        9402,
        &project.path().to_string_lossy(),
    )]);
    let app = router(h.state.clone());
    let uri = format!(
        "/m/api/v1/session-attachment?session_id={SHARED_SID}&name=a.png&expected_host_id={HOST_ID}"
    );
    let (status, body) = call(&app, req("POST", &uri, Some("bytes"))).await;

    assert_eq!(status, 400, "缺工具必须 400：{body}");
    let value: serde_json::Value = serde_json::from_str(&body).expect("合法 JSON");
    assert_eq!(value["error"], "tool_required", "{body}");
    assert_eq!(
        attachments_written(project.path()),
        0,
        "拒绝的请求必须零落盘"
    );
}

/// 同 id 属于另一工具 → 409 `tool_mismatch`，**两个项目目录都零文件**
/// （反例 A/B：不能让 A 的上传写进 B 的目录，也不能写进 A 自己的目录）。
#[tokio::test]
async fn attachment_to_other_tools_session_writes_neither_directory() {
    let project_a = TempDir::new("c04-attach-a");
    let project_b = TempDir::new("c04-attach-b");
    // 只有 codex 会话（cwd = B）；请求声称要写 claude 的附件。
    let h = harness(vec![session(
        SHARED_SID,
        AgentType::Codex,
        9403,
        &project_b.path().to_string_lossy(),
    )]);
    let app = router(h.state.clone());
    let uri = format!(
        "/m/api/v1/session-attachment?session_id={SHARED_SID}&name=a.png&expected_host_id={HOST_ID}&agent_type=claude"
    );
    let (status, body) = call(&app, req("POST", &uri, Some("bytes"))).await;

    assert_eq!(status, 409, "工具不符必须 409：{body}");
    let value: serde_json::Value = serde_json::from_str(&body).expect("合法 JSON");
    assert_eq!(value["error"], "tool_mismatch", "{body}");
    assert_eq!(
        attachments_written(project_a.path()),
        0,
        "A 目录必须零写（本就不该被选中）"
    );
    assert_eq!(
        attachments_written(project_b.path()),
        0,
        "B 目录必须零写（旧实现会写到这里）"
    );
    assert!(
        !attachment_dir(project_b.path(), SHARED_SID).exists(),
        "B 的 .tuvis-attachments/<sid> 不得被创建"
    );
}

/// 正确身份（host + tool + sid）→ 200，文件恰好落进该工具会话的 cwd 一次。
#[tokio::test]
async fn attachment_with_matching_identity_writes_once_into_own_directory() {
    let project = TempDir::new("c04-attach-ok");
    let h = harness(vec![session(
        SHARED_SID,
        AgentType::Claude,
        9404,
        &project.path().to_string_lossy(),
    )]);
    let app = router(h.state.clone());
    let uri = format!(
        "/m/api/v1/session-attachment?session_id={SHARED_SID}&name=a.png&expected_host_id={HOST_ID}&agent_type=claude"
    );
    let (status, body) = call(&app, req("POST", &uri, Some("bytes"))).await;

    assert_eq!(status, 200, "{body}");
    let value: serde_json::Value = serde_json::from_str(&body).expect("合法 JSON");
    let path = value["path"].as_str().expect("path 字段");
    assert!(
        std::path::Path::new(path).starts_with(attachment_dir(project.path(), SHARED_SID)),
        "落盘位置必须是该会话目录：{path}"
    );
    assert_eq!(attachments_written(project.path()), 1, "恰好写入一个文件");
}

// ============================================================
// I6：归档删除的身份条件与原子性
// ============================================================

/// 单删缺 `agent_type` → 400 `identity_required`，删除缝零调用。
#[tokio::test]
async fn archive_delete_without_identity_is_rejected_before_side_effect() {
    let h = harness(vec![]);
    let app = router(h.state.clone());
    let uri = format!(
        "/m/api/v1/sessions-archived/guarded?session_id={SHARED_SID}&expectedHostId={HOST_ID}"
    );
    let (status, body) = call(&app, req("DELETE", &uri, None)).await;

    assert_eq!(status, 400, "缺身份必须 400：{body}");
    let value: serde_json::Value = serde_json::from_str(&body).expect("合法 JSON");
    assert_eq!(value["error"], "identity_required", "{body}");
    assert!(
        h.archive_deletes.lock().expect("测试单线程持锁").is_empty(),
        "身份门必须在删除缝之前短路"
    );
}

/// 批量清空缺 `agent_type` → 400，删除缝零调用（批量同样不得跨工具清空）。
#[tokio::test]
async fn archive_clear_without_identity_is_rejected_before_side_effect() {
    let h = harness(vec![]);
    let app = router(h.state.clone());
    let uri = format!("/m/api/v1/sessions-archived/guarded?all=1&expectedHostId={HOST_ID}");
    let (status, body) = call(&app, req("DELETE", &uri, None)).await;

    assert_eq!(status, 400, "{body}");
    let value: serde_json::Value = serde_json::from_str(&body).expect("合法 JSON");
    assert_eq!(value["error"], "identity_required", "{body}");
    assert!(h.archive_deletes.lock().expect("测试单线程持锁").is_empty());
}

/// 正确身份 + 用户确认版本单删：缝收到 `(sid, tool, 可选目录, 版本原文)`，恰好一次。
#[tokio::test]
async fn archive_delete_with_identity_reaches_seam_once() {
    let h = harness(vec![]);
    let app = router(h.state.clone());
    let uri = format!(
        "/m/api/v1/sessions-archived/guarded?session_id={SHARED_SID}&expectedHostId={HOST_ID}&agent_type=codex&project_path=%2Ftmp%2Fproj&expected_last_seen=2026-12-02T00%3A00%3A00%2B00%3A00"
    );
    let (status, body) = call(&app, req("DELETE", &uri, None)).await;

    assert_eq!(status, 200, "{body}");
    assert_eq!(
        h.archive_deletes.lock().expect("测试单线程持锁").as_slice(),
        &[Some((
            SHARED_SID.to_string(),
            "codex".to_string(),
            Some("/tmp/proj".to_string()),
            Some("2026-12-02T00:00:00+00:00".to_string())
        ))],
        "身份与版本条件必须原样送达删除缝"
    );
}

/// **T01**：单删缺 `expected_last_seen`（缺失 / 空串 / 空白）→ 400
/// `version_required`，删除缝零调用（fail closed，必须发生在任何副作用之前）。
#[tokio::test]
async fn archive_delete_without_version_is_rejected_before_side_effect() {
    let h = harness(vec![]);
    let app = router(h.state.clone());
    for suffix in ["", "&expected_last_seen=", "&expected_last_seen=%20%20"] {
        let uri = format!(
            "/m/api/v1/sessions-archived/guarded?session_id={SHARED_SID}&expectedHostId={HOST_ID}&agent_type=codex{suffix}"
        );
        let (status, body) = call(&app, req("DELETE", &uri, None)).await;
        assert_eq!(status, 400, "缺版本必须 400（{suffix}）：{body}");
        let value: serde_json::Value = serde_json::from_str(&body).expect("合法 JSON");
        assert_eq!(value["error"], "version_required", "{body}");
        assert_eq!(value["reasonCode"], "version_required", "{body}");
        assert!(
            h.archive_deletes.lock().expect("测试单线程持锁").is_empty(),
            "版本门必须在删除缝之前短路（{suffix}）"
        );
    }
}

#[tokio::test]
async fn i6_bulk_delete_only_removes_the_requested_tool() {
    use multi_agents_manager_lib::database::dao::archive::{
        delete_archive_conn, register_sessions_conn,
    };

    let conn = memory_conn();
    assert_eq!(
        register_sessions_conn(
            &conn,
            &[
                archive_session("claude-1", AgentType::Claude, "/tmp/p"),
                archive_session("codex-1", AgentType::Codex, "/tmp/p"),
            ]
        ),
        2
    );
    let db = Arc::new(Mutex::new(conn));
    let mut h = harness(vec![]);
    let db_for_delete = db.clone();
    Arc::get_mut(&mut h.state).expect("独占状态").archive_delete = Arc::new(move |target| {
        delete_archive_conn(&db_for_delete.lock().expect("数据库锁"), target)
    });
    let app = router(h.state.clone());
    let count = |tool: &str| -> i64 {
        db.lock()
            .expect("数据库锁")
            .query_row(
                "SELECT COUNT(*) FROM session_archive WHERE agent_type = ?1",
                [tool],
                |row| row.get(0),
            )
            .expect("查询归档")
    };
    for conflict in [
        "session_id=codex-1",
        "project_path=%2Ftmp%2Fp",
        // T01：批量清空不适用行版本；携带即冲突（不得静默忽略一个多出来的条件）
        "expected_last_seen=2026-12-02T00%3A00%3A00%2B00%3A00",
    ] {
        let uri = format!("/m/api/v1/sessions-archived/guarded?all=1&expectedHostId={HOST_ID}&agent_type=codex&{conflict}");
        let (status, body) = call(&app, req("DELETE", &uri, None)).await;
        assert_eq!(status, 400, "{body}");
        let value: serde_json::Value = serde_json::from_str(&body).expect("合法 JSON");
        assert_eq!(value["error"], "conflicting_scope", "{body}");
        assert_eq!(count("claude"), 1, "冲突请求必须保留 claude 归档");
        assert_eq!(count("codex"), 1, "冲突请求必须保留 codex 归档");
    }
    let uri = format!(
        "/m/api/v1/sessions-archived/guarded?all=1&expectedHostId={HOST_ID}&agent_type=codex"
    );
    let (status, body) = call(&app, req("DELETE", &uri, None)).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(count("claude"), 1, "清空 codex 时必须保留 claude 归档");
    assert_eq!(count("codex"), 0, "codex 归档必须删除");
    let uri = format!(
        "/m/api/v1/sessions-archived/guarded?all=1&expectedHostId={HOST_ID}&agent_type=claude"
    );
    let (status, body) = call(&app, req("DELETE", &uri, None)).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(count("claude"), 0, "claude 归档必须删除");
}

#[tokio::test]
async fn archive_delete_rejects_duplicate_scope_parameters_without_deleting() {
    use multi_agents_manager_lib::database::dao::archive::{
        delete_archive_conn, register_sessions_conn,
    };

    for query in [
        "all=1&agent_type=codex&agent_type=all",
        "all=0&all=1&agent_type=codex",
        "session_id=dsh-1&agent_type=dsh&instance_id=a&instance_id=b&expected_last_seen=1",
        // T01：版本键同样属安全字段——重复即歧义（否则后值覆盖前值）
        "session_id=codex-1&expected_last_seen=aaa&expected_last_seen=bbb",
    ] {
        let conn = memory_conn();
        assert_eq!(
            register_sessions_conn(
                &conn,
                &[
                    archive_session("claude-1", AgentType::Claude, "/tmp/p"),
                    archive_session("codex-1", AgentType::Codex, "/tmp/p"),
                ]
            ),
            2
        );
        let db = Arc::new(Mutex::new(conn));
        let mut h = harness(vec![]);
        let db_for_delete = db.clone();
        let calls = h.archive_deletes.clone();
        Arc::get_mut(&mut h.state).expect("独占状态").archive_delete = Arc::new(move |target| {
            calls.lock().unwrap().push(target.map(|t| {
                (
                    t.session_id.clone(),
                    t.agent_type.clone(),
                    t.project_path.clone(),
                    t.expected_last_seen.clone(),
                )
            }));
            delete_archive_conn(&db_for_delete.lock().unwrap(), target)
        });
        let app = router(h.state.clone());
        let uri = format!("/m/api/v1/sessions-archived/guarded?{query}&expectedHostId={HOST_ID}");
        let (status, body) = call(&app, req("DELETE", &uri, None)).await;
        let count: i64 = db
            .lock()
            .unwrap()
            .query_row(
                "SELECT COUNT(*) FROM session_archive WHERE agent_type IN ('claude', 'codex')",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(count, 2, "重复参数不得删除任何归档: {query}, {body}");
        assert!(
            h.archive_deletes.lock().unwrap().is_empty(),
            "重复参数不得调用删除缝"
        );
        assert_eq!(status, 400, "{body}");
        let value: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(value["error"], "ambiguous_scope");
        assert_eq!(value["reasonCode"], "ambiguous_scope");
        let uri = format!(
            "/m/api/v1/sessions-archived/guarded?all=1&agent_type=all&expectedHostId={HOST_ID}"
        );
        let (status, body) = call(&app, req("DELETE", &uri, None)).await;
        assert_eq!(status, 200, "{body}");
        let count: i64 = db
            .lock()
            .unwrap()
            .query_row("SELECT COUNT(*) FROM session_archive", [], |row| row.get(0))
            .unwrap();
        assert_eq!(count, 0, "明确的全库删除仍然生效");
    }
}

// ============================================================
// I6：旧工具的归档已移除，同名会话被另一工具重新注册，旧确认不得误删新行。

fn memory_conn() -> rusqlite::Connection {
    let conn = rusqlite::Connection::open_in_memory().expect("内存库");
    multi_agents_manager_lib::database::schema::init(&conn).unwrap();
    conn
}

fn archive_session(id: &str, tool: AgentType, cwd: &str) -> Session {
    session(id, tool, 0, cwd)
}

#[test]
fn i6_stale_identity_delete_after_registration_update_affects_zero_rows() {
    use multi_agents_manager_lib::database::dao::archive::{
        delete_archive_conn, query_archive_all_conn, register_sessions_conn,
    };

    let conn = memory_conn();
    // 用户看到并确认的旧记录：codex。
    assert_eq!(
        register_sessions_conn(
            &conn,
            &[archive_session(SHARED_SID, AgentType::Codex, "/tmp/p")]
        ),
        1
    );
    let old_version = query_archive_all_conn(&conn)[0].last_seen.clone();
    // 三元主键允许同名跨工具共存，先删除旧归档再模拟另一工具复用 ID。
    assert_eq!(delete_archive_conn(&conn, None), 1);
    let mut replaced = archive_session(SHARED_SID, AgentType::Kimi, "/tmp/p");
    replaced.title = Some("换成 kimi 后的标题".into());
    assert_eq!(
        register_sessions_conn(&conn, &[replaced]),
        1,
        "必须成功注册新工具"
    );
    let rows = query_archive_all_conn(&conn);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].agent_type, "kimi", "前置：行已换成新工具");
    let new_version = rows[0].last_seen.clone();

    // 旧确认（仍认为它是 codex，版本也停在旧值）→ 身份/版本不符，影响 0 行。
    let stale = ArchiveDeleteTarget {
        instance_key: None,
        session_id: SHARED_SID.into(),
        agent_type: "codex".into(),
        project_path: None,
        expected_last_seen: Some(old_version),
    };
    assert_eq!(
        delete_archive_conn(&conn, Some(&stale)),
        0,
        "旧身份的删除必须影响 0 行（旧实现会删掉新行）"
    );
    let rows = query_archive_all_conn(&conn);
    assert_eq!(rows.len(), 1, "新行必须仍在");
    assert_eq!(rows[0].agent_type, "kimi");

    // 正确身份 + 当前版本（用户看到的当前工具）→ 恰好删除一次。
    let current = ArchiveDeleteTarget {
        instance_key: None,
        session_id: SHARED_SID.into(),
        agent_type: "kimi".into(),
        project_path: None,
        expected_last_seen: Some(new_version),
    };
    assert_eq!(delete_archive_conn(&conn, Some(&current)), 1);
    assert!(query_archive_all_conn(&conn).is_empty());
}

#[tokio::test]
async fn terminal_control_posts_require_host_and_tool_before_dispatch() {
    let h = harness(vec![session(SHARED_SID, AgentType::Claude, 9701, "/tmp/a")]);
    let app = router(h.state.clone());
    for path in [
        "session-approve",
        "session-plan-feedback",
        "session-mode/menu",
        "session-mode/switch",
        "session-question/answer",
        "session-question/submit-batch",
        "session-question/submit-batch/resolve",
    ] {
        let uri = format!("/m/api/v1/{path}");
        let mut payload = serde_json::json!({
            "sessionId": SHARED_SID, "agentType":"claude", "expectedPid":9701,
            "optionId":"approve", "target":"plan", "action":"cancel",
            "questionId":"q","questionnaireAnchor":"anchor","attemptId":"attempt",
            "answers":[{"questionIndex":0,"selectedIndex":0}]
        });
        for (host, code, reason) in [
            (None, 409, "host_changed"),
            (Some("foreign"), 409, "host_changed"),
            (Some(HOST_ID), 400, "tool_required"),
        ] {
            if let Some(host) = host {
                payload["expectedHostId"] = host.into();
            }
            if host == Some(HOST_ID) {
                payload.as_object_mut().unwrap().remove("agentType");
            }
            let (status, body) = call(&app, req("POST", &uri, Some(&payload.to_string()))).await;
            assert_eq!(status, code, "{uri}: {body}");
            let result: serde_json::Value = serde_json::from_str(&body).unwrap();
            assert_eq!(result["error"], reason, "{uri}: {body}");
            assert!(
                h.injector.calls().is_empty(),
                "{uri} 身份未通过时不得写正文或按键"
            );
        }
    }
}

#[tokio::test]
async fn archive_delete_binds_instance_and_observed_version() {
    use multi_agents_manager_lib::database::dao::archive::delete_archive_conn;
    let mut h = harness(vec![]);
    let store = h.state.store.clone();
    store.with(|c| {
        for instance in ["a","b"] {
            c.execute("INSERT INTO session_archive (session_id,instance_key,agent_type,project_path,project_name,last_status,first_seen,last_seen,updated_at) VALUES (?1,?2,'dsh','','','','','current','')",[SHARED_SID,instance]).unwrap();
        }
    });
    let delete_store = store.clone();
    Arc::get_mut(&mut h.state).unwrap().archive_delete =
        Arc::new(move |target| delete_store.with(|c| delete_archive_conn(c, target)));
    let app = router(h.state);
    for (scope, deleted) in [
        ("expected_last_seen=current", 0),
        ("instance_id=a&expected_last_seen=old", 0),
        ("instance_id=a&expected_last_seen=current", 1),
    ] {
        let uri=format!("/m/api/v1/sessions-archived?session_id={SHARED_SID}&expectedHostId={HOST_ID}&agent_type=dsh&{scope}");
        let (status, body) = call(&app, req("DELETE", &uri, None)).await;
        assert_eq!(status, 200, "{body}");
        let value: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(value["deleted"], deleted, "{body}");
    }
    store.with(|c| {
        let keys: String = c
            .query_row(
                "SELECT group_concat(instance_key) FROM session_archive WHERE session_id=?1",
                [SHARED_SID],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(keys, "b");
    });
}
