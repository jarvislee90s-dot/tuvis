//! C04 / R05：受保护会话正文读取（`GET /m/api/v1/session-messages/guarded`）
//! 的服务端契约（只补测试，不改生产实现）。
//!
//! 契约：
//! 1. 主机门先于正文源读取：`expected_host_id` 缺失 / 空串 / 纯空白 / 外来主机，
//!    以及宿主自身身份未知，一律 409，且 `message_source` 零调用（不得先读正文再
//!    拒绝）；
//! 2. 正确宿主：正文源恰好读取一次（agent/session/limit 原样透传），响应带宿主源
//!    里的真实 `hostId`，正文与 `truncated` 按原契约返回且 `Cache-Control: no-store`；
//! 3. 主路由与 guarded 别名执行同一主机校验，旧客户端不得绕过。
//!
//! 隔离夹具：`DeviceStore::memory()` + 注入式 host/message 源；零真实 `~/.tuvis`、
//! 零真实工具数据目录、零真实文件/进程操作。

use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::Router;
use http_body_util::BodyExt;
use multi_agents_manager_lib::adapter::scan_bus::FreshSnapshot;
use multi_agents_manager_lib::inject::capability;
use multi_agents_manager_lib::inject::engine::RealInjector;
use multi_agents_manager_lib::inject::resume::SpawnSpec;
use multi_agents_manager_lib::remote::codex_ipc::CodexControlHub;
use multi_agents_manager_lib::remote::content::{MessagesPage, SessionMessage};
use multi_agents_manager_lib::remote::pairing::{persist_device, DeviceStore, NewDevice};
use multi_agents_manager_lib::remote::pin::PinRateLimiter;
use multi_agents_manager_lib::remote::server::{
    router, ArchiveDeleteFn, CreateTaskHub, RemoteState, SseRegistry,
};
use multi_agents_manager_lib::session::SessionsResponse;
use tower::ServiceExt;

const DEVICE_ID: &str = "c04msgdevice0000000000000001";
const DEVICE_COOKIE: &str = "mam_device=c04msgdevice0000000000000001";
const HOST_ID: &str = "c04-messages-host-stable";
const SESSION_ID: &str = "c04-guarded-messages-session";
const AGENT: &str = "codex";

const GUARDED_MESSAGES: &str = "/m/api/v1/session-messages/guarded";
const LEGACY_MESSAGES: &str = "/m/api/v1/session-messages";

/// 正文源探针：记录每次 `message_source` 调用的实参。拒绝路径必须保持为空。
#[derive(Default, Clone)]
struct ReadProbe {
    calls: Arc<Mutex<Vec<(String, String, usize)>>>,
}

impl ReadProbe {
    fn calls(&self) -> Vec<(String, String, usize)> {
        self.calls.lock().expect("测试单线程持锁").clone()
    }

    fn assert_zero_reads(&self, scene: &str) {
        let calls = self.calls();
        assert!(
            calls.is_empty(),
            "{scene}: 主机门必须在正文源读取之前 fail-closed，实际读取 {calls:?}"
        );
    }
}

/// 隔离夹具：宿主载荷（hostId 来源）与正文源返回值。
struct GuardedMessagesFixture {
    host_payload: serde_json::Value,
    page: MessagesPage,
}

impl Default for GuardedMessagesFixture {
    fn default() -> Self {
        Self {
            host_payload: serde_json::json!({
                "host": {
                    "hostId": HOST_ID,
                    "name": "c04-messages-host",
                    "platform": "macos",
                    "version": "0.0.0-test"
                },
                "enabledTools": [AGENT]
            }),
            page: MessagesPage {
                older_before: None,
                codex_saved_source: None,
                dsh_model_summary: None,
                pending_cards: Vec::new(),

                messages: vec![SessionMessage {
                    seq: 7,
                    role: "assistant".into(),
                    kind: "assistant".into(),
                    content: "隔离夹具中的会话正文".into(),
                    ts: Some(1_700_000_000_000),
                    tool_name: None,
                    tool_args: None,
                    collapsed: false,
                    event_id: None,
                    media: Vec::new(),
                    blocks: Vec::new(),
                }],
                truncated: true,
                cwd: None,
            },
        }
    }
}

/// 内存库 + 记录型正文源的最小 `RemoteState`（字段装配对齐既有 C04 集成夹具）。
fn state_with_probe(fixture: GuardedMessagesFixture) -> (Arc<RemoteState>, ReadProbe) {
    let probe = ReadProbe::default();
    let recorded = probe.calls.clone();
    let host_payload = fixture.host_payload;
    let page = fixture.page;

    let store = DeviceStore::memory();
    store.with(|conn| {
        persist_device(
            conn,
            &NewDevice {
                id: DEVICE_ID.to_string(),
                name: "c04-guarded-messages".to_string(),
                ua: "c04-guarded-messages-test".to_string(),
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
        session_source: Box::new(|| SessionsResponse {
            total_count: 0,
            waiting_count: 0,
            sessions: Vec::new(),
        }),
        // lib 的 `From<SessionsResponse>` 只在 cfg(test) 下存在；集成测试按公开字段构造。
        fresh_session_snapshot: Box::new(|_| FreshSnapshot {
            window_creations: Default::default(),
            version: 1,

            data: SessionsResponse {
                total_count: 0,
                waiting_count: 0,
                sessions: Vec::new(),
            },
            epoch: 0,
            degraded: false,
            scanned_at: std::time::Instant::now(),
            relay_observations: Vec::new(),
        }),
        store,
        injector: Arc::new(RealInjector),
        resume_spawner: Arc::new(|_: &SpawnSpec| Ok(())),
        create_hub: Arc::new(CreateTaskHub::stub()),
        archive_source: Box::new(Vec::new),
        archive_delete: Arc::new(
            |_: Option<&multi_agents_manager_lib::database::ArchiveDeleteTarget>| 0usize,
        ) as Arc<ArchiveDeleteFn>,
        confirm_probe: Arc::new(|_, _, _| true),
        dialog_probe: Arc::new(|_, _| None),
        screen_probe: Arc::new(|_, _| None),
        host_source: Box::new(move || host_payload.clone()),
        confirm_source: Box::new(|_, _, _| Err("测试桩：未注入严格确认源".to_string())),
        message_source: Box::new(move |agent: &str, sid: &str, limit: usize| {
            recorded.lock().expect("测试单线程持锁").push((
                agent.to_string(),
                sid.to_string(),
                limit,
            ));
            Ok(page.clone())
        }),
        path_source: Box::new(|_, _, _| (Vec::new(), false)),
        watcher_tx: tokio::sync::broadcast::channel(64).0,
        board_hidden_ids: Box::new(Vec::new),
        board_hidden_hide: Arc::new(|_| 0usize),
        board_hidden_unhide: Arc::new(|_| 0usize),
        unread_mark_read: Arc::new(|_, _, _| ()),
        session_close: Arc::new(|_| Ok(())),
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

    (state, probe)
}

fn get(uri: &str) -> axum::http::Request<Body> {
    axum::http::Request::builder()
        .method("GET")
        .uri(uri)
        .header("cookie", DEVICE_COOKIE)
        .body(Body::empty())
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

fn guarded_uri(query: &str) -> String {
    format!("{GUARDED_MESSAGES}?agent_type={AGENT}&session_id={SESSION_ID}{query}")
}

fn legacy_uri() -> String {
    format!("{LEGACY_MESSAGES}?agent_type={AGENT}&session_id={SESSION_ID}")
}

/// 缺失 `expected_host_id`（旧客户端形态）→ 409，且正文源零读取。
#[tokio::test]
async fn guarded_messages_missing_expected_host_returns_conflict_without_reading_source() {
    let (state, probe) = state_with_probe(GuardedMessagesFixture::default());
    let app = router(state);

    let (status, body) = call(&app, get(&guarded_uri(""))).await;

    probe.assert_zero_reads("guarded 缺失 expected_host_id");
    assert_eq!(status, 409, "缺失主机身份必须 409 host_changed：{body}");
}

/// 空串 / 纯空白 `expected_host_id` 等同缺失 → 409，且正文源零读取。
#[tokio::test]
async fn guarded_messages_blank_expected_host_returns_conflict_without_reading_source() {
    let (state, probe) = state_with_probe(GuardedMessagesFixture::default());
    let app = router(state);

    for raw in ["", "%20%20", "%09"] {
        let (status, body) =
            call(&app, get(&guarded_uri(&format!("&expected_host_id={raw}")))).await;
        probe.assert_zero_reads(&format!("guarded expected_host_id={raw:?}"));
        assert_eq!(status, 409, "空/空白主机身份必须 409：{body}");
    }
}

/// 外来 `expected_host_id`（同 origin 已换主机）→ 409，且正文源零读取。
#[tokio::test]
async fn guarded_messages_foreign_host_returns_conflict_without_reading_source() {
    let (state, probe) = state_with_probe(GuardedMessagesFixture::default());
    let app = router(state);

    let (status, body) = call(
        &app,
        get(&guarded_uri("&expected_host_id=c04-messages-host-foreign")),
    )
    .await;

    probe.assert_zero_reads("guarded 外来 expected_host_id");
    assert_eq!(status, 409, "外来主机必须 409，不得读取正文：{body}");
}

/// 宿主自身身份未知（hostId 缺失 / 空白）→ 即使客户端带了非空身份也必须
/// fail-closed，且正文源零读取。
#[tokio::test]
async fn guarded_messages_unknown_local_host_returns_conflict_without_reading_source() {
    for host_payload in [
        serde_json::json!({ "host": {} }),
        serde_json::json!({ "host": { "hostId": "   " } }),
        serde_json::json!({ "host": { "hostId": null } }),
    ] {
        let (state, probe) = state_with_probe(GuardedMessagesFixture {
            host_payload,
            ..GuardedMessagesFixture::default()
        });
        let app = router(state);

        let (status, body) = call(
            &app,
            get(&guarded_uri(&format!("&expected_host_id={HOST_ID}"))),
        )
        .await;

        probe.assert_zero_reads("宿主自身身份未知");
        assert_eq!(status, 409, "宿主身份未知时必须 409：{body}");
    }
}

/// 正确宿主：正文源恰好读取一次（agent/session/limit 透传），响应携带宿主源里的
/// 真实 `hostId`，正文与 truncated 按原契约返回，且禁止中间层缓存。
#[tokio::test]
async fn guarded_messages_current_host_reads_once_and_returns_real_host_id() {
    let (state, probe) = state_with_probe(GuardedMessagesFixture::default());
    let app = router(state);

    let response = app
        .clone()
        .oneshot(get(&guarded_uri(&format!(
            "&expected_host_id={HOST_ID}&limit=75"
        ))))
        .await
        .expect("oneshot");
    assert_eq!(response.status(), 200);
    assert_eq!(
        response
            .headers()
            .get("cache-control")
            .and_then(|v| v.to_str().ok()),
        Some("no-store"),
        "门禁下的私有正文禁止中间层缓存"
    );
    let body = response
        .into_body()
        .collect()
        .await
        .expect("读响应体")
        .to_bytes();
    let body = String::from_utf8(body.to_vec()).expect("UTF-8 响应体");

    assert_eq!(
        probe.calls(),
        vec![(AGENT.to_string(), SESSION_ID.to_string(), 75)],
        "正确宿主必须恰好读取一次，并原样透传 agent/session/limit"
    );
    let value: serde_json::Value = serde_json::from_str(&body).expect("合法 JSON 回执");
    assert_eq!(
        value["hostId"], HOST_ID,
        "响应必须携带宿主源里的真实 hostId，而不是让客户端凭请求参数自证：{body}"
    );
    assert_eq!(value["truncated"], true, "{body}");
    assert_eq!(
        value["messages"][0]["content"], "隔离夹具中的会话正文",
        "正文必须来自注入的 message_source：{body}"
    );
}

/// 主路由同样必须在访问正文前拒绝没有主机身份的请求。
#[tokio::test]
async fn main_messages_without_host_identity_rejects_before_reading_source() {
    let (state, probe) = state_with_probe(GuardedMessagesFixture::default());
    let app = router(state);
    let (status, body) = call(&app, get(&legacy_uri())).await;
    assert_eq!(status, 409, "{body}");
    probe.assert_zero_reads("主路由缺少主机身份");
}
