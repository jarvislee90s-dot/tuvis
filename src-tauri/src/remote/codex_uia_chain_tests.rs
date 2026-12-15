//! T4 真实路由链路夹具：真实 Axum gate/router + 临时文件 SQLite + 真实 PIN
//! 响应 Cookie + 合成桌面依赖注入缝。
//!
//! # 边界
//!
//! * 本文件**只**提供可注入接口、最小烟测与临时历史夹具；W4/W1/W2 三条验收
//!   矩阵由 test-engineer 在本文件后续追加。
//! * 贯穿用例不经过 `TestUiaRunner`（整段 runner 替换）：它们安装
//!   [`crate::remote::codex_uia_send::uia_test_support`] 的桌面依赖脚本，入口仍是
//!   真实 `session_send_via_uia` → 真实 `send_via_uia` → 真实 `SqliteUiaJournal`
//!   → 真实阶段/终态读回。计数来自合成 provider 的底层调用边界。
//! * 不读取 `~/.codex`、不启动真实 Codex、不构造真实 COM；索引、正式历史、
//!   批准凭据全部由调用方给出的合成数据提供。
//!
//! # 夹具纪律
//!
//! * Cookie 必须从真实候选 PIN 响应的 `Set-Cookie` 解析（候选名
//!   `mam_uia_candidate_device`）；禁止手写普通 `mam_device`。
//! * 配对成功但桌面本机未批准时，同一 Cookie 访问业务面必须 403；桌面写入
//!   `<TUVIS_HOME>/.tuvis/codex-uia-approved-device` 后同一 Cookie 才可用。

#![cfg(windows)]
#![allow(dead_code)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use axum::extract::ConnectInfo;
use axum::http::{header, Request, StatusCode};
use axum::{body::Body, Router};
use http_body_util::BodyExt;
use rusqlite::Connection;
use serde_json::{json, Value};
use tower::ServiceExt;

use crate::remote::codex_ipc::CodexControlHub;
use crate::remote::codex_uia_send::uia_test_support::{
    install_test_desktop_script, NavigationOutcome, ScriptedCall, ScriptedHistory,
    ScriptedIndexSource, ScriptedUiaProvider, ScriptedWatcher, UiaDesktopTestScript,
};
use crate::remote::pairing::{DeviceStore, NewDevice};
use crate::remote::server::{CreateTaskHub, RemoteState, SseRegistry};
use crate::services::codex_desktop_uia_proof::{
    ClaimedHost, ContentFingerprint, ContentRole, ExpectedTarget, IndexRecord,
    IndexScanCompleteness, NonBlankDigest, ReadOnlyIndex,
};

const THREAD_A: &str = "01a17628-1111-7def-8123-000000000001";
const THREAD_B: &str = "01a17628-1111-7def-8123-000000000002";
/// 只用于 `WrongAction` 注入的第三线程：它是合法目标帧，但不是本轮目标。
const THREAD_C: &str = "01a17628-1111-7def-8123-000000000003";
const DEVICE: &str = "uia-chain-test-phone";
const PIN_PORT: u16 = 9_431;

/// 真实文件账本。临时目录必须比 router、store 及 hub 存活更久。
fn file_store(dir: &tempfile::TempDir, name: &str) -> (DeviceStore, PathBuf) {
    let path = dir.path().join(format!("{name}.sqlite"));
    let conn = Connection::open(&path).expect("创建隔离账本");
    crate::database::schema::init(&conn).expect("初始化账本");
    crate::database::migration::migrate(&conn).expect("迁移账本");
    (DeviceStore::Owned(Arc::new(Mutex::new(conn))), path)
}

/// 直接写一台有效设备（只用于不依赖 PIN 的辅助夹具；贯穿链必须用 PIN Cookie）。
fn pair(store: &DeviceStore) {
    store.with(|conn| {
        crate::remote::pairing::persist_device(
            conn,
            &NewDevice {
                id: DEVICE.into(),
                name: "隔离测试手机".into(),
                ua: "uia-chain-test".into(),
                origin_ip: "127.0.0.1".into(),
                via: String::new(),
                paired_at: chrono::Utc::now().timestamp_millis(),
            },
        )
        .expect("写入临时配对身份")
    });
}

/// 夹具里的 Codex App 会话（`codex_app_form` 成立）。
fn session() -> crate::session::Session {
    crate::session::Session {
        id: THREAD_A.into(),
        agent_type: crate::session::AgentType::Codex,
        project_name: "隔离链路".into(),
        project_path: r"C:\tmp\tuvis-uia-chain".into(),
        title: None,
        git_branch: None,
        github_url: None,
        status: crate::session::SessionStatus::Idle,
        last_message: None,
        last_message_role: None,
        last_message_subagent_report: false,
        flap_from_subagent_activity: false,
        last_activity_at: "2026-12-02T00:00:00Z".into(),
        pid: 1,
        cpu_usage: 0.0,
        active_subagent_count: 0,
        form: crate::session::ProcessForm::App,
        jump_supported: false,
        unread: false,
        unread_turned_green_at_ms: None,
        dsh_instance_id: None,
        dsh_subagent: None,
        turn_termination: crate::session::TurnTermination::Unknown,
    }
}

/// 与生产 `RemoteState` 同形，仅替换 store/hub/会话源；其余源全部为空桩，
/// 保证贯穿链不会意外读取真实主目录或发起其它桌面操作。
fn state(store: &DeviceStore, sessions: Vec<crate::session::Session>) -> Arc<RemoteState> {
    let hub = CodexControlHub::disabled_with_store(store.clone());
    Arc::new(RemoteState {
        ui_config_source: Box::new(|| None),
        subagent_source: std::collections::HashMap::new(),
        subagent_message_source: std::collections::HashMap::new(),
        capability_table: crate::inject::capability::new_table(),
        session_source: Box::new({
            let sessions = sessions.clone();
            move || crate::session::SessionsResponse {
                sessions: sessions.clone(),
                total_count: sessions.len(),
                waiting_count: 0,
            }
        }),
        confirm_source: Box::new(|_, _, _| Err("test confirm disabled".into())),
        board_snapshot_source: None,
        fresh_session_snapshot: Box::new(move |_| {
            crate::session::SessionsResponse {
                sessions: sessions.clone(),
                total_count: sessions.len(),
                waiting_count: 0,
            }
            .into()
        }),
        store: store.clone(),
        injector: Arc::new(crate::inject::engine::RealInjector),
        resume_spawner: Arc::new(|_: &crate::inject::resume::SpawnSpec| Ok(())),
        create_hub: Arc::new(CreateTaskHub::stub()),
        archive_source: Box::new(Vec::new),
        archive_delete: Arc::new(|_: Option<&crate::database::ArchiveDeleteTarget>| 0usize),
        confirm_probe: Arc::new(|_, _, _| true),
        dialog_probe: Arc::new(|_, _| None),
        screen_probe: Arc::new(|_, _| None),
        host_source: Box::new(|| serde_json::Value::Null),
        message_source: Box::new(|_, _, _| Err("测试桩：不读内容".to_string())),
        path_source: Box::new(|_, _, _| (Vec::new(), false)),
        watcher_tx: tokio::sync::broadcast::channel(64).0,
        board_hidden_ids: Box::new(Vec::new),
        board_hidden_hide: Arc::new(|_| 0usize),
        board_hidden_unhide: Arc::new(|_| 0usize),
        unread_mark_read: Arc::new(|_, _, _| ()),
        session_close: Arc::new(|_| Ok(())),
        sse_registry: Arc::new(SseRegistry::default()),
        max_devices_source: Box::new(|| 3),
        pin_limiter: std::sync::Mutex::new(crate::remote::pin::PinRateLimiter::new()),
        global_pin_limiter: std::sync::Mutex::new(crate::remote::pin::PinRateLimiter::global()),
        pin_source: Box::new(|| Some("1234".to_string())),
        now_source: std::sync::Arc::new(|| chrono::Utc::now().timestamp_millis()),
        via_hosts_source: Box::new(|| None),
        rate_bucket_channels_source: Box::new(Vec::new),
        home_source: Box::new(|| None),
        pairing_counter: Box::new(Vec::new),
        codex_control: Arc::new(hub),
        dsh_control: crate::services::dsh_control::disabled_arc(),
        dsh_auto_adapt_source: Arc::new(
            crate::services::dsh_control::production::dsh_auto_adapt_enabled,
        ),
        desktop_language: Default::default(),
        opencode_native: Arc::new(crate::services::opencode_native::NativeHub::new(
            store.clone(),
        )),
        dsh_console_mount: None,
        dsh_console_upstream_source: None,
    })
}

/// 候选开关 + 隔离数据根的 RAII 守卫。**不**预写本机批准文件：未绑定状态由
/// 贯穿用例自己取真实 PIN Cookie 后验证。
struct CandidateEnvGuard {
    _lock: std::sync::MutexGuard<'static, ()>,
    root: tempfile::TempDir,
    previous_home: Option<std::ffi::OsString>,
    previous_send: Option<std::ffi::OsString>,
    previous_threads: Option<std::ffi::OsString>,
}

impl CandidateEnvGuard {
    fn enabled() -> Self {
        let lock = crate::remote::codex_uia_send::tests::CANDIDATE_ENV_LOCK
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let root = tempfile::tempdir().expect("创建隔离数据根");
        let previous_home = std::env::var_os("TUVIS_HOME");
        let previous_send = std::env::var_os("TUVIS_CODEX_UIA_SEND");
        let previous_threads = std::env::var_os("TUVIS_CODEX_UIA_THREADS");
        std::fs::create_dir(root.path().join(".tuvis")).unwrap();
        std::env::set_var("TUVIS_HOME", root.path());
        std::env::set_var("TUVIS_CODEX_UIA_SEND", "1");
        std::env::set_var("TUVIS_CODEX_UIA_THREADS", format!("{THREAD_A},{THREAD_B}"));
        crate::remote::codex_uia_scope::set_synthetic_http_proof(true);
        assert!(
            crate::remote::codex_uia_send::candidate_enabled(),
            "Windows 调试构建 + 显式开关是链路前提"
        );
        assert_eq!(
            crate::remote::codex_uia_scope::candidate_data_root_isolated(),
            Ok(())
        );
        Self {
            _lock: lock,
            root,
            previous_home,
            previous_send,
            previous_threads,
        }
    }

    fn approved_device_path(&self) -> PathBuf {
        self.root
            .path()
            .join(".tuvis")
            .join("codex-uia-approved-device")
    }
}

impl Drop for CandidateEnvGuard {
    fn drop(&mut self) {
        crate::remote::codex_uia_scope::set_synthetic_http_proof(false);
        crate::remote::codex_uia_send::set_test_approved_device(None);
        for (key, previous) in [
            ("TUVIS_HOME", &self.previous_home),
            ("TUVIS_CODEX_UIA_SEND", &self.previous_send),
            ("TUVIS_CODEX_UIA_THREADS", &self.previous_threads),
        ] {
            match previous {
                Some(value) => std::env::set_var(key, value),
                None => std::env::remove_var(key),
            }
        }
        let _ = &self.root;
    }
}

#[cfg(feature = "uia-w4-candidate")]
use crate::remote::codex_uia_send::w4::{self, ClearOutcome, PrepareOutcome};

/// 禁止夹具自造动作 ID 或票据：二者必须从真实 `session-send-info` 取得。
struct IssuedAction {
    id: String,
    ticket: String,
    thread: String,
}

async fn response_json(response: axum::response::Response) -> (StatusCode, Value) {
    let status = response.status();
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("读取响应体")
        .to_bytes();
    // gate 的未授权响应可以没有 JSON body；状态码本身才是判据。
    let value = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).expect("响应应为 JSON")
    };
    (status, value)
}

/// 候选 PIN 换 Cookie。**必须**从真实响应头解析名字和值，禁止手写。
async fn pair_via_pin(app: &Router) -> (String, String) {
    let request = Request::builder()
        .method("POST")
        .uri(format!("http://127.0.0.1:{PIN_PORT}/m/api/v1/pair/pin"))
        .header(header::USER_AGENT, "uia-chain-browser")
        .header(header::CONTENT_TYPE, "application/json")
        .extension(ConnectInfo(
            "127.0.0.1:43210"
                .parse::<std::net::SocketAddr>()
                .expect("来源地址"),
        ))
        .body(Body::from(r#"{"pin":"1234","name":"链路测试手机"}"#))
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let set_cookie = response
        .headers()
        .get(header::SET_COOKIE)
        .expect("候选 PIN 必须下发 Set-Cookie")
        .to_str()
        .expect("Set-Cookie 为可见 ASCII")
        .to_string();
    let jar = set_cookie
        .split(';')
        .next()
        .expect("Set-Cookie 名值对")
        .to_string();
    let (name, value) = jar.split_once('=').expect("Set-Cookie 必须含 =");
    assert_eq!(
        name,
        crate::remote::gate::device_cookie_name(),
        "必须使用当前 gate 认可的候选 Cookie 名"
    );
    assert_eq!(
        name, "mam_uia_candidate_device",
        "候选态不得复用普通 mam_device"
    );
    assert!(!value.is_empty());
    (name.to_string(), value.to_string())
}

async fn request(
    app: &Router,
    method: &str,
    uri: &str,
    cookie: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(jar) = cookie {
        builder = builder.header(header::COOKIE, jar);
    }
    let body = if let Some(value) = body {
        builder = builder.header(header::CONTENT_TYPE, "application/json");
        Body::from(value.to_string())
    } else {
        Body::empty()
    };
    let response = app
        .clone()
        .oneshot(builder.body(body).unwrap())
        .await
        .unwrap();
    response_json(response).await
}

async fn issue(app: &Router, cookie: &str, thread: &str) -> IssuedAction {
    let (status, info) = request(
        app,
        "GET",
        &format!("/m/api/v1/session-send-info?session_id={thread}"),
        Some(cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "send-info: {info}");
    assert_eq!(info["injectable"], true, "send-info: {info}");
    assert_eq!(info["route"], "desktop_uia", "send-info: {info}");
    IssuedAction {
        id: info["actionId"].as_str().expect("服务端动作 ID").into(),
        ticket: info["actionTicket"].as_str().expect("服务端票据").into(),
        thread: thread.into(),
    }
}

async fn send(
    app: &Router,
    cookie: &str,
    action: &IssuedAction,
    text: &str,
) -> (StatusCode, Value) {
    request(
        app,
        "POST",
        "/m/api/v1/session-send",
        Some(cookie),
        Some(json!({
            "sessionId": action.thread,
            "text": text,
            "actionId": action.id,
            "actionTicket": action.ticket,
            "codexRoute": "desktop_uia",
        })),
    )
    .await
}

async fn get_action(app: &Router, cookie: &str, action: &IssuedAction) -> (StatusCode, Value) {
    request(
        app,
        "GET",
        &format!(
            "/m/api/v1/codex/action?action_id={}&uia_thread_id={}&action_ticket={}",
            action.id, action.thread, action.ticket
        ),
        Some(cookie),
        None,
    )
    .await
}

/// T6 P1-1：W4 用途分支的请求体（`w4Purpose` 元数据；不带明文正文）。
#[cfg(feature = "uia-w4-candidate")]
fn w4_purpose_meta(
    op: &str,
    host_id: &str,
    thread_id: &str,
    draft_generation: &str,
    draft_revision: i64,
    payload_digest: &str,
    expires_at: Option<i64>,
) -> Value {
    let mut meta = json!({
        "op": op,
        "hostId": host_id,
        "threadId": thread_id,
        "draftGeneration": draft_generation,
        "draftRevision": draft_revision,
        "payloadDigest": payload_digest,
    });
    if let Some(expires_at) = expires_at {
        meta["expiresAt"] = json!(expires_at);
    }
    meta
}

#[cfg(feature = "uia-w4-candidate")]
async fn w4_purpose_post(
    app: &Router,
    cookie: &str,
    action: &IssuedAction,
    meta: Value,
) -> (StatusCode, Value) {
    let op = meta["op"].as_str().unwrap_or("");
    request(
        app,
        "POST",
        &format!("/m/api/v1/session-send?w4Purpose={op}"),
        Some(cookie),
        Some(json!({
            "sessionId": action.thread,
            "actionId": action.id,
            "actionTicket": action.ticket,
            "codexRoute": "desktop_uia",
            "w4Purpose": meta,
        })),
    )
    .await
}

/// 以实际正文摘要 + 当前时间截止执行 `bind`，供正例夹具复用。
#[cfg(feature = "uia-w4-candidate")]
async fn bind_w4_purpose(
    app: &Router,
    cookie: &str,
    action: &IssuedAction,
    text: &str,
    draft_generation: &str,
    draft_revision: i64,
) -> (StatusCode, Value) {
    let expires_at = crate::services::codex_control::queue::now_ms() + 60_000;
    let meta = w4_purpose_meta(
        "bind",
        crate::remote::codex_uia_scope::HOST_ID,
        &action.thread,
        draft_generation,
        draft_revision,
        &sha256_hex(text),
        Some(expires_at),
    );
    w4_purpose_post(app, cookie, action, meta).await
}

/// 用独立连接读取磁盘账本，证明动作确实经真实 Journal 持久化。
fn persisted_action(path: &Path, action: &IssuedAction) -> (String, String, String) {
    let conn = Connection::open(path).expect("打开隔离账本");
    conn.query_row(
        "SELECT thread_id, state, COALESCE(receipt_json, '') FROM codex_actions WHERE action_id=?1",
        [&action.id],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )
    .expect("服务端动作必须持久化")
}

/// 用独立连接读取 UIA 阶段表。
fn persisted_phase(path: &Path, action_id: &str) -> Option<String> {
    Connection::open(path)
        .expect("打开隔离账本")
        .query_row(
            "SELECT phase FROM codex_uia_action_phase WHERE action_id=?1",
            [action_id],
            |row| row.get(0),
        )
        .ok()
}

// ============================================================
// 合成桌面夹具（test-engineer 可直接复用）
// ============================================================

fn digest(text: &str) -> NonBlankDigest {
    NonBlankDigest::of_text(text).expect("夹具正文非空白")
}

fn fingerprint(role: ContentRole, text: &str) -> ContentFingerprint {
    ContentFingerprint::of_message(role, text).expect("夹具正文非空白")
}

fn user_digest(text: &str) -> [u8; 32] {
    use sha2::Digest;
    sha2::Sha256::digest(text.as_bytes()).into()
}

/// 两条批准原线程的合成索引：各两组问答，文件身份独立。
fn index_fixture() -> ReadOnlyIndex {
    use ContentRole::{Assistant, User};
    let record = |thread: &str, cwd: &str, title: &str, lines: [&str; 4]| IndexRecord {
        thread_id: thread.into(),
        title_hash: digest(title),
        cwd: cwd.into(),
        archived: false,
        rollout_complete: true,
        rollout_read_state:
            crate::services::codex_desktop_uia_proof::RolloutReadState::OpenedComplete,
        session_meta_id: Some(thread.into()),
        formal_messages: vec![
            fingerprint(User, lines[0]),
            fingerprint(Assistant, lines[1]),
            fingerprint(User, lines[2]),
            fingerprint(Assistant, lines[3]),
        ],
    };
    ReadOnlyIndex {
        records: vec![
            record(
                THREAD_A,
                r"C:\tmp\tuvis-uia-chain-a",
                "链路线程 A",
                ["A 问一", "A 答一", "A 问二", "A 答二"],
            ),
            record(
                THREAD_B,
                r"C:\tmp\tuvis-uia-chain-b",
                "链路线程 B",
                ["B 问一", "B 答一", "B 问二", "B 答二"],
            ),
            record(
                THREAD_C,
                r"C:\tmp\tuvis-uia-chain-c",
                "链路线程 C",
                ["C 问一", "C 答一", "C 问二", "C 答二"],
            ),
        ],
        completeness: IndexScanCompleteness {
            traversal_complete: true,
            query_failed: false,
            prefiltered: false,
        },
        unreadable_same_title: 0,
        same_title_count_reliable: true,
        competitor_scope:
            crate::services::codex_desktop_uia_proof::CompetitorReadScope::AllOpenedComplete,
    }
}

fn expected_for(index: &ReadOnlyIndex, thread: &str) -> ExpectedTarget {
    let record = index
        .records
        .iter()
        .find(|record| record.thread_id == thread)
        .expect("夹具线程必须存在");
    let label = Path::new(&record.cwd)
        .file_name()
        .and_then(|name| name.to_str())
        .expect("夹具 cwd 可命名");
    ExpectedTarget {
        thread_id: record.thread_id.clone(),
        workspace_key: record.cwd.clone(),
        title_hash: record.title_hash,
        project_label_hash: digest(label),
    }
}

fn approved_window() -> crate::services::codex_desktop_uia_proof::ApprovedWindow {
    crate::services::codex_desktop_uia_proof::ApprovedWindow {
        host: ClaimedHost {
            pid: 14_656,
            launch_generation: 1_764_337_655,
            login_session: 7,
        },
        window_generation: 7,
    }
}

/// 合成正式历史：每线程两条用户记录 + 独立文件身份。
fn history_fixture() -> ScriptedHistory {
    let mut users = BTreeMap::new();
    users.insert(
        THREAD_A.to_string(),
        vec![Some(user_digest("A 问一")), Some(user_digest("A 问二"))],
    );
    users.insert(
        THREAD_B.to_string(),
        vec![Some(user_digest("B 问一")), Some(user_digest("B 问二"))],
    );
    users.insert(
        THREAD_C.to_string(),
        vec![Some(user_digest("C 问一")), Some(user_digest("C 问二"))],
    );
    let mut identities = BTreeMap::new();
    identities.insert(THREAD_A.to_string(), (7u32, 101u64));
    identities.insert(THREAD_B.to_string(), (7u32, 102u64));
    identities.insert(THREAD_C.to_string(), (7u32, 103u64));
    ScriptedHistory { users, identities }
}

/// 构造一次贯穿用例的桌面依赖：初始视图 `initial`，目标 `target`，旁路 `side`。
///
/// test-engineer 可通过返回的 provider 读 [`ScriptedCall`] 计数、安装调用钩子
/// （在最终写边界前注入吊销/暂停）或直接清稿模拟本机并发。
fn scripted_desktop(
    initial: &str,
    target: &str,
    side: &str,
) -> (UiaDesktopTestScript, Arc<ScriptedUiaProvider>) {
    let index = Arc::new(Mutex::new(index_fixture()));
    let watcher = ScriptedWatcher::new(history_fixture());
    let approved = approved_window();
    let provider = Arc::new(ScriptedUiaProvider::new(
        approved.clone(),
        index.clone(),
        watcher.clone(),
        initial,
    ));
    let expected = expected_for(&index.lock().unwrap(), target);
    let script = UiaDesktopTestScript {
        provider: provider.clone(),
        index: Arc::new(ScriptedIndexSource {
            index: index.clone(),
            watcher: watcher.clone(),
        }),
        watcher,
        approved,
        expected,
        deep_link: Some(format!("codex://threads/{target}")),
        side_line_thread: Some(side.to_string()),
        external_idle: crate::remote::codex_uia_send::ExternalIdleEvidence {
            no_running_turn: Some(false),
            no_armed_barrier: Some(false),
        },
    };
    (script, provider)
}

// ============================================================
// 最小烟测 / PIN Cookie 夹具
// ============================================================

/// 真实 PIN 响应的 Cookie 名/值驱动 gate；未绑定 → 403，桌面本机批准后同一
/// Cookie → 200。缺 Cookie、错 Cookie 全部 403。
#[tokio::test]
async fn candidate_pin_cookie_is_namespaced_and_unbound_until_desktop_approval() {
    let env = CandidateEnvGuard::enabled();
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = file_store(&dir, "chain-pin-cookie");
    let app = crate::remote::server::router(state(&store, vec![session()]));
    let (name, value) = pair_via_pin(&app).await;
    let jar = format!("{name}={value}");
    let info = format!("/m/api/v1/session-send-info?session_id={THREAD_A}");
    let (script, provider) = scripted_desktop(THREAD_A, THREAD_A, THREAD_B);
    let _script = install_test_desktop_script(script);
    for cookie in [None, Some(jar.as_str())] {
        assert_eq!(
            request(
                &app,
                "POST",
                "/m/api/v1/session-send",
                cookie,
                Some(json!({}))
            )
            .await
            .0,
            StatusCode::FORBIDDEN
        );
    }
    assert!(provider.calls().is_empty());
    assert_eq!(
        request(&app, "GET", &info, None, None).await.0,
        StatusCode::FORBIDDEN,
        "缺 Cookie 必须拒绝"
    );
    assert_eq!(
        request(&app, "GET", &info, Some(&format!("{name}=wrong")), None)
            .await
            .0,
        StatusCode::FORBIDDEN,
        "错 Cookie 必须拒绝"
    );
    assert_eq!(
        request(&app, "GET", &info, Some(&jar), None).await.0,
        StatusCode::FORBIDDEN,
        "已配对但桌面本机未批准必须拒绝"
    );
    std::fs::write(env.approved_device_path(), &value).unwrap();
    let (status, body) = request(&app, "GET", &info, Some(&jar), None).await;
    assert_eq!(status, StatusCode::OK, "批准后同一 Cookie 必须可用: {body}");
    assert_eq!(body["injectable"], true);
    assert_eq!(body["route"], "desktop_uia");
    let issued = issue(&app, &jar, THREAD_A).await;
    let wrong = format!("{name}=wrong");
    let (status, _) = send(&app, &wrong, &issued, "错误 Cookie 不发送").await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(provider.calls().is_empty());
}

/// 最小烟测：注入缝安装后，POST 仍进入真实 `send_via_uia`，底层 provider 计数
/// 与真实 SQLite 账本同时成立。这里刻意不写 W1/W2/W4 的验收矩阵断言。
#[tokio::test]
async fn injection_seam_enters_real_send_via_uia_and_persists_bottom_counts() {
    let env = CandidateEnvGuard::enabled();
    let dir = tempfile::tempdir().unwrap();
    let (store, path) = file_store(&dir, "chain-seam-smoke");
    let app = crate::remote::server::router(state(&store, vec![session()]));
    let (name, value) = pair_via_pin(&app).await;
    let jar = format!("{name}={value}");
    std::fs::write(env.approved_device_path(), &value).unwrap();
    assert_eq!(
        crate::remote::codex_uia_scope::approved_device().as_deref(),
        Some(value.as_str())
    );
    // 贯穿链显式启用与生产相同的“本机批准设备”末端复核分支。
    crate::remote::codex_uia_send::set_test_approved_device(Some(value.clone()));
    let issued = issue(&app, &jar, THREAD_A).await;

    let (script, provider) = scripted_desktop(THREAD_A, THREAD_A, THREAD_B);
    let _script = install_test_desktop_script(script);

    let text = "链路烟测：注入缝必须进入真实编排";
    let (status, reply) = send(&app, &jar, &issued, text).await;
    assert_eq!(status, StatusCode::OK, "发送回执: {reply}");
    assert_eq!(reply["route"], "desktop_uia");
    assert_eq!(reply["actionId"], issued.id);

    // 计数来自合成 provider 的底层调用边界（不是整段 runner 预填）。
    assert_eq!(
        provider.count(ScriptedCall::Fill),
        1,
        "calls={:?}",
        provider.calls()
    );
    assert_eq!(provider.count(ScriptedCall::Submit), 1);
    assert_eq!(provider.count(ScriptedCall::Invoke), 1);
    assert_eq!(provider.count(ScriptedCall::Navigate), 0, "同线程不应导航");
    assert!(provider.count(ScriptedCall::Sample) >= 1);
    assert_eq!(
        provider.count(ScriptedCall::ForegroundCheck),
        1,
        "真实 F0 编排至少查询一次前台"
    );

    // 真实 SqliteUiaJournal 已落账：动作行 + UIA 阶段。
    let (thread, action_state, receipt) = persisted_action(&path, &issued);
    assert_eq!(thread, THREAD_A);
    assert_eq!(action_state, "accepted", "receipt={receipt}");
    assert!(
        receipt.contains("desktop_uia_observed"),
        "receipt={receipt}"
    );
    assert_eq!(
        persisted_phase(&path, &issued.id).as_deref(),
        Some("submit_attempted")
    );
    let (status, action) = get_action(&app, &jar, &issued).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(action["actionId"], issued.id);
    assert_eq!(action["route"], "desktop_uia");
}

/// W4 最小烟测：本机 prepare 一次 → 对应手机 POST 因桌面已有稿拒绝 →
/// Round 仅在该持久拒绝后授权 → 本机 clear 一次且只清本轮自有稿。
///
/// 这不是 W4 验收矩阵：错 POST/撤销/换稿等反例由 test-engineer 用同一接缝补齐。
#[cfg(feature = "uia-w4-candidate")]
#[tokio::test]
async fn w4_prepare_refused_post_authorizes_one_exact_clear() {
    struct ResetW4;
    impl Drop for ResetW4 {
        fn drop(&mut self) {
            w4::reset_local_for_test();
            w4::set_test_watermark_check(None);
        }
    }

    let env = CandidateEnvGuard::enabled();
    let dir = tempfile::tempdir().unwrap();
    let (store, path) = file_store(&dir, "chain-w4-smoke");
    let state = state(&store, vec![session()]);
    // 必须与真实 POST 使用同一 ActionStore（router 的 store），不能另建实例。
    let action_store = state.codex_control.router.store().clone();
    let app = crate::remote::server::router(state);
    let (name, value) = pair_via_pin(&app).await;
    let jar = format!("{name}={value}");
    std::fs::write(env.approved_device_path(), &value).unwrap();
    assert_eq!(
        crate::remote::codex_uia_scope::approved_device().as_deref(),
        Some(value.as_str())
    );
    crate::remote::codex_uia_send::set_test_approved_device(Some(value.clone()));
    let issued = issue(&app, &jar, THREAD_A).await;
    let text = "链路 W4：本机准备与清稿";
    // T6 P1-1：prepare 只接受手机 bind 已持久化的用途元组。
    let (bind_status, bind_reply) =
        bind_w4_purpose(&app, &jar, &issued, text, "w4-smoke-generation", 0).await;
    assert_eq!(bind_status, StatusCode::OK, "{bind_reply}");
    assert_eq!(bind_reply["status"], "w4_purpose_bound", "{bind_reply}");

    // 同一合成 provider 同时服务 W4 prepare/clear 与真实 POST 的编排注入。
    let (script, provider) = scripted_desktop(THREAD_A, THREAD_A, THREAD_B);
    let index_before = script.index.index.lock().unwrap().clone();
    let expected = script.expected.clone();
    let index = provider.index_handle();
    let lineage = {
        let snapshot = index.lock().unwrap().clone();
        script.watcher.lineage_for(&snapshot)
    };
    let _hooks = w4::install_test_w4_hooks(provider.clone(), index, lineage, expected);
    w4::reset_local_for_test();
    let _reset = ResetW4;
    // 与真实 POST 同一 ActionStore（router 的 store），不能另建实例。
    w4::start_local(action_store).expect("候选环境应能启动 W4 协调器");

    w4::set_test_watermark_check(Some(Arc::new(|_, _| true)));
    assert_eq!(
        w4::prepare_action_local(&issued.id, text).await,
        PrepareOutcome::Prepared
    );
    let prepared_draft = provider.draft().expect("prepare 必须填入本轮自有稿");
    assert_eq!(provider.count(ScriptedCall::Fill), 1);

    assert_ne!(prepared_draft, text);
    assert_eq!(w4::clear_local().await, ClearOutcome::NotCalled);
    let before_post = provider.calls();
    let index = script.index.index.clone();
    let _script = install_test_desktop_script(script);
    let (status, reply) = send(&app, &jar, &issued, text).await;
    assert_eq!(status, StatusCode::OK, "W4 拒绝回执: {reply}");
    for call in [
        ScriptedCall::BringForeground,
        ScriptedCall::Navigate,
        ScriptedCall::Fill,
        ScriptedCall::Clear,
        ScriptedCall::Submit,
        ScriptedCall::Invoke,
    ] {
        assert_eq!(
            provider.count(call),
            before_post.iter().filter(|seen| **seen == call).count(),
            "手机 POST 不得调用 {call:?}"
        );
    }
    assert_eq!(
        index
            .lock()
            .unwrap()
            .records
            .iter()
            .map(|r| &r.formal_messages)
            .collect::<Vec<_>>(),
        index_before
            .records
            .iter()
            .map(|r| &r.formal_messages)
            .collect::<Vec<_>>()
    );
    assert_eq!(reply["reasonCode"], "uia_draft_present", "{reply}");

    // 手机 POST 零写：没有第二次 Fill，原稿逐字保留。
    assert_eq!(provider.count(ScriptedCall::Fill), 1);
    assert_eq!(provider.draft().as_deref(), Some(prepared_draft.as_str()));
    let (_, action_state, receipt) = persisted_action(&path, &issued);
    assert_eq!(action_state, "rejected", "receipt={receipt}");
    let persisted: Value = serde_json::from_str(&receipt).unwrap();
    assert_eq!(persisted["delivery"], "not_sent", "{persisted}");
    assert_eq!(persisted["reasonCode"], "uia_draft_present");
    let (status, action) = get_action(&app, &jar, &issued).await;
    assert_eq!(status, StatusCode::OK, "{action}");
    assert_eq!(action["receipt"], persisted);
    let calls = provider.calls();
    let (status, replay) = send(&app, &jar, &issued, text).await;
    assert_eq!(status, StatusCode::OK, "{replay}");
    assert_eq!(replay["reasonCode"], reply["reasonCode"]);
    assert_eq!(provider.calls(), calls);

    // 只有持久拒绝读回后 Round 才 Authorized：本机 clear 一次并只清本轮原稿。
    assert_eq!(w4::clear_local().await, ClearOutcome::ConfirmedEmpty);
    assert_eq!(provider.count(ScriptedCall::Clear), 1);
    assert_eq!(provider.draft(), None);
    let (status, after_clear) = get_action(&app, &jar, &issued).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(after_clear["receipt"], persisted);
    // 第二次清理不得补清。
    assert_eq!(w4::clear_local().await, ClearOutcome::NotCalled);
    assert_eq!(provider.count(ScriptedCall::Clear), 1);
}

#[cfg(feature = "uia-w4-candidate")]
async fn w4_prepare_fails_closed(mode: &str) {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            w4::reset_local_for_test();
            w4::set_test_watermark_check(None);
        }
    }
    let env = CandidateEnvGuard::enabled();
    let dir = tempfile::tempdir().unwrap();
    let (store, path) = file_store(&dir, "w4-prepare-refused");
    let state = state(&store, vec![session()]);
    let action_store = state.codex_control.router.store().clone();
    let app = crate::remote::server::router(state);
    let (name, value) = pair_via_pin(&app).await;
    let jar = format!("{name}={value}");
    std::fs::write(env.approved_device_path(), &value).unwrap();
    crate::remote::codex_uia_send::set_test_approved_device(Some(value));
    let issued = issue(&app, &jar, THREAD_A).await;
    let (bind_status, bind_reply) = bind_w4_purpose(
        &app,
        &jar,
        &issued,
        "准备正文",
        "w4-fail-closed-generation",
        0,
    )
    .await;
    assert_eq!(bind_status, StatusCode::OK, "{bind_reply}");
    let (script, provider) = scripted_desktop(THREAD_A, THREAD_A, THREAD_B);
    let index = provider.index_handle();
    let lineage = script.watcher.lineage_for(&index.lock().unwrap());
    let _hooks =
        w4::install_test_w4_hooks(provider.clone(), index, lineage, script.expected.clone());
    w4::reset_local_for_test();
    let _reset = Reset;
    w4::set_test_watermark_check(match mode {
        "missing" => None,
        "false" => Some(Arc::new(|_, _| false)),
        _ => Some(Arc::new(|_, _| true)),
    });
    if mode == "expired" {
        Connection::open(path)
            .unwrap()
            .execute("UPDATE codex_uia_action_ticket SET expires_at=0", [])
            .unwrap();
    }
    w4::start_local(action_store).unwrap();
    let outcome = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        w4::prepare_action_local(&issued.id, "准备正文"),
    )
    .await
    .expect("prepare 不应自锁");
    assert_eq!(outcome, PrepareOutcome::NotCalled);
    assert_eq!(provider.count(ScriptedCall::Fill), 0);
}

#[cfg(feature = "uia-w4-candidate")]
#[tokio::test]
async fn w4_missing_watermark_refuses_prepare() {
    w4_prepare_fails_closed("missing").await;
}
#[cfg(feature = "uia-w4-candidate")]
#[tokio::test]
async fn w4_false_watermark_refuses_prepare() {
    w4_prepare_fails_closed("false").await;
}
#[cfg(feature = "uia-w4-candidate")]
#[tokio::test]
async fn w4_expired_ticket_refuses_prepare() {
    w4_prepare_fails_closed("expired").await;
}

#[cfg(feature = "uia-w4-candidate")]
async fn w4_refuses_clear_after_interference(mode: &str) {
    use crate::services::codex_desktop_uia_windows::WindowsUiaProvider;
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            w4::reset_local_for_test();
            w4::set_test_watermark_check(None);
        }
    }
    let env = CandidateEnvGuard::enabled();
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = file_store(&dir, "w4-interference");
    let state = state(&store, vec![session()]);
    let action_store = state.codex_control.router.store().clone();
    let app = crate::remote::server::router(state);
    let (name, value) = pair_via_pin(&app).await;
    let jar = format!("{name}={value}");
    std::fs::write(env.approved_device_path(), &value).unwrap();
    crate::remote::codex_uia_send::set_test_approved_device(Some(value));
    let issued = issue(&app, &jar, THREAD_A).await;
    let text = "W4 授权的手机正文";
    let (bind_status, bind_reply) =
        bind_w4_purpose(&app, &jar, &issued, text, "w4-interference-generation", 0).await;
    assert_eq!(bind_status, StatusCode::OK, "{bind_reply}");
    let (script, provider) = scripted_desktop(THREAD_A, THREAD_A, THREAD_B);
    let index = provider.index_handle();
    let index_before = index.lock().unwrap().clone();
    let lineage = script.watcher.lineage_for(&index.lock().unwrap());
    let _hooks = w4::install_test_w4_hooks(
        provider.clone(),
        index.clone(),
        lineage,
        script.expected.clone(),
    );
    w4::reset_local_for_test();
    let _reset = Reset;
    w4::start_local(action_store).unwrap();
    w4::set_test_watermark_check(Some(Arc::new(|_, _| true)));
    assert_eq!(
        w4::prepare_action_local(&issued.id, text).await,
        PrepareOutcome::Prepared
    );
    let original = provider.draft().unwrap();
    let _script = install_test_desktop_script(script);
    let wrong_action = if mode == "wrong_action_same_text" {
        Some(issue(&app, &jar, THREAD_A).await)
    } else {
        None
    };
    if let Some(action) = &wrong_action {
        assert_ne!(action.id, issued.id);
    }
    let payload = if mode == "wrong_post" {
        "另一段未获批准正文"
    } else {
        text
    };
    let expected_draft = if mode == "replaced" {
        assert!(provider.clear_draft(&original));
        provider
            .fill_once(
                &provider.approved(),
                "scripted-editor",
                "换入的本机稿",
                &|_| true,
            )
            .unwrap();
        "换入的本机稿".to_string()
    } else if mode == "missing" {
        assert!(provider.clear_draft(&original));
        String::new()
    } else {
        original
    };
    if mode == "revoked" {
        std::fs::remove_file(env.approved_device_path()).unwrap();
        crate::remote::codex_uia_send::set_test_approved_device(None);
    }
    let before_post = provider.calls();
    let (_, reply) = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        if mode == "other_thread" {
            request(
                &app,
                "POST",
                "/m/api/v1/session-send",
                Some(&jar),
                Some(json!({
                    "sessionId": THREAD_C, "text": text, "actionId": issued.id,
                    "actionTicket": issued.ticket, "codexRoute": "desktop_uia"
                })),
            )
            .await
        } else {
            send(
                &app,
                &jar,
                wrong_action.as_ref().unwrap_or(&issued),
                payload,
            )
            .await
        }
    })
    .await
    .expect("POST 不应自锁");
    let reason = reply["reasonCode"]
        .as_str()
        .or_else(|| reply["error"].as_str())
        .unwrap_or("");
    if matches!(mode, "replaced" | "missing") {
        // 已绑定动作的原稿不在场，不能误报桌面稿仍是本轮稿。
        assert_eq!(reason, "uia_draft_missing", "{reply}");
    } else if mode == "revoked" {
        assert!(
            matches!(
                reason,
                "uia_binding_lost"
                    | "uia_prepare_expired"
                    | "uia_device_unapproved"
                    | "uia_device_pending_approval"
            ),
            "{reply}"
        );
    } else if mode != "other_thread" {
        assert!(
            matches!(
                reason,
                "uia_draft_present" | "uia_binding_lost" | "uia_prepare_expired"
            ),
            "{reply}"
        );
    }
    for call in [
        ScriptedCall::BringForeground,
        ScriptedCall::Navigate,
        ScriptedCall::Fill,
        ScriptedCall::Clear,
        ScriptedCall::Submit,
        ScriptedCall::Invoke,
    ] {
        assert_eq!(
            provider.count(call),
            before_post.iter().filter(|seen| **seen == call).count(),
            "POST 不得调用 {call:?}"
        );
    }
    assert_eq!(
        index
            .lock()
            .unwrap()
            .records
            .iter()
            .map(|r| &r.formal_messages)
            .collect::<Vec<_>>(),
        index_before
            .records
            .iter()
            .map(|r| &r.formal_messages)
            .collect::<Vec<_>>()
    );
    if matches!(mode, "missing" | "replaced") {
        assert_ne!(w4::status_local()["state"], "authorized");
        let before_replay = provider.calls();
        let (_, replay) = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            send(&app, &jar, &issued, text),
        )
        .await
        .expect("重放不应自锁");
        assert_eq!(replay["reasonCode"], "uia_draft_missing");
        assert_eq!(provider.calls(), before_replay);
    }
    let before_clear = provider.count(ScriptedCall::Clear);
    assert_eq!(w4::clear_local().await, ClearOutcome::NotCalled);
    assert_eq!(provider.count(ScriptedCall::Clear), before_clear);
    if mode == "missing" {
        assert_eq!(provider.draft(), None);
    } else {
        assert_eq!(provider.draft().as_deref(), Some(expected_draft.as_str()));
    }
}

#[cfg(feature = "uia-w4-candidate")]
#[tokio::test]
async fn w4_missing_draft_cannot_authorize_clear() {
    w4_refuses_clear_after_interference("missing").await;
}

#[cfg(feature = "uia-w4-candidate")]
#[tokio::test]
async fn w4_other_thread_cannot_authorize_clear() {
    w4_refuses_clear_after_interference("other_thread").await;
}

#[cfg(feature = "uia-w4-candidate")]
#[tokio::test]
async fn w4_wrong_payload_cannot_authorize_clear() {
    w4_refuses_clear_after_interference("wrong_post").await;
}

/// 同设备/线程/正文、不同 actionId/票据：准备冻结的 actionId 之外的 POST
/// 即使同文也不得授权清理。
#[cfg(feature = "uia-w4-candidate")]
#[tokio::test]
async fn w4_same_text_other_action_cannot_authorize_clear() {
    w4_refuses_clear_after_interference("wrong_action_same_text").await;
}

#[cfg(feature = "uia-w4-candidate")]
#[tokio::test]
async fn w4_revoked_approval_cannot_clear() {
    w4_refuses_clear_after_interference("revoked").await;
}

#[cfg(feature = "uia-w4-candidate")]
#[tokio::test]
async fn w4_replaced_draft_cannot_clear() {
    w4_refuses_clear_after_interference("replaced").await;
}

/// 复审 Important A/B 的共享夹具：真实候选环境 + PIN Cookie + 真实 SQLite 账本，
/// prepare 一次并保留持久用途行；桌面脚本延迟到用例需要普通链时才安装。
#[cfg(feature = "uia-w4-candidate")]
struct W4PurposeFixture {
    app: Router,
    jar: String,
    path: PathBuf,
    issued: IssuedAction,
    provider: Arc<ScriptedUiaProvider>,
    script: Option<UiaDesktopTestScript>,
    _script_guard: Option<crate::remote::codex_uia_send::uia_test_support::TestDesktopScriptGuard>,
    prepared: String,
    _hooks: w4::TestW4HooksGuard,
    _reset: W4ResetGuard,
    _dir: tempfile::TempDir,
    _env: CandidateEnvGuard,
}

#[cfg(feature = "uia-w4-candidate")]
impl W4PurposeFixture {
    fn install_script(&mut self) {
        let script = self.script.take().expect("桌面脚本只能安装一次");
        self._script_guard = Some(install_test_desktop_script(script));
    }

    fn draft(&self) -> String {
        self.provider.draft().expect("桌面稿应仍在")
    }

    fn assert_zero_post_calls(&self, before: &[ScriptedCall]) {
        for call in [
            ScriptedCall::BringForeground,
            ScriptedCall::Navigate,
            ScriptedCall::Fill,
            ScriptedCall::Clear,
            ScriptedCall::Submit,
            ScriptedCall::Invoke,
        ] {
            assert_eq!(
                self.provider.count(call),
                before.iter().filter(|seen| **seen == call).count(),
                "W4 用途 POST 不得调用 {call:?}"
            );
        }
    }
}

#[cfg(feature = "uia-w4-candidate")]
struct W4ResetGuard;

#[cfg(feature = "uia-w4-candidate")]
impl Drop for W4ResetGuard {
    fn drop(&mut self) {
        w4::reset_local_for_test();
        w4::set_test_watermark_check(None);
    }
}

#[cfg(feature = "uia-w4-candidate")]
async fn w4_prepare_fixture(name: &str, text: &str) -> W4PurposeFixture {
    let env = CandidateEnvGuard::enabled();
    let dir = tempfile::tempdir().unwrap();
    let (store, path) = file_store(&dir, name);
    let state = state(&store, vec![session()]);
    let action_store = state.codex_control.router.store().clone();
    let app = crate::remote::server::router(state);
    let (cookie_name, value) = pair_via_pin(&app).await;
    let jar = format!("{cookie_name}={value}");
    std::fs::write(env.approved_device_path(), &value).unwrap();
    crate::remote::codex_uia_send::set_test_approved_device(Some(value));
    let issued = issue(&app, &jar, THREAD_A).await;
    // T6 P1-1：prepare 只接受手机 bind 已持久化的用途元组，必须先登记。
    let (bind_status, bind_reply) =
        bind_w4_purpose(&app, &jar, &issued, text, "w4-fixture-generation", 0).await;
    assert_eq!(
        bind_status,
        StatusCode::OK,
        "prepare 前 bind 失败: {bind_reply}"
    );
    assert_eq!(bind_reply["status"], "w4_purpose_bound", "{bind_reply}");
    let (script, provider) = scripted_desktop(THREAD_A, THREAD_A, THREAD_B);
    let index = provider.index_handle();
    let lineage = script.watcher.lineage_for(&index.lock().unwrap());
    let hooks =
        w4::install_test_w4_hooks(provider.clone(), index, lineage, script.expected.clone());
    w4::reset_local_for_test();
    let reset = W4ResetGuard;
    w4::start_local(action_store).expect("候选环境应能启动 W4 协调器");
    w4::set_test_watermark_check(Some(Arc::new(|_, _| true)));
    assert_eq!(
        w4::prepare_action_local(&issued.id, text).await,
        PrepareOutcome::Prepared
    );
    let prepared = provider.draft().expect("prepare 必须填入本轮自有稿");
    W4PurposeFixture {
        app,
        jar,
        path,
        issued,
        provider,
        script: Some(script),
        _script_guard: None,
        prepared,
        _hooks: hooks,
        _reset: reset,
        _dir: dir,
        _env: env,
    }
}

fn sha256_hex(text: &str) -> String {
    use sha2::Digest;
    sha2::Sha256::digest(text.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// 复审 Important A：用途行在写稿前持久；进程重启（内存 Round/冻结稿全丢）后
/// 同一 W4 票 POST 只能零写结案为 NotSent，桌面稿为空也不得回落普通发送链。
#[cfg(feature = "uia-w4-candidate")]
#[tokio::test]
async fn w4_persisted_purpose_blocks_normal_chain_after_restart() {
    let text = "W4 持久用途重启反例正文";
    let mut f = w4_prepare_fixture("w4-purpose-restart", text).await;
    let (purpose, stored_digest): (String, String) = Connection::open(&f.path)
        .unwrap()
        .query_row(
            "SELECT purpose,payload_digest FROM codex_uia_w4_purpose WHERE action_id=?1",
            [&f.issued.id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("prepare 必须持久冻结 W4 用途");
    assert_eq!(purpose, "w4_verify_refusal");
    assert_eq!(stored_digest, sha256_hex(text));

    // 模拟进程重启：协调器与内存 Round/PreparedDraft 全部消失；用户还清空了桌面稿。
    w4::reset_local_for_test();
    assert!(f.provider.clear_draft(&f.prepared));
    assert_eq!(f.provider.draft(), None);
    let before_post = f.provider.calls();
    f.install_script();
    let (status, reply) = send(&f.app, &f.jar, &f.issued, text).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["reasonCode"], "uia_binding_lost", "{reply}");
    f.assert_zero_post_calls(&before_post);

    let (_, action_state, receipt) = persisted_action(&f.path, &f.issued);
    assert_eq!(action_state, "rejected", "receipt={receipt}");
    let persisted: Value = serde_json::from_str(&receipt).unwrap();
    assert_eq!(persisted["delivery"], "not_sent", "{persisted}");
    assert_eq!(persisted["reasonCode"], "uia_binding_lost");
    let (status, action) = get_action(&f.app, &f.jar, &f.issued).await;
    assert_eq!(status, StatusCode::OK, "{action}");
    assert_eq!(action["receipt"], persisted);
    // 没有授权来源：本机清稿仍不调用，桌面保持用户手动清空后的状态。
    assert_eq!(w4::clear_local().await, ClearOutcome::NotCalled);
    assert_eq!(f.provider.draft(), None);
}

/// 复审 Important A：持久用途动作在 prepare 后票据过期，POST 仍必须持久 NotSent
/// （不得因过期封印变成“从未登记”，也不得普通发送）。
#[cfg(feature = "uia-w4-candidate")]
#[tokio::test]
async fn w4_expired_purpose_ticket_still_settles_not_sent() {
    let text = "W4 用途票过期反例正文";
    let f = w4_prepare_fixture("w4-purpose-expired-ticket", text).await;
    Connection::open(&f.path)
        .unwrap()
        .execute(
            "UPDATE codex_uia_action_ticket SET expires_at=0 WHERE action_id=?1",
            [&f.issued.id],
        )
        .unwrap();
    let before_post = f.provider.calls();
    let (status, reply) = send(&f.app, &f.jar, &f.issued, text).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["reasonCode"], "uia_prepare_expired", "{reply}");
    f.assert_zero_post_calls(&before_post);
    let (_, action_state, receipt) = persisted_action(&f.path, &f.issued);
    assert_eq!(action_state, "rejected", "receipt={receipt}");
    let persisted: Value = serde_json::from_str(&receipt).unwrap();
    assert_eq!(persisted["delivery"], "not_sent", "{persisted}");
    assert_eq!(persisted["reasonCode"], "uia_prepare_expired");
    assert_eq!(w4::clear_local().await, ClearOutcome::NotCalled);
    assert_eq!(f.draft(), f.prepared);
}

/// Critical 2：用途表读错必须与「没有用途行」区分。读错时 POST 只能零写拒绝
/// （`uia_ledger_unavailable`），不得登记动作、不得回落普通 UIA 发送链。
///
/// 覆盖两条入口：无票 POST 直达 `session_send_via_uia` 的三态分类；带票 POST
/// 先经过 API 层早期过期封印，其用途读取同样必须零写拒绝。
#[cfg(feature = "uia-w4-candidate")]
#[tokio::test]
async fn w4_purpose_ledger_read_error_refuses_post_without_writes() {
    let text = "W4 用途账本读错反例正文";
    let f = w4_prepare_fixture("w4-purpose-ledger-error", text).await;
    Connection::open(&f.path)
        .unwrap()
        .execute(
            "ALTER TABLE codex_uia_w4_purpose RENAME TO codex_uia_w4_purpose_unreadable",
            [],
        )
        .unwrap();
    let before_post = f.provider.calls();
    let action_rows = |path: &Path, id: &str| -> i64 {
        Connection::open(path)
            .unwrap()
            .query_row(
                "SELECT COUNT(*) FROM codex_actions WHERE action_id=?1",
                [id],
                |row| row.get(0),
            )
            .unwrap()
    };

    // ① 无票：跳过 API 层早期封印，直接验证 session 内三态分类。
    let (status, reply) = request(
        &f.app,
        "POST",
        "/m/api/v1/session-send",
        Some(&f.jar),
        Some(json!({
            "sessionId": THREAD_A,
            "text": text,
            "actionId": f.issued.id,
            "codexRoute": "desktop_uia",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["reasonCode"], "uia_ledger_unavailable", "{reply}");
    f.assert_zero_post_calls(&before_post);
    assert_eq!(
        action_rows(&f.path, &f.issued.id),
        0,
        "账本读错时不得登记动作"
    );

    // ② 带票：API 层早期封印的用途读取也必须零写拒绝。
    let (status, reply) = send(&f.app, &f.jar, &f.issued, text).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["reasonCode"], "uia_ledger_unavailable", "{reply}");
    f.assert_zero_post_calls(&before_post);
    assert_eq!(
        action_rows(&f.path, &f.issued.id),
        0,
        "账本读错时不得登记动作"
    );
    assert_eq!(w4::clear_local().await, ClearOutcome::NotCalled);
    assert_eq!(f.draft(), f.prepared);
}

/// Critical 2：初次分类早于单飞锁。分类为 None 后、锁前用途行被并发 prepare
/// 冻结 → 锁内重查必须按 W4 零写结案为 NotSent，不得进入普通 UIA 发送链。
#[cfg(feature = "uia-w4-candidate")]
#[tokio::test]
async fn w4_purpose_frozen_after_initial_classification_settles_not_sent() {
    struct ResetHook;
    impl Drop for ResetHook {
        fn drop(&mut self) {
            crate::remote::codex_uia_send::set_test_w4_purpose_race_hook(None);
        }
    }

    let env = CandidateEnvGuard::enabled();
    let dir = tempfile::tempdir().unwrap();
    let (store, path) = file_store(&dir, "w4-purpose-lock-recheck");
    let app = crate::remote::server::router(state(&store, vec![session()]));
    let (cookie_name, device_id) = pair_via_pin(&app).await;
    let jar = format!("{cookie_name}={device_id}");
    std::fs::write(env.approved_device_path(), &device_id).unwrap();
    crate::remote::codex_uia_send::set_test_approved_device(Some(device_id.clone()));
    let issued = issue(&app, &jar, THREAD_A).await;
    let (script, provider) = scripted_desktop(THREAD_A, THREAD_A, THREAD_B);
    let _script = install_test_desktop_script(script);

    let text = "W4 锁内重查反例正文";
    let now = crate::services::codex_control::queue::now_ms();
    let hook_path = path.clone();
    let hook_action = issued.id.clone();
    let hook_device = device_id;
    let hook_digest = sha256_hex(text);
    // 用途行必须绑定本次原票摘要（2026-12-04 复审 P1-C）与 T6 P1-1 完整草稿
    // 元组；夹具用服务端签发的同一张票，模拟手机 bind 已落库的用途行。
    let hook_ticket = crate::remote::codex_uia_scope::ticket_digest(&issued.ticket);
    crate::remote::codex_uia_send::set_test_w4_purpose_race_hook(Some(Arc::new(move || {
        Connection::open(&hook_path)
            .unwrap()
            .execute(
                "INSERT INTO codex_uia_w4_purpose \
                   (action_id,device_id,thread_id,host_id,payload_digest,ticket_digest, \
                    draft_generation,draft_revision,purpose_revision,expires_at,purpose,created_at) \
                 VALUES (?1,?2,?3,?4,?5,?6,'race-generation',0,1,?7,'w4_verify_refusal',?8)",
                rusqlite::params![
                    hook_action,
                    hook_device,
                    THREAD_A,
                    crate::remote::codex_uia_scope::HOST_ID,
                    hook_digest,
                    hook_ticket,
                    now + 60_000,
                    now
                ],
            )
            .unwrap();
    })));
    let _reset = ResetHook;

    let before_post = provider.calls();
    let (status, reply) = send(&app, &jar, &issued, text).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["reasonCode"], "uia_binding_lost", "{reply}");
    for call in [
        ScriptedCall::BringForeground,
        ScriptedCall::Navigate,
        ScriptedCall::Fill,
        ScriptedCall::Clear,
        ScriptedCall::Submit,
        ScriptedCall::Invoke,
    ] {
        assert_eq!(
            provider.count(call),
            before_post.iter().filter(|seen| **seen == call).count(),
            "锁内重查后的 W4 结案不得调用 {call:?}"
        );
    }
    let (thread, action_state, receipt) = persisted_action(&path, &issued);
    assert_eq!(thread, THREAD_A);
    assert_eq!(action_state, "rejected", "receipt={receipt}");
    let persisted: Value = serde_json::from_str(&receipt).unwrap();
    assert_eq!(persisted["delivery"], "not_sent", "{persisted}");
    assert_eq!(persisted["reasonCode"], "uia_binding_lost");
    assert_eq!(w4::clear_local().await, ClearOutcome::NotCalled);
}

/// 复审 Important B：verify 采样后重判 A/B 水位；prepare 后水位变化 → 不给
/// DraftPresent、不授权清稿、零写。
#[cfg(feature = "uia-w4-candidate")]
#[tokio::test]
async fn w4_watermark_change_after_prepare_refuses_post() {
    let text = "W4 水位变化 POST 反例正文";
    let mut f = w4_prepare_fixture("w4-watermark-post", text).await;
    f.install_script();
    // 模拟 prepare 后目标/旁路正式水位被改写：验拒发不得再采信陈旧证据。
    w4::set_test_watermark_check(Some(Arc::new(|_, _| false)));
    let before_post = f.provider.calls();
    let (status, reply) = send(&f.app, &f.jar, &f.issued, text).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["reasonCode"], "uia_post_unverified", "{reply}");
    f.assert_zero_post_calls(&before_post);
    assert_ne!(w4::status_local()["state"], "authorized");
    assert_eq!(w4::clear_local().await, ClearOutcome::NotCalled);
    assert_eq!(f.provider.count(ScriptedCall::Clear), 0);
    assert_eq!(f.draft(), f.prepared);
}

/// 复审 Important B：清稿前重判原票当前截止与 A/B 水位；授权后票过期 →
/// 保稿、零 clear。
#[cfg(feature = "uia-w4-candidate")]
#[tokio::test]
async fn w4_ticket_expiry_after_refusal_keeps_draft() {
    let text = "W4 票过期清稿反例正文";
    let mut f = w4_prepare_fixture("w4-clear-ticket-expiry", text).await;
    f.install_script();
    let (status, reply) = send(&f.app, &f.jar, &f.issued, text).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["reasonCode"], "uia_draft_present", "{reply}");
    assert_eq!(w4::status_local()["state"], "authorized");
    Connection::open(&f.path)
        .unwrap()
        .execute(
            "UPDATE codex_uia_action_ticket SET expires_at=0 WHERE action_id=?1",
            [&f.issued.id],
        )
        .unwrap();
    assert_eq!(w4::clear_local().await, ClearOutcome::NotCalled);
    assert_eq!(f.provider.count(ScriptedCall::Clear), 0);
    assert_eq!(f.draft(), f.prepared);
}

/// 复审 Important B：授权后 A/B 水位变化 → 最终 clear 边界拒绝，保稿、零 clear。
#[cfg(feature = "uia-w4-candidate")]
#[tokio::test]
async fn w4_watermark_change_after_refusal_keeps_draft() {
    let text = "W4 水位变化清稿反例正文";
    let mut f = w4_prepare_fixture("w4-clear-watermark", text).await;
    f.install_script();
    let (status, reply) = send(&f.app, &f.jar, &f.issued, text).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["reasonCode"], "uia_draft_present", "{reply}");
    assert_eq!(w4::status_local()["state"], "authorized");
    w4::set_test_watermark_check(Some(Arc::new(|_, _| false)));
    assert_eq!(w4::clear_local().await, ClearOutcome::NotCalled);
    assert_eq!(f.provider.count(ScriptedCall::Clear), 0);
    assert_eq!(f.draft(), f.prepared);
}

#[cfg(feature = "uia-w4-candidate")]
#[tokio::test]
async fn w4_wrong_ticket_cannot_settle_original_purpose() {
    let text = "synthetic payload";
    let f = w4_prepare_fixture("w4-wrong-ticket", text).await;
    let other = issue(&f.app, &f.jar, THREAD_A).await;
    let wrong = IssuedAction {
        id: f.issued.id.clone(),
        ticket: other.ticket,
        thread: f.issued.thread.clone(),
    };
    let before = f.provider.calls();
    let _ = send(&f.app, &f.jar, &wrong, text).await;
    let conn = Connection::open(&f.path).unwrap();
    let count = |table: &str| -> i64 {
        conn.query_row(
            &format!("SELECT COUNT(*) FROM {table} WHERE action_id=?1"),
            [&f.issued.id],
            |r| r.get(0),
        )
        .unwrap()
    };
    assert_eq!(count("codex_actions"), 0);
    assert_eq!(count("codex_uia_w4_purpose"), 1);
    f.assert_zero_post_calls(&before);
    conn.execute(
        "UPDATE codex_uia_action_ticket SET expires_at=0 WHERE action_id=?1",
        [&f.issued.id],
    )
    .unwrap();
    let (_, reply) = send(&f.app, &f.jar, &f.issued, text).await;
    assert_eq!(reply["reasonCode"], "uia_prepare_expired");
    let (_, state, receipt) = persisted_action(&f.path, &f.issued);
    assert_eq!(state, "rejected");
    assert_eq!(
        serde_json::from_str::<Value>(&receipt).unwrap()["delivery"],
        "not_sent"
    );
}

#[cfg(feature = "uia-w4-candidate")]
#[tokio::test]
async fn w4_missing_ticket_does_not_register_action() {
    let text = "synthetic payload";
    let f = w4_prepare_fixture("w4-missing-ticket", text).await;
    let before = f.provider.calls();
    let _ = request(&f.app, "POST", "/m/api/v1/session-send", Some(&f.jar), Some(json!({"sessionId": THREAD_A, "text": text, "actionId": f.issued.id, "codexRoute": "desktop_uia"}))).await;
    let count: i64 = Connection::open(&f.path)
        .unwrap()
        .query_row(
            "SELECT COUNT(*) FROM codex_actions WHERE action_id=?1",
            [&f.issued.id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(count, 0);
    f.assert_zero_post_calls(&before);
    let (status, action) = get_action(&f.app, &f.jar, &f.issued).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(action["status"], "desktop_uia_in_progress");
    assert!(action["receipt"].is_null());
}

#[cfg(feature = "uia-w4-candidate")]
async fn w4_expired_get_post_same_receipt(get_first: bool) {
    let text = "synthetic payload";
    let f = w4_prepare_fixture(
        if get_first {
            "w4-get-first"
        } else {
            "w4-post-first"
        },
        text,
    )
    .await;
    Connection::open(&f.path)
        .unwrap()
        .execute(
            "UPDATE codex_uia_action_ticket SET expires_at=0 WHERE action_id=?1",
            [&f.issued.id],
        )
        .unwrap();
    let (get, post) = if get_first {
        let (_, get) = get_action(&f.app, &f.jar, &f.issued).await;
        let (_, post) = send(&f.app, &f.jar, &f.issued, text).await;
        (get, post)
    } else {
        let (_, post) = send(&f.app, &f.jar, &f.issued, text).await;
        let (_, get) = get_action(&f.app, &f.jar, &f.issued).await;
        (get, post)
    };
    assert_eq!(get["receipt"]["reasonCode"], "uia_prepare_expired");
    assert_eq!(post["reasonCode"], "uia_prepare_expired");
    assert_eq!(get["receipt"], post["receipt"]);
    assert_eq!(get["status"], "desktop_uia_not_touched");
    assert_eq!(post["status"], "desktop_uia_not_touched");
}

#[cfg(feature = "uia-w4-candidate")]
#[tokio::test]
async fn w4_expired_get_before_post_same_receipt() {
    w4_expired_get_post_same_receipt(true).await;
}

#[cfg(feature = "uia-w4-candidate")]
#[tokio::test]
async fn w4_expired_post_before_get_same_receipt() {
    w4_expired_get_post_same_receipt(false).await;
}

#[cfg(feature = "uia-w4-candidate")]
#[tokio::test]
async fn w4_stale_reserved_requires_original_ticket_to_settle() {
    let text = "synthetic payload";
    let f = w4_prepare_fixture("w4-stale-reserved", text).await;
    let other = issue(&f.app, &f.jar, THREAD_A).await;
    let conn = Connection::open(&f.path).unwrap();
    conn.execute("INSERT INTO codex_actions (action_id,device_id,device_name,thread_id,kind,payload_hash,client_message_id,state,route,created_at,updated_at) SELECT action_id,device_id,'synthetic',thread_id,'send',payload_digest,action_id,'reserved','desktop_uia',created_at,created_at FROM codex_uia_w4_purpose WHERE action_id=?1", [&f.issued.id]).unwrap();
    w4::reset_local_for_test();
    let wrong = IssuedAction {
        id: f.issued.id.clone(),
        ticket: other.ticket,
        thread: f.issued.thread.clone(),
    };
    let before = f.provider.calls();
    let _ = send(&f.app, &f.jar, &wrong, text).await;
    assert_eq!(persisted_action(&f.path, &f.issued).1, "reserved");
    let (_, reply) = send(&f.app, &f.jar, &f.issued, text).await;
    assert_eq!(reply["reasonCode"], "uia_binding_lost");
    let (_, state, receipt) = persisted_action(&f.path, &f.issued);
    assert_eq!(state, "rejected");
    assert_eq!(
        serde_json::from_str::<Value>(&receipt).unwrap()["delivery"],
        "not_sent"
    );
    f.assert_zero_post_calls(&before);
}

#[cfg(feature = "uia-w4-candidate")]
async fn w4_clear_final_guard_case(fail_final: bool) {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let text = "synthetic payload";
    let mut f = w4_prepare_fixture(
        if fail_final {
            "w4-final-false"
        } else {
            "w4-final-true"
        },
        text,
    )
    .await;
    f.install_script();
    let (_, reply) = send(&f.app, &f.jar, &f.issued, text).await;
    assert_eq!(reply["reasonCode"], "uia_draft_present");
    let calls = Arc::new(AtomicUsize::new(0));
    let seen = calls.clone();
    // 测试环境依次调用入口水位、戳基线、final_guard；前两次必须放行。
    w4::set_test_watermark_check(Some(Arc::new(move |_, _| {
        let n = seen.fetch_add(1, Ordering::SeqCst);
        !fail_final || n < 2
    })));
    let outcome = w4::clear_local().await;
    assert!(calls.load(Ordering::SeqCst) >= 3);
    if fail_final {
        assert_eq!(outcome, ClearOutcome::NotCalled);
        assert_eq!(f.provider.count(ScriptedCall::Clear), 0);
        assert_eq!(f.draft(), f.prepared);
    } else {
        assert_eq!(outcome, ClearOutcome::ConfirmedEmpty);
        assert_eq!(f.provider.count(ScriptedCall::Clear), 1);
        assert_eq!(f.provider.draft(), None);
    }
}

#[cfg(feature = "uia-w4-candidate")]
#[tokio::test]
async fn w4_clear_final_guard_rejects_changed_watermark() {
    w4_clear_final_guard_case(true).await;
}

#[cfg(feature = "uia-w4-candidate")]
#[tokio::test]
async fn w4_clear_final_guard_allows_stable_watermark() {
    w4_clear_final_guard_case(false).await;
}

// ============================================================
// T6 P1-1：W4 bind / verify_refusal / prepare / clear
// ============================================================

#[cfg(feature = "uia-w4-candidate")]
fn w4_action_row_count(path: &Path, action_id: &str) -> i64 {
    Connection::open(path)
        .unwrap()
        .query_row(
            "SELECT COUNT(*) FROM codex_actions WHERE action_id=?1",
            [action_id],
            |row| row.get(0),
        )
        .unwrap()
}

#[cfg(feature = "uia-w4-candidate")]
fn w4_purpose_row_count(path: &Path, action_id: &str) -> i64 {
    Connection::open(path)
        .unwrap()
        .query_row(
            "SELECT COUNT(*) FROM codex_uia_w4_purpose WHERE action_id=?1",
            [action_id],
            |row| row.get(0),
        )
        .unwrap()
}

/// `bind`：同一完整元组幂等回同一 revision，只写一用途行；不建动作行、不核销原票。
#[cfg(feature = "uia-w4-candidate")]
#[tokio::test]
async fn w4_purpose_bind_is_idempotent_and_writes_one_row() {
    let env = CandidateEnvGuard::enabled();
    let dir = tempfile::tempdir().unwrap();
    let (store, path) = file_store(&dir, "w4-bind-idempotent");
    let app = crate::remote::server::router(state(&store, vec![session()]));
    let (name, value) = pair_via_pin(&app).await;
    let jar = format!("{name}={value}");
    std::fs::write(env.approved_device_path(), &value).unwrap();
    crate::remote::codex_uia_send::set_test_approved_device(Some(value));
    let issued = issue(&app, &jar, THREAD_A).await;
    let text = "W4 绑定幂等正文";
    let digest = sha256_hex(text);
    let meta = w4_purpose_meta(
        "bind",
        crate::remote::codex_uia_scope::HOST_ID,
        THREAD_A,
        "bind-generation-1",
        0,
        &digest,
        Some(crate::services::codex_control::queue::now_ms() + 60_000),
    );
    let (status, first) = w4_purpose_post(&app, &jar, &issued, meta.clone()).await;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert_eq!(first["status"], "w4_purpose_bound", "{first}");
    assert_eq!(first["purposeRevision"], 1, "{first}");
    let (status, second) = w4_purpose_post(&app, &jar, &issued, meta).await;
    assert_eq!(status, StatusCode::OK, "{second}");
    assert_eq!(second["status"], "w4_purpose_bound", "{second}");
    assert_eq!(second["purposeRevision"], 1, "{second}");
    assert_eq!(w4_purpose_row_count(&path, &issued.id), 1);
    assert_eq!(w4_action_row_count(&path, &issued.id), 0);
    let conn = Connection::open(&path).unwrap();
    let stored: (String, i64, i64, String, String, Option<String>) = conn
        .query_row(
            "SELECT draft_generation,draft_revision,purpose_revision,payload_digest,host_id, \
                    (SELECT disposition FROM codex_uia_action_ticket WHERE action_id=?1) \
             FROM codex_uia_w4_purpose WHERE action_id=?1",
            [&issued.id],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                ))
            },
        )
        .unwrap();
    assert_eq!(stored.0, "bind-generation-1");
    assert_eq!(stored.1, 0);
    assert_eq!(stored.2, 1);
    assert_eq!(stored.3, digest);
    assert_eq!(stored.4, crate::remote::codex_uia_scope::HOST_ID);
    assert_eq!(stored.5, None, "bind 不得核销原票");
}

/// `bind` 反例：不同元组/错票/普通登记抢先/过期票/非 UIA/附件/越队/未知子操作
/// ——全部零动作行、零用途新增、零桌面调用。
#[cfg(feature = "uia-w4-candidate")]
#[tokio::test]
async fn w4_purpose_bind_rejects_conflicts_and_bad_shapes_without_writes() {
    let env = CandidateEnvGuard::enabled();
    let dir = tempfile::tempdir().unwrap();
    let (store, path) = file_store(&dir, "w4-bind-negatives");
    let app = crate::remote::server::router(state(&store, vec![session()]));
    let (name, value) = pair_via_pin(&app).await;
    let jar = format!("{name}={value}");
    std::fs::write(env.approved_device_path(), &value).unwrap();
    crate::remote::codex_uia_send::set_test_approved_device(Some(value.clone()));
    let issued = issue(&app, &jar, THREAD_A).await;
    let text = "W4 绑定反例正文";
    let digest = sha256_hex(text);
    let expires = crate::services::codex_control::queue::now_ms() + 60_000;
    let host = crate::remote::codex_uia_scope::HOST_ID;
    let (status, ok) = w4_purpose_post(
        &app,
        &jar,
        &issued,
        w4_purpose_meta("bind", host, THREAD_A, "gen-a", 0, &digest, Some(expires)),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{ok}");
    // 不同元组（代际/修订/摘要/截止任一不同）→ 409，原行不覆写。
    for meta in [
        w4_purpose_meta("bind", host, THREAD_A, "gen-b", 0, &digest, Some(expires)),
        w4_purpose_meta("bind", host, THREAD_A, "gen-a", 1, &digest, Some(expires)),
        w4_purpose_meta(
            "bind",
            host,
            THREAD_A,
            "gen-a",
            0,
            &sha256_hex("另一段正文"),
            Some(expires),
        ),
    ] {
        let (status, reply) = w4_purpose_post(&app, &jar, &issued, meta).await;
        assert_eq!(status, StatusCode::CONFLICT, "{reply}");
        assert_eq!(reply["reasonCode"], "w4_purpose_conflict", "{reply}");
    }
    assert_eq!(w4_purpose_row_count(&path, &issued.id), 1);

    // bindRequestId：bind 回执原样回显（手机据此确认回执归属）；服务端不落库。
    let echoed = issue(&app, &jar, THREAD_A).await;
    let mut with_request = w4_purpose_meta(
        "bind",
        host,
        THREAD_A,
        "gen-echo",
        0,
        &digest,
        Some(crate::services::codex_control::queue::now_ms() + 60_000),
    );
    with_request["bindRequestId"] = json!("phone-bind-request-1");
    let (status, reply) = w4_purpose_post(&app, &jar, &echoed, with_request).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["status"], "w4_purpose_bound", "{reply}");
    assert_eq!(reply["bindRequestId"], "phone-bind-request-1", "{reply}");
    assert_eq!(w4_purpose_row_count(&path, &echoed.id), 1);
    // verify_refusal 不接受该键（严格白名单不因回显字段放宽）。
    let (status, reply) = w4_purpose_post(&app, &jar, &echoed, {
        let mut meta = w4_purpose_meta(
            "verify_refusal",
            host,
            THREAD_A,
            "gen-echo",
            0,
            &digest,
            None,
        );
        meta["bindRequestId"] = json!("phone-bind-request-1");
        meta
    })
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{reply}");

    // 错票：同 actionId、另一张票 → ticket_invalid，零写。
    let other = issue(&app, &jar, THREAD_A).await;
    let wrong = IssuedAction {
        id: issued.id.clone(),
        ticket: other.ticket.clone(),
        thread: issued.thread.clone(),
    };
    let (status, reply) = w4_purpose_post(
        &app,
        &jar,
        &wrong,
        w4_purpose_meta("bind", host, THREAD_A, "gen-a", 0, &digest, Some(expires)),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{reply}");

    // 普通登记抢先：动作行先落账 → bind 409，零用途新增。
    let raced = issue(&app, &jar, THREAD_A).await;
    Connection::open(&path)
        .unwrap()
        .execute(
            "INSERT INTO codex_actions \
               (action_id,device_id,device_name,thread_id,kind,payload_hash,client_message_id,state,route,created_at,updated_at) \
             VALUES (?1,?2,'synthetic',?3,'send',?4,?1,'reserved','desktop_uia',0,0)",
            rusqlite::params![raced.id, value, THREAD_A, digest],
        )
        .unwrap();
    let (status, reply) = w4_purpose_post(
        &app,
        &jar,
        &raced,
        w4_purpose_meta("bind", host, THREAD_A, "gen-a", 0, &digest, Some(expires)),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{reply}");
    assert_eq!(w4_purpose_row_count(&path, &raced.id), 0);

    // 过期票：原票 expires_at=0 → ticket_invalid。
    let expired = issue(&app, &jar, THREAD_A).await;
    Connection::open(&path)
        .unwrap()
        .execute(
            "UPDATE codex_uia_action_ticket SET expires_at=0 WHERE action_id=?1",
            [&expired.id],
        )
        .unwrap();
    let (status, reply) = w4_purpose_post(
        &app,
        &jar,
        &expired,
        w4_purpose_meta("bind", host, THREAD_A, "gen-a", 0, &digest, Some(expires)),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{reply}");
    assert_eq!(w4_purpose_row_count(&path, &expired.id), 0);

    // 非 UIA 路由/附件/越队/实例 ID/未知子操作/错类型：零写拒绝。
    for body in [
        json!({
            "sessionId": THREAD_A, "actionId": issued.id, "actionTicket": issued.ticket,
            "codexRoute": "desktop_ipc",
            "w4Purpose": w4_purpose_meta("bind", host, THREAD_A, "gen-a", 0, &digest, Some(expires)),
        }),
        json!({
            "sessionId": THREAD_A, "actionId": issued.id, "actionTicket": issued.ticket,
            "codexRoute": "desktop_uia", "text": "<image path=\"C:\\\\x.png\">",
            "w4Purpose": w4_purpose_meta("bind", host, THREAD_A, "gen-a", 0, &digest, Some(expires)),
        }),
        json!({
            "sessionId": THREAD_A, "actionId": issued.id, "actionTicket": issued.ticket,
            "codexRoute": "desktop_uia", "queueOnly": true,
            "w4Purpose": w4_purpose_meta("bind", host, THREAD_A, "gen-a", 0, &digest, Some(expires)),
        }),
        json!({
            "sessionId": THREAD_A, "actionId": issued.id, "actionTicket": issued.ticket,
            "codexRoute": "desktop_uia", "instanceId": "inst",
            "w4Purpose": w4_purpose_meta("bind", host, THREAD_A, "gen-a", 0, &digest, Some(expires)),
        }),
        json!({
            "sessionId": THREAD_A, "actionId": issued.id, "actionTicket": issued.ticket,
            "codexRoute": "desktop_uia",
            "w4Purpose": {"op": "finalize", "hostId": host, "threadId": THREAD_A},
        }),
        json!({
            "sessionId": THREAD_A, "actionId": issued.id, "actionTicket": issued.ticket,
            "codexRoute": "desktop_uia",
            "w4Purpose": {"op": "bind", "hostId": host, "threadId": THREAD_A,
                "draftGeneration": "gen-a", "draftRevision": "0",
                "payloadDigest": sha256_hex(text), "expiresAt": expires},
        }),
    ] {
        let (status, reply) = request(
            &app,
            "POST",
            "/m/api/v1/session-send",
            Some(&jar),
            Some(body),
        )
        .await;
        assert!(
            status == StatusCode::BAD_REQUEST || status == StatusCode::CONFLICT,
            "{reply}"
        );
    }
    assert_eq!(w4_purpose_row_count(&path, &issued.id), 1);
    assert_eq!(w4_action_row_count(&path, &issued.id), 0);
}

/// `w4Purpose` 三态：**只有字段缺席**才进普通发送；显式 `null`（或非对象错
/// 形态）必须拒绝——绝不把 `w4Purpose:null` 当普通消息派发（那会让受保护的
/// 原稿以新动作投递）。同时证明缺席形态仍走既有普通发送判据，未被误并入用途分支。
#[cfg(feature = "uia-w4-candidate")]
#[tokio::test]
async fn w4_purpose_explicit_null_is_rejected_not_sent_as_plain_message() {
    let env = CandidateEnvGuard::enabled();
    let dir = tempfile::tempdir().unwrap();
    let (store, path) = file_store(&dir, "w4-purpose-explicit-null");
    let app = crate::remote::server::router(state(&store, vec![session()]));
    let (name, value) = pair_via_pin(&app).await;
    let jar = format!("{name}={value}");
    std::fs::write(env.approved_device_path(), &value).unwrap();
    crate::remote::codex_uia_send::set_test_approved_device(Some(value));
    let issued = issue(&app, &jar, THREAD_A).await;

    // 显式 null：400 w4_purpose_invalid，零动作行、零用途行。
    let (status, reply) = request(
        &app,
        "POST",
        "/m/api/v1/session-send",
        Some(&jar),
        Some(json!({
            "sessionId": THREAD_A,
            "text": "不得作为普通消息派发",
            "actionId": issued.id,
            "actionTicket": issued.ticket,
            "codexRoute": "desktop_uia",
            "w4Purpose": null,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{reply}");
    assert_eq!(reply["error"], "w4_purpose_invalid", "{reply}");
    assert_eq!(reply["reasonCode"], "w4_purpose_invalid", "{reply}");
    assert_eq!(w4_action_row_count(&path, &issued.id), 0);
    assert_eq!(w4_purpose_row_count(&path, &issued.id), 0);

    // 非对象错形态（字符串/数组/布尔/数字）：同样拒绝且零写。
    for wrong in [json!("bind"), json!([1, 2, 3]), json!(true), json!(7)] {
        let (status, reply) = request(
            &app,
            "POST",
            "/m/api/v1/session-send",
            Some(&jar),
            Some(json!({
                "sessionId": THREAD_A,
                "text": "错形态也不得派发",
                "actionId": issued.id,
                "actionTicket": issued.ticket,
                "codexRoute": "desktop_uia",
                "w4Purpose": wrong,
            })),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{reply}");
        assert_eq!(reply["error"], "w4_purpose_invalid", "{reply}");
        assert_eq!(w4_action_row_count(&path, &issued.id), 0);
        assert_eq!(w4_purpose_row_count(&path, &issued.id), 0);
    }

    // 字段**缺席**的普通发送不被并入用途分支：仍是既有 bad_request（空正文），
    // 不是 w4_purpose_invalid。
    let (status, reply) = request(
        &app,
        "POST",
        "/m/api/v1/session-send",
        Some(&jar),
        Some(json!({"sessionId": THREAD_A, "text": ""})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{reply}");
    assert_eq!(reply["error"], "bad_request", "{reply}");
}

/// 没有手机 `bind` → prepare `NotCalled`、零 Fill、零用途新增。
#[cfg(feature = "uia-w4-candidate")]
#[tokio::test]
async fn w4_prepare_without_bind_is_not_called_and_never_fills() {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            w4::reset_local_for_test();
            w4::set_test_watermark_check(None);
        }
    }
    let env = CandidateEnvGuard::enabled();
    let dir = tempfile::tempdir().unwrap();
    let (store, path) = file_store(&dir, "w4-prepare-unbound");
    let state = state(&store, vec![session()]);
    let action_store = state.codex_control.router.store().clone();
    let app = crate::remote::server::router(state);
    let (name, value) = pair_via_pin(&app).await;
    let jar = format!("{name}={value}");
    std::fs::write(env.approved_device_path(), &value).unwrap();
    crate::remote::codex_uia_send::set_test_approved_device(Some(value));
    let issued = issue(&app, &jar, THREAD_A).await;
    let (script, provider) = scripted_desktop(THREAD_A, THREAD_A, THREAD_B);
    let index = provider.index_handle();
    let lineage = script.watcher.lineage_for(&index.lock().unwrap());
    let _hooks =
        w4::install_test_w4_hooks(provider.clone(), index, lineage, script.expected.clone());
    w4::reset_local_for_test();
    let _reset = Reset;
    w4::start_local(action_store).unwrap();
    w4::set_test_watermark_check(Some(Arc::new(|_, _| true)));
    assert_eq!(
        w4::prepare_action_local(&issued.id, "未绑定正文").await,
        PrepareOutcome::NotCalled
    );
    assert_eq!(provider.count(ScriptedCall::Fill), 0);
    assert_eq!(w4_purpose_row_count(&path, &issued.id), 0);
    assert_eq!(w4_action_row_count(&path, &issued.id), 0);
    assert_eq!(w4::clear_local().await, ClearOutcome::NotCalled);
}

/// 正例：bind → 本机 prepare → `verify_refusal` 仅当本轮精确临时稿在场时持久
/// `uia_draft_present`；手机零五类副作用、A/B 零增量；clear 各一次、二次 NotCalled。
#[cfg(feature = "uia-w4-candidate")]
#[tokio::test]
async fn w4_bind_prepare_verify_refusal_persists_draft_present_once() {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            w4::reset_local_for_test();
            w4::set_test_watermark_check(None);
        }
    }
    let env = CandidateEnvGuard::enabled();
    let dir = tempfile::tempdir().unwrap();
    let (store, path) = file_store(&dir, "w4-verify-refusal-positive");
    let state = state(&store, vec![session()]);
    let action_store = state.codex_control.router.store().clone();
    // 基线用途行数：bind 之后应恰为 1。
    let app = crate::remote::server::router(state);
    let (name, value) = pair_via_pin(&app).await;
    let jar = format!("{name}={value}");
    std::fs::write(env.approved_device_path(), &value).unwrap();
    crate::remote::codex_uia_send::set_test_approved_device(Some(value));
    let issued = issue(&app, &jar, THREAD_A).await;
    let text = "W4 验拒发正例正文";
    let digest = sha256_hex(text);
    let generation = "positive-generation";
    let (status, bind_reply) = bind_w4_purpose(&app, &jar, &issued, text, generation, 0).await;
    assert_eq!(status, StatusCode::OK, "{bind_reply}");
    assert_eq!(bind_reply["purposeRevision"], 1, "{bind_reply}");

    let (script, provider) = scripted_desktop(THREAD_A, THREAD_A, THREAD_B);
    let index = script.index.index.clone();
    let index_before = index.lock().unwrap().clone();
    let expected = script.expected.clone();
    let index_handle = provider.index_handle();
    let lineage = script.watcher.lineage_for(&index_handle.lock().unwrap());
    let _hooks = w4::install_test_w4_hooks(provider.clone(), index_handle, lineage, expected);
    w4::reset_local_for_test();
    let _reset = Reset;
    w4::start_local(action_store).expect("候选环境应能启动 W4 协调器");
    w4::set_test_watermark_check(Some(Arc::new(|_, _| true)));
    assert_eq!(
        w4::prepare_action_local(&issued.id, text).await,
        PrepareOutcome::Prepared
    );
    let prepared_draft = provider.draft().expect("prepare 必须填入本轮自有稿");
    assert_eq!(provider.count(ScriptedCall::Fill), 1);

    let before = provider.calls();
    let expires = Connection::open(&path)
        .unwrap()
        .query_row(
            "SELECT expires_at FROM codex_uia_w4_purpose WHERE action_id=?1",
            [&issued.id],
            |row| row.get::<_, i64>(0),
        )
        .unwrap();
    let meta = w4_purpose_meta(
        "verify_refusal",
        crate::remote::codex_uia_scope::HOST_ID,
        THREAD_A,
        generation,
        0,
        &digest,
        Some(expires),
    );
    let (status, reply) = w4_purpose_post(&app, &jar, &issued, meta.clone()).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["status"], "desktop_uia_not_touched", "{reply}");
    assert_eq!(reply["reasonCode"], "uia_draft_present", "{reply}");
    assert_eq!(reply["receipt"]["delivery"], "not_sent", "{reply}");
    assert_eq!(
        reply["receipt"]["reasonCode"], "uia_draft_present",
        "{reply}"
    );
    assert_eq!(reply["uiaEditorMayHoldDraft"], false, "{reply}");
    // 手机五类副作用零：不允许置前/导航/填/清/Invoke。
    for call in [
        ScriptedCall::BringForeground,
        ScriptedCall::Navigate,
        ScriptedCall::Fill,
        ScriptedCall::Clear,
        ScriptedCall::Submit,
        ScriptedCall::Invoke,
    ] {
        assert_eq!(
            provider.count(call),
            before.iter().filter(|seen| **seen == call).count(),
            "verify_refusal 不得调用 {call:?}"
        );
    }
    // A/B 正式历史零增量。
    assert_eq!(
        index
            .lock()
            .unwrap()
            .records
            .iter()
            .map(|record| &record.formal_messages)
            .collect::<Vec<_>>(),
        index_before
            .records
            .iter()
            .map(|record| &record.formal_messages)
            .collect::<Vec<_>>()
    );
    assert_eq!(provider.draft().as_deref(), Some(prepared_draft.as_str()));
    let (_, action_state, receipt) = persisted_action(&path, &issued);
    assert_eq!(action_state, "rejected", "receipt={receipt}");
    let persisted: Value = serde_json::from_str(&receipt).unwrap();
    assert_eq!(persisted["delivery"], "not_sent", "{persisted}");
    assert_eq!(persisted["reasonCode"], "uia_draft_present");
    // 重复 verify_refusal：幂等回放，零新增调用、零新行。
    let after_verify = provider.calls();
    let (status, again) = w4_purpose_post(&app, &jar, &issued, meta).await;
    assert_eq!(status, StatusCode::OK, "{again}");
    assert_eq!(again["reasonCode"], "uia_draft_present", "{again}");
    assert_eq!(provider.calls(), after_verify);
    assert_eq!(w4_action_row_count(&path, &issued.id), 1);
    // 原票 GET 回放同一事实。
    let (status, action) = get_action(&app, &jar, &issued).await;
    assert_eq!(status, StatusCode::OK, "{action}");
    assert_eq!(
        action["receipt"]["reasonCode"], "uia_draft_present",
        "{action}"
    );
    // 只有持久拒绝读回后 Round 才 Authorized：本机 clear 一次，二次 NotCalled。
    assert_eq!(w4::clear_local().await, ClearOutcome::ConfirmedEmpty);
    assert_eq!(provider.count(ScriptedCall::Clear), 1);
    assert_eq!(provider.draft(), None);
    assert_eq!(w4::clear_local().await, ClearOutcome::NotCalled);
    assert_eq!(provider.count(ScriptedCall::Clear), 1);
}

/// verify_refusal 反例：错 revision/代际/摘要/票 → 零动作行、零底层写、保稿。
#[cfg(feature = "uia-w4-candidate")]
#[tokio::test]
async fn w4_verify_refusal_rejects_wrong_tuple_without_writes() {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            w4::reset_local_for_test();
            w4::set_test_watermark_check(None);
        }
    }
    let env = CandidateEnvGuard::enabled();
    let dir = tempfile::tempdir().unwrap();
    let (store, path) = file_store(&dir, "w4-verify-refusal-wrong");
    let state = state(&store, vec![session()]);
    let action_store = state.codex_control.router.store().clone();
    let app = crate::remote::server::router(state);
    let (name, value) = pair_via_pin(&app).await;
    let jar = format!("{name}={value}");
    std::fs::write(env.approved_device_path(), &value).unwrap();
    crate::remote::codex_uia_send::set_test_approved_device(Some(value));
    let issued = issue(&app, &jar, THREAD_A).await;
    let text = "W4 验拒发反例正文";
    let digest = sha256_hex(text);
    let generation = "wrong-tuple-generation";
    let (status, _) = bind_w4_purpose(&app, &jar, &issued, text, generation, 2).await;
    assert_eq!(status, StatusCode::OK);
    let (script, provider) = scripted_desktop(THREAD_A, THREAD_A, THREAD_B);
    let expected = script.expected.clone();
    let index_handle = provider.index_handle();
    let lineage = script.watcher.lineage_for(&index_handle.lock().unwrap());
    let _hooks = w4::install_test_w4_hooks(provider.clone(), index_handle, lineage, expected);
    w4::reset_local_for_test();
    let _reset = Reset;
    w4::start_local(action_store).unwrap();
    w4::set_test_watermark_check(Some(Arc::new(|_, _| true)));
    assert_eq!(
        w4::prepare_action_local(&issued.id, text).await,
        PrepareOutcome::Prepared
    );
    let prepared = provider.draft().unwrap();
    let before = provider.calls();
    let host = crate::remote::codex_uia_scope::HOST_ID;
    for meta in [
        // 错代际
        w4_purpose_meta(
            "verify_refusal",
            host,
            THREAD_A,
            "other-generation",
            2,
            &digest,
            None,
        ),
        // 错 revision
        w4_purpose_meta(
            "verify_refusal",
            host,
            THREAD_A,
            generation,
            3,
            &digest,
            None,
        ),
        // 错摘要
        w4_purpose_meta(
            "verify_refusal",
            host,
            THREAD_A,
            generation,
            2,
            &sha256_hex("另一段"),
            None,
        ),
        // 错宿主
        w4_purpose_meta(
            "verify_refusal",
            "other-host",
            THREAD_A,
            generation,
            2,
            &digest,
            None,
        ),
    ] {
        let (status, reply) = w4_purpose_post(&app, &jar, &issued, meta).await;
        assert_eq!(status, StatusCode::CONFLICT, "{reply}");
        assert_eq!(reply["reasonCode"], "w4_purpose_invalid", "{reply}");
    }
    // 错票
    let other = issue(&app, &jar, THREAD_A).await;
    let wrong = IssuedAction {
        id: issued.id.clone(),
        ticket: other.ticket,
        thread: issued.thread.clone(),
    };
    let (status, reply) = w4_purpose_post(
        &app,
        &jar,
        &wrong,
        w4_purpose_meta(
            "verify_refusal",
            host,
            THREAD_A,
            generation,
            2,
            &digest,
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{reply}");
    assert_eq!(w4_action_row_count(&path, &issued.id), 0);
    assert_eq!(provider.calls(), before);
    assert_eq!(provider.draft().as_deref(), Some(prepared.as_str()));
    assert_eq!(w4::clear_local().await, ClearOutcome::NotCalled);
}

/// 未准备：verify_refusal 不得冒充 `uia_draft_present`；只回真实“未触及/处理中”
/// 投影，零写、零动作行、零桌面调用、保稿。
#[cfg(feature = "uia-w4-candidate")]
#[tokio::test]
async fn w4_verify_refusal_without_prepare_does_not_fake_draft_present() {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            w4::reset_local_for_test();
        }
    }
    let env = CandidateEnvGuard::enabled();
    let dir = tempfile::tempdir().unwrap();
    let (store, path) = file_store(&dir, "w4-verify-refusal-unprepared");
    let state = state(&store, vec![session()]);
    let app = crate::remote::server::router(state);
    let (name, value) = pair_via_pin(&app).await;
    let jar = format!("{name}={value}");
    std::fs::write(env.approved_device_path(), &value).unwrap();
    crate::remote::codex_uia_send::set_test_approved_device(Some(value));
    let issued = issue(&app, &jar, THREAD_A).await;
    let text = "W4 未准备验拒发正文";
    let digest = sha256_hex(text);
    let generation = "unprepared-generation";
    let (status, _) = bind_w4_purpose(&app, &jar, &issued, text, generation, 0).await;
    assert_eq!(status, StatusCode::OK);
    w4::reset_local_for_test();
    let _reset = Reset;
    let (status, reply) = w4_purpose_post(
        &app,
        &jar,
        &issued,
        w4_purpose_meta(
            "verify_refusal",
            crate::remote::codex_uia_scope::HOST_ID,
            THREAD_A,
            generation,
            0,
            &digest,
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["reasonCode"], "uia_binding_lost", "{reply}");
    assert_ne!(reply["reasonCode"], "uia_draft_present", "{reply}");
    assert!(reply["receipt"].is_null(), "{reply}");
    // 零写：未准备不得补造动作行/终态。
    assert_eq!(w4_action_row_count(&path, &issued.id), 0);
    assert_eq!(w4_purpose_row_count(&path, &issued.id), 1);
    assert_eq!(w4::clear_local().await, ClearOutcome::NotCalled);
}

/// 旧用途行（新列 NULL）：不得再认领/prepare/走普通路由；既存终态按原票只读回放。
#[cfg(feature = "uia-w4-candidate")]
#[tokio::test]
async fn w4_legacy_purpose_row_is_not_reclaimed_and_terminal_replays_readonly() {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            w4::reset_local_for_test();
            w4::set_test_watermark_check(None);
        }
    }
    let env = CandidateEnvGuard::enabled();
    let dir = tempfile::tempdir().unwrap();
    let (store, path) = file_store(&dir, "w4-legacy-purpose");
    let state = state(&store, vec![session()]);
    let action_store = state.codex_control.router.store().clone();
    let app = crate::remote::server::router(state);
    let (name, value) = pair_via_pin(&app).await;
    let jar = format!("{name}={value}");
    std::fs::write(env.approved_device_path(), &value).unwrap();
    crate::remote::codex_uia_send::set_test_approved_device(Some(value.clone()));
    let issued = issue(&app, &jar, THREAD_A).await;
    let text = "W4 旧行正文";
    let digest = sha256_hex(text);
    let ticket_digest = crate::remote::codex_uia_scope::ticket_digest(&issued.ticket);
    let now = crate::services::codex_control::queue::now_ms();
    // 旧行：ticket_digest 在、新增列 NULL（升级前写入的用途行）。
    Connection::open(&path)
        .unwrap()
        .execute(
            "INSERT INTO codex_uia_w4_purpose \
               (action_id,device_id,thread_id,host_id,payload_digest,ticket_digest,expires_at,purpose,created_at) \
             VALUES (?1,?2,?3,?4,?5,?6,?7,'w4_verify_refusal',?8)",
            rusqlite::params![
                issued.id,
                value,
                THREAD_A,
                crate::remote::codex_uia_scope::HOST_ID,
                digest,
                ticket_digest,
                now + 60_000,
                now
            ],
        )
        .unwrap();
    // 再认领：409，仍是 1 行旧用途、零动作行。
    let (status, reply) = w4_purpose_post(
        &app,
        &jar,
        &issued,
        w4_purpose_meta(
            "bind",
            crate::remote::codex_uia_scope::HOST_ID,
            THREAD_A,
            "legacy-claim",
            0,
            &digest,
            Some(now + 50_000),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{reply}");
    assert_eq!(w4_purpose_row_count(&path, &issued.id), 1);
    // prepare：没有完整绑定 → NotCalled，零 Fill。
    let (script, provider) = scripted_desktop(THREAD_A, THREAD_A, THREAD_B);
    let expected = script.expected.clone();
    let index_handle = provider.index_handle();
    let lineage = script.watcher.lineage_for(&index_handle.lock().unwrap());
    let _hooks = w4::install_test_w4_hooks(provider.clone(), index_handle, lineage, expected);
    w4::reset_local_for_test();
    let _reset = Reset;
    w4::start_local(action_store).unwrap();
    w4::set_test_watermark_check(Some(Arc::new(|_, _| true)));
    assert_eq!(
        w4::prepare_action_local(&issued.id, text).await,
        PrepareOutcome::NotCalled
    );
    assert_eq!(provider.count(ScriptedCall::Fill), 0);
    // 普通 text POST：不升级旧行，零写拒绝。
    let (status, reply) = send(&app, &jar, &issued, text).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["reasonCode"], "uia_binding_lost", "{reply}");
    assert_eq!(w4_action_row_count(&path, &issued.id), 0);
    // 既存终态：插入同身份 rejected 行 + registered 阶段，GET 只读回放且账本零变化。
    let receipt = json!({
        "actionId": issued.id,
        "route": "desktop_uia",
        "delivery": "not_sent",
        "reasonCode": "uia_draft_present",
        "turnId": null,
        "envelopeId": null,
    });
    Connection::open(&path)
        .unwrap()
        .execute(
            "INSERT INTO codex_actions \
               (action_id,device_id,device_name,thread_id,kind,payload_hash,client_message_id,state,route,receipt_json,created_at,updated_at) \
             VALUES (?1,?2,'synthetic',?3,'send',?4,?1,'rejected','desktop_uia',?5,0,0)",
            rusqlite::params![issued.id, value, THREAD_A, digest, receipt.to_string()],
        )
        .unwrap();
    Connection::open(&path)
        .unwrap()
        .execute(
            "INSERT INTO codex_uia_action_phase(action_id,phase) VALUES (?1,'registered')",
            [&issued.id],
        )
        .unwrap();
    let before: (i64, i64, String) = Connection::open(&path)
        .unwrap()
        .query_row(
            "SELECT (SELECT COUNT(*) FROM codex_actions),(SELECT COUNT(*) FROM codex_uia_w4_purpose), \
                    COALESCE((SELECT receipt_json FROM codex_actions WHERE action_id=?1),'')",
            [&issued.id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    let (status, action) = get_action(&app, &jar, &issued).await;
    assert_eq!(status, StatusCode::OK, "{action}");
    assert_eq!(
        action["receipt"]["reasonCode"], "uia_draft_present",
        "{action}"
    );
    let after: (i64, i64, String) = Connection::open(&path)
        .unwrap()
        .query_row(
            "SELECT (SELECT COUNT(*) FROM codex_actions),(SELECT COUNT(*) FROM codex_uia_w4_purpose), \
                    COALESCE((SELECT receipt_json FROM codex_actions WHERE action_id=?1),'')",
            [&issued.id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert_eq!(before, after, "旧行终态回放必须零写");
    assert!(provider.calls().is_empty(), "回放零桌面调用");
}

/// 重启/新写 profile 失效后：原票 POST/GET 仍只读回放既有 NotSent 终态。
#[cfg(feature = "uia-w4-candidate")]
#[tokio::test]
async fn w4_terminal_replay_survives_restart_and_profile_invalidation() {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            w4::reset_local_for_test();
            w4::set_test_watermark_check(None);
            crate::remote::codex_uia_scope::set_synthetic_http_proof(true);
        }
    }
    let env = CandidateEnvGuard::enabled();
    let dir = tempfile::tempdir().unwrap();
    let (store, path) = file_store(&dir, "w4-terminal-replay");
    let state = state(&store, vec![session()]);
    let action_store = state.codex_control.router.store().clone();
    let app = crate::remote::server::router(state);
    let (name, value) = pair_via_pin(&app).await;
    let jar = format!("{name}={value}");
    std::fs::write(env.approved_device_path(), &value).unwrap();
    crate::remote::codex_uia_send::set_test_approved_device(Some(value));
    let issued = issue(&app, &jar, THREAD_A).await;
    let text = "W4 终态回放正文";
    let digest = sha256_hex(text);
    let generation = "replay-generation";
    let (status, _) = bind_w4_purpose(&app, &jar, &issued, text, generation, 0).await;
    assert_eq!(status, StatusCode::OK);
    let (script, provider) = scripted_desktop(THREAD_A, THREAD_A, THREAD_B);
    let expected = script.expected.clone();
    let index_handle = provider.index_handle();
    let lineage = script.watcher.lineage_for(&index_handle.lock().unwrap());
    let _hooks = w4::install_test_w4_hooks(provider.clone(), index_handle, lineage, expected);
    w4::reset_local_for_test();
    let _reset = Reset;
    w4::start_local(action_store).unwrap();
    w4::set_test_watermark_check(Some(Arc::new(|_, _| true)));
    assert_eq!(
        w4::prepare_action_local(&issued.id, text).await,
        PrepareOutcome::Prepared
    );
    let (status, reply) = w4_purpose_post(
        &app,
        &jar,
        &issued,
        w4_purpose_meta(
            "verify_refusal",
            crate::remote::codex_uia_scope::HOST_ID,
            THREAD_A,
            generation,
            0,
            &digest,
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["reasonCode"], "uia_draft_present", "{reply}");
    let receipt = reply["receipt"].clone();
    // 模拟重启：内存 Round/冻结稿全丢；新写 profile 失效（生产证明不可用）。
    w4::reset_local_for_test();
    crate::remote::codex_uia_scope::set_synthetic_http_proof(false);
    let calls_before = provider.calls();
    let ledger_before = w4_action_row_count(&path, &issued.id);
    let (status, replay) = send(&app, &jar, &issued, text).await;
    assert_eq!(status, StatusCode::OK, "{replay}");
    assert_eq!(replay["receipt"], receipt, "{replay}");
    assert_eq!(provider.calls(), calls_before, "终态回放零桌面调用");
    assert_eq!(w4_action_row_count(&path, &issued.id), ledger_before);
    let (status, action) = get_action(&app, &jar, &issued).await;
    assert_eq!(status, StatusCode::OK, "{action}");
    assert_eq!(action["receipt"], receipt, "{action}");
    assert_eq!(w4_action_row_count(&path, &issued.id), ledger_before);
}

async fn assert_send_matrix(target: &str, expected_navigation: usize) {
    let env = CandidateEnvGuard::enabled();
    let dir = tempfile::tempdir().unwrap();
    let (store, path) = file_store(&dir, "chain-matrix");
    let mut b = session();
    b.id = THREAD_B.into();
    let app = crate::remote::server::router(state(&store, vec![session(), b]));
    let (name, value) = pair_via_pin(&app).await;
    let jar = format!("{name}={value}");
    std::fs::write(env.approved_device_path(), &value).unwrap();
    crate::remote::codex_uia_send::set_test_approved_device(Some(value));
    let issued = issue(&app, &jar, target).await;
    let side = if target == THREAD_A {
        THREAD_B
    } else {
        THREAD_A
    };
    let (script, provider) = scripted_desktop(THREAD_A, target, side);
    let index = script.index.index.clone();
    let before = index.lock().unwrap().clone();
    let watcher = script.watcher.clone();
    let target_baseline = watcher.formal_messages(target).len();
    let side_baseline = watcher.formal_messages(side).len();
    let _script = install_test_desktop_script(script);
    let text = "链路验收独有正文";
    let (status, reply) = send(&app, &jar, &issued, text).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["reasonCode"], "desktop_uia_observed", "{reply}");
    for (call, count) in [
        (ScriptedCall::BringForeground, 0),
        (ScriptedCall::Navigate, expected_navigation),
        (ScriptedCall::Fill, 1),
        (ScriptedCall::Submit, 1),
        (ScriptedCall::Invoke, 1),
    ] {
        assert_eq!(
            provider.count(call),
            count,
            "{call:?}: {:?}",
            provider.calls()
        );
    }
    let assistant_text = "E2E assistant reply";
    provider.append_assistant_reply(assistant_text);
    assert_eq!(
        watcher.formal_delta(target, target_baseline).unwrap(),
        vec![
            fingerprint(ContentRole::User, text),
            fingerprint(ContentRole::Assistant, assistant_text)
        ]
    );
    assert!(watcher
        .formal_delta(side, side_baseline)
        .unwrap()
        .is_empty());
    let after = index.lock().unwrap().clone();
    for old in &before.records {
        let new = after
            .records
            .iter()
            .find(|r| r.thread_id == old.thread_id)
            .unwrap();
        let mut expected = old.formal_messages.clone();
        if old.thread_id == target {
            expected.push(fingerprint(ContentRole::User, text));
            expected.push(fingerprint(ContentRole::Assistant, assistant_text));
        }
        assert_eq!(
            new.formal_messages, expected,
            "线程 {} 正式历史",
            old.thread_id
        );
    }
    let (thread, action_state, receipt) = persisted_action(&path, &issued);
    assert_eq!(thread, target);
    assert_eq!(action_state, "accepted", "{receipt}");
    assert!(receipt.contains("desktop_uia_observed"), "{receipt}");
    assert_eq!(
        persisted_phase(&path, &issued.id).as_deref(),
        Some("submit_attempted")
    );
    let (status, action) = get_action(&app, &jar, &issued).await;
    assert_eq!(status, StatusCode::OK, "{action}");
    assert_eq!(action["actionId"], reply["actionId"]);
    assert_eq!(action["reasonCode"], reply["reasonCode"]);
    let calls = provider.calls();
    let (status, replay) = send(&app, &jar, &issued, text).await;
    assert_eq!(status, StatusCode::OK, "{replay}");
    assert_eq!(replay["reasonCode"], reply["reasonCode"]);
    assert_eq!(provider.calls(), calls, "重放不得新增底层调用");
}

async fn assert_navigation_refused(outcome: NavigationOutcome) {
    let env = CandidateEnvGuard::enabled();
    let dir = tempfile::tempdir().unwrap();
    let (store, path) = file_store(&dir, "chain-nav-refusal");
    let mut b = session();
    b.id = THREAD_B.into();
    let state = state(&store, vec![session(), b]);
    let action_store = state.codex_control.router.store().clone();
    let app = crate::remote::server::router(state);
    let (name, value) = pair_via_pin(&app).await;
    let jar = format!("{name}={value}");
    std::fs::write(env.approved_device_path(), &value).unwrap();
    crate::remote::codex_uia_send::set_test_approved_device(Some(value));
    let issued = issue(&app, &jar, THREAD_B).await;
    let (script, provider) = scripted_desktop(THREAD_A, THREAD_B, THREAD_A);
    let approved = script.approved.clone();
    provider.set_navigation_outcome(outcome);
    let _script = install_test_desktop_script(script);
    let (status, reply) = send(&app, &jar, &issued, "导航反例正文").await;
    assert_eq!(status, StatusCode::OK, "{outcome:?}: {reply}");
    for (call, count) in [
        (ScriptedCall::BringForeground, 0),
        (ScriptedCall::Navigate, 1),
        (ScriptedCall::Dispatch, 1),
        (ScriptedCall::Fill, 0),
        (ScriptedCall::Submit, 0),
        (ScriptedCall::Invoke, 0),
    ] {
        assert_eq!(
            provider.count(call),
            count,
            "{outcome:?}, {call:?}, calls={:?}",
            provider.calls()
        );
    }
    assert_eq!(provider.approved(), approved, "不能将新宿主作为批准宿主");
    let (thread, state, receipt) = persisted_action(&path, &issued);
    assert_eq!(thread, THREAD_B);
    assert_eq!(state, "unknown", "{outcome:?}: {receipt}");
    let receipt: Value = serde_json::from_str(&receipt).unwrap();
    assert_eq!(
        receipt["delivery"], "unknown_delivery",
        "{outcome:?}: {receipt}"
    );
    assert!(action_store
        .armed_barriers_for_thread(THREAD_B)
        .unwrap()
        .contains(&issued.id));
    let (status, action) = get_action(&app, &jar, &issued).await;
    assert_eq!(status, StatusCode::OK, "{outcome:?}: {action}");
    assert_eq!(
        action["receipt"]["delivery"], "unknown_delivery",
        "{outcome:?}: {action}"
    );
    assert_eq!(action["actionId"], issued.id);
}

#[tokio::test]
async fn w2_stale_target_frame_stops_before_fill() {
    assert_navigation_refused(NavigationOutcome::Stale).await;
}
#[tokio::test]
async fn w2_equal_sequence_target_frame_stops_before_fill() {
    assert_navigation_refused(NavigationOutcome::EqualSeq).await;
}
#[tokio::test]
async fn w2_wrong_action_target_frame_stops_before_fill() {
    assert_navigation_refused(NavigationOutcome::WrongAction).await;
}
#[tokio::test]
async fn w2_new_host_target_frame_stops_before_fill() {
    assert_navigation_refused(NavigationOutcome::NewHost).await;
}

#[tokio::test]
async fn post_with_unverified_competitor_scope_never_writes() {
    let env = CandidateEnvGuard::enabled();
    let dir = tempfile::tempdir().unwrap();
    let (store, path) = file_store(&dir, "chain-unverified-scope");
    let app = crate::remote::server::router(state(&store, vec![session()]));
    let (name, value) = pair_via_pin(&app).await;
    let jar = format!("{name}={value}");
    std::fs::write(env.approved_device_path(), &value).unwrap();
    crate::remote::codex_uia_send::set_test_approved_device(Some(value));
    let issued = issue(&app, &jar, THREAD_A).await;
    let (script, provider) = scripted_desktop(THREAD_A, THREAD_A, THREAD_B);
    {
        let mut index = script.index.index.lock().unwrap();
        index.records.retain(|record| record.thread_id != THREAD_C);
        index.competitor_scope =
            crate::services::codex_desktop_uia_proof::CompetitorReadScope::ScopedUnverified {
                unopened_count: 1,
            };
    }
    let _script = install_test_desktop_script(script);
    let (status, reply) = send(&app, &jar, &issued, "未核实竞争项").await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["status"], "desktop_uia_not_touched", "{reply}");
    assert_eq!(reply["reasonCode"], "ambiguous_target", "{reply}");
    let snapshot = a_only_ledger_snapshot(&path, &issued.id);
    let (state, _, receipt_json) = snapshot.0.as_ref().expect("拒绝收据必须持久化");
    let receipt: Value = serde_json::from_str(receipt_json).unwrap();
    assert_eq!(state, "rejected");
    assert_eq!(receipt["delivery"], "not_sent");
    assert_eq!(receipt["reasonCode"], "ambiguous_target");
    let conn = Connection::open(&path).unwrap();
    let (outstanding, disposition): (i64, Option<String>) = conn.query_row(
        "SELECT a.compat_outstanding,t.disposition FROM codex_actions a JOIN codex_uia_action_ticket t ON a.action_id=t.action_id WHERE a.action_id=?1",
        [&issued.id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    ).unwrap();
    assert_eq!(outstanding, 0, "终态不得保留活动屏障");
    assert!(disposition.is_some(), "原票不得仍可登记");
    assert_a_only_no_desktop_calls(&provider);
    let (replay_status, replay) = send(&app, &jar, &issued, "未核实竞争项").await;
    assert_eq!(replay_status, StatusCode::OK, "{replay}");
    assert_eq!(replay["status"], "desktop_uia_not_touched", "{replay}");
    assert_eq!(replay["reasonCode"], "ambiguous_target", "{replay}");
    assert_eq!(a_only_ledger_snapshot(&path, &issued.id), snapshot);
    assert_a_only_no_desktop_calls(&provider);
}

#[tokio::test]
async fn post_with_incomplete_formal_lineage_never_writes() {
    let env = CandidateEnvGuard::enabled();
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = file_store(&dir, "chain-missing-lineage");
    let app = crate::remote::server::router(state(&store, vec![session()]));
    let (name, value) = pair_via_pin(&app).await;
    let jar = format!("{name}={value}");
    std::fs::write(env.approved_device_path(), &value).unwrap();
    crate::remote::codex_uia_send::set_test_approved_device(Some(value));
    let issued = issue(&app, &jar, THREAD_A).await;
    let (mut script, provider) = scripted_desktop(THREAD_A, THREAD_A, THREAD_B);
    let watcher = ScriptedWatcher::new(ScriptedHistory {
        users: BTreeMap::new(),
        identities: BTreeMap::new(),
    });
    script.index = Arc::new(ScriptedIndexSource {
        index: script.index.index.clone(),
        watcher: watcher.clone(),
    });
    script.watcher = watcher;
    let _script = install_test_desktop_script(script);
    let (status, reply) = send(&app, &jar, &issued, "缺少正式血缘").await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["reasonCode"], "history_incomplete", "{reply}");
    for call in [
        ScriptedCall::BringForeground,
        ScriptedCall::Fill,
        ScriptedCall::Submit,
        ScriptedCall::Invoke,
    ] {
        assert_eq!(provider.count(call), 0, "{call:?}, reply={reply}");
    }
}

#[tokio::test]
async fn post_with_missing_side_formal_watermark_never_writes() {
    let env = CandidateEnvGuard::enabled();
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = file_store(&dir, "chain-missing-watermark");
    let app = crate::remote::server::router(state(&store, vec![session()]));
    let (name, value) = pair_via_pin(&app).await;
    let jar = format!("{name}={value}");
    std::fs::write(env.approved_device_path(), &value).unwrap();
    crate::remote::codex_uia_send::set_test_approved_device(Some(value));
    let issued = issue(&app, &jar, THREAD_A).await;
    let (mut script, provider) = scripted_desktop(THREAD_A, THREAD_A, THREAD_B);
    let mut missing = history_fixture();
    missing.identities.remove(THREAD_B);
    script.watcher = ScriptedWatcher::new(missing);
    // 索引源与 watcher 必须共享同一份合成历史；只换 watcher 会让索引继续
    // 提供旧血缘，旁路缺失就被掩盖。
    script.index = Arc::new(ScriptedIndexSource {
        index: script.index.index.clone(),
        watcher: script.watcher.clone(),
    });
    let _script = install_test_desktop_script(script);
    let (status, reply) = send(&app, &jar, &issued, "缺少旁路正式水位").await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(
        reply["reasonCode"], "uia_reconciliation_source_unavailable",
        "{reply}"
    );
    for call in [
        ScriptedCall::BringForeground,
        ScriptedCall::Submit,
        ScriptedCall::Invoke,
        ScriptedCall::Fill,
    ] {
        assert_eq!(provider.count(call), 0, "{call:?}, reply={reply}");
    }
}

#[tokio::test]
async fn w1_current_a_sends_a_and_replay_is_read_only() {
    assert_send_matrix(THREAD_A, 0).await;
}

#[tokio::test]
async fn w2_navigates_a_to_b_and_sends_only_b() {
    assert_send_matrix(THREAD_B, 1).await;
}

#[test]
fn a_only_target_policy_rejects_non_primary_thread() {
    use crate::remote::codex_uia_scope::{
        a_only_policy_from_values, scope_from_values, AOnlyPolicy, UiaScopePolicy,
    };
    let scope = scope_from_values(true, Some(&format!("{THREAD_A},{THREAD_B}")));
    assert_eq!(
        a_only_policy_from_values(true, None, &scope),
        AOnlyPolicy::Off
    );
    assert_eq!(
        a_only_policy_from_values(false, Some("1"), &scope),
        AOnlyPolicy::Off
    );
    assert_eq!(
        a_only_policy_from_values(true, Some("1"), &scope),
        AOnlyPolicy::Active {
            target: THREAD_A.to_string()
        }
    );
    for raw in ["", " ", " 1 ", "0", "invalid", "01", "true", "TRUE"] {
        assert_eq!(
            a_only_policy_from_values(true, Some(raw), &scope),
            AOnlyPolicy::Invalid("uia_a_only_value_invalid")
        );
    }
    assert_eq!(
        a_only_policy_from_values(true, Some("1"), &UiaScopePolicy::Absent),
        AOnlyPolicy::Invalid("uia_a_only_scope_invalid")
    );
    assert_eq!(
        a_only_policy_from_values(true, Some("1"), &UiaScopePolicy::Invalid("invalid".into())),
        AOnlyPolicy::Invalid("uia_a_only_scope_invalid")
    );
}

#[tokio::test]
async fn a_only_off_keeps_legacy_navigation() {
    let env = CandidateEnvGuard::enabled();
    let _a_only = AOnlyEnvRestore::off();
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = file_store(&dir, "a-only-off");
    let mut b = session();
    b.id = THREAD_B.into();
    let app = crate::remote::server::router(state(&store, vec![session(), b]));
    let (name, value) = pair_via_pin(&app).await;
    let jar = format!("{name}={value}");
    std::fs::write(env.approved_device_path(), &value).unwrap();
    crate::remote::codex_uia_send::set_test_approved_device(Some(value));
    let issued = issue(&app, &jar, THREAD_B).await;
    let (script, provider) = scripted_desktop(THREAD_A, THREAD_B, THREAD_A);
    let _script = install_test_desktop_script(script);
    let (status, reply) = send(&app, &jar, &issued, "legacy navigation").await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["reasonCode"], "desktop_uia_observed", "{reply}");
    assert_eq!(
        provider.count(ScriptedCall::Navigate),
        1,
        "{:?}",
        provider.calls()
    );
}

#[tokio::test]
async fn a_only_rejects_b_post_before_action_registration() {
    let env = CandidateEnvGuard::enabled();
    let _off = AOnlyEnvRestore::off();
    let dir = tempfile::tempdir().unwrap();
    let (store, path) = file_store(&dir, "a-only-reject-b");
    let mut b = session();
    b.id = THREAD_B.into();
    let app = crate::remote::server::router(state(&store, vec![session(), b]));
    let (name, value) = pair_via_pin(&app).await;
    let jar = format!("{name}={value}");
    std::fs::write(env.approved_device_path(), &value).unwrap();
    crate::remote::codex_uia_send::set_test_approved_device(Some(value));
    let issued = issue(&app, &jar, THREAD_B).await;
    let (script, provider) = scripted_desktop(THREAD_A, THREAD_B, THREAD_A);
    let _script = install_test_desktop_script(script);
    let _a_only = AOnlyEnvRestore::active();
    assert_eq!(
        crate::remote::codex_uia_scope::a_only_target_refusal(THREAD_A),
        None
    );
    assert_eq!(
        crate::remote::codex_uia_scope::a_only_target_refusal(THREAD_B),
        Some("uia_a_only_target_not_current")
    );
    let snapshot = || {
        let conn = Connection::open(&path).unwrap();
        let actions: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM codex_actions WHERE action_id=?1",
                [&issued.id],
                |row| row.get(0),
            )
            .unwrap();
        let tickets: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM codex_uia_action_ticket WHERE action_id=?1",
                [&issued.id],
                |row| row.get(0),
            )
            .unwrap();
        let phase = persisted_phase(&path, &issued.id);
        (actions, tickets, phase)
    };
    let before = snapshot();
    assert_eq!(before.1, 1, "send-info 必须签发票据: {before:?}");
    assert_eq!(
        before.0, 0,
        "票据在独立表中，签票不得登记 UIA 动作: {before:?}"
    );
    assert_eq!(before.2, None, "签票不得产生 UIA 阶段: {before:?}");
    let (_, reply) = send(&app, &jar, &issued, "B must not be sent").await;
    assert_eq!(
        reply["reasonCode"], "uia_a_only_target_not_current",
        "{reply}"
    );
    let after = snapshot();
    assert_eq!(after, before, "B POST 不得登记动作或推进 UIA 阶段");
    for call in [
        ScriptedCall::BringForeground,
        ScriptedCall::Navigate,
        ScriptedCall::Fill,
        ScriptedCall::Clear,
        ScriptedCall::Submit,
        ScriptedCall::Invoke,
    ] {
        assert_eq!(provider.count(call), 0, "{call:?}: {:?}", provider.calls());
    }
}

struct AOnlyEnvRestore(Option<std::ffi::OsString>);
impl AOnlyEnvRestore {
    fn off() -> Self {
        let old = std::env::var_os("TUVIS_CODEX_UIA_A_ONLY");
        std::env::remove_var("TUVIS_CODEX_UIA_A_ONLY");
        Self(old)
    }

    fn active() -> Self {
        let old = std::env::var_os("TUVIS_CODEX_UIA_A_ONLY");
        std::env::set_var("TUVIS_CODEX_UIA_A_ONLY", "1");
        Self(old)
    }
}
impl Drop for AOnlyEnvRestore {
    fn drop(&mut self) {
        match &self.0 {
            Some(value) => std::env::set_var("TUVIS_CODEX_UIA_A_ONLY", value),
            None => std::env::remove_var("TUVIS_CODEX_UIA_A_ONLY"),
        }
    }
}

async fn a_only_chain_case(initial: &str, needs_foreground: bool, reason: &str, writes: usize) {
    let env = CandidateEnvGuard::enabled();
    let _a_only = AOnlyEnvRestore::active();
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = file_store(&dir, "a-only-chain");
    let app = crate::remote::server::router(state(&store, vec![session()]));
    let (name, value) = pair_via_pin(&app).await;
    let jar = format!("{name}={value}");
    std::fs::write(env.approved_device_path(), &value).unwrap();
    crate::remote::codex_uia_send::set_test_approved_device(Some(value));
    let issued = issue(&app, &jar, THREAD_A).await;
    let (script, provider) = scripted_desktop(initial, THREAD_A, THREAD_B);
    provider.set_needs_foreground(needs_foreground);
    let _script = install_test_desktop_script(script);
    let (status, reply) = send(&app, &jar, &issued, "A-only synthetic message").await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["reasonCode"], reason, "{reply}");
    for (call, expected) in [
        (ScriptedCall::BringForeground, 0),
        (ScriptedCall::Navigate, 0),
        (ScriptedCall::Fill, writes),
        (ScriptedCall::Submit, writes),
        (ScriptedCall::Invoke, writes),
    ] {
        assert_eq!(
            provider.count(call),
            expected,
            "{call:?}: {:?}, {reply}",
            provider.calls()
        );
    }
}

#[test]
fn a_only_needs_foreground_report_records_zero_attempts() {
    use crate::remote::codex_uia_send::{
        run_uia_with_desktop_deps_policy, SqliteUiaJournal, UiaDesktopDeps, UiaWritePolicy,
    };
    let env = CandidateEnvGuard::enabled();
    let _a_only = AOnlyEnvRestore::active();
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = file_store(&dir, "a-only-report");
    pair(&store);
    std::fs::write(env.approved_device_path(), DEVICE).unwrap();
    crate::remote::codex_uia_send::set_test_approved_device(Some(DEVICE.into()));
    let action_store = state(&store, vec![session()])
        .codex_control
        .router
        .store()
        .clone();
    let mut journal = SqliteUiaJournal::new(
        action_store,
        DEVICE.into(),
        "synthetic".into(),
        THREAD_A.into(),
        None,
    );
    let (script, provider) = scripted_desktop(THREAD_A, THREAD_A, THREAD_B);
    provider.set_needs_foreground(true);
    let report = run_uia_with_desktop_deps_policy(
        UiaDesktopDeps {
            provider: script.provider.as_ref(),
            index: script.index.as_ref(),
            watcher: script.watcher.as_ref(),
            approved: script.approved.clone(),
            expected: script.expected.clone(),
            deep_link: script.deep_link.clone(),
            external_idle: script.external_idle,
            side_line: script.side_line_thread.clone(),
            write_policy: UiaWritePolicy::CurrentThreadOnly,
        },
        &mut journal,
        "a-only-foreground-report",
        "synthetic message",
        UiaWritePolicy::CurrentThreadOnly,
    );
    assert_eq!(
        report.refusal.map(|r| r.code()),
        Some("uia_desktop_not_foreground")
    );
    assert_eq!(report.foreground_attempts, 0);
    assert_eq!(provider.count(ScriptedCall::BringForeground), 0);
    assert_eq!(provider.count(ScriptedCall::Navigate), 0);
    assert_eq!(provider.count(ScriptedCall::Fill), 0);
    assert_eq!(provider.count(ScriptedCall::Invoke), 0);
}

#[tokio::test]
async fn a_only_refuses_foreground_when_not_already_foreground() {
    a_only_chain_case(THREAD_A, true, "uia_desktop_not_foreground", 0).await;
}

#[tokio::test]
async fn a_only_refuses_navigation_when_current_view_not_target() {
    a_only_chain_case(THREAD_B, false, "uia_desktop_not_on_target", 0).await;
}

#[tokio::test]
async fn a_only_positive_zero_foreground_zero_navigation_single_fill_single_invoke() {
    a_only_chain_case(THREAD_A, false, "desktop_uia_observed", 1).await;
}

// 比较实际持久字段，而非仅比较行数，防止票据过期封印和阶段推进漏检。
fn a_only_ledger_snapshot(
    path: &Path,
    id: &str,
) -> (
    Option<(String, String, String)>,
    Option<Option<String>>,
    Option<String>,
) {
    let conn = Connection::open(path).unwrap();
    let action = conn.query_row("SELECT state,payload_hash,COALESCE(receipt_json,'') FROM codex_actions WHERE action_id=?1", [id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).ok();
    let disposition = conn
        .query_row(
            "SELECT disposition FROM codex_uia_action_ticket WHERE action_id=?1",
            [id],
            |r| r.get(0),
        )
        .ok();
    (action, disposition, persisted_phase(path, id))
}

fn assert_a_only_no_desktop_calls(provider: &ScriptedUiaProvider) {
    for call in [
        ScriptedCall::BringForeground,
        ScriptedCall::Navigate,
        ScriptedCall::Fill,
        ScriptedCall::Clear,
        ScriptedCall::Submit,
        ScriptedCall::Invoke,
    ] {
        assert_eq!(provider.count(call), 0, "{call:?}: {:?}", provider.calls());
    }
}

#[tokio::test]
async fn a_only_send_info_b_refuses_before_ticket_issuance() {
    let env = CandidateEnvGuard::enabled();
    let _only = AOnlyEnvRestore::active();
    let dir = tempfile::tempdir().unwrap();
    let (store, path) = file_store(&dir, "a-only-info-b");
    let mut b = session();
    b.id = THREAD_B.into();
    let app = crate::remote::server::router(state(&store, vec![session(), b]));
    let (name, value) = pair_via_pin(&app).await;
    let jar = format!("{name}={value}");
    std::fs::write(env.approved_device_path(), &value).unwrap();
    let (script, provider) = scripted_desktop(THREAD_A, THREAD_B, THREAD_A);
    let _script = install_test_desktop_script(script);
    let conn = Connection::open(&path).unwrap();
    let count = |table: &str| -> i64 {
        conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
            .unwrap()
    };
    let before = (
        count("codex_actions"),
        count("codex_uia_action_ticket"),
        count("codex_uia_action_phase"),
    );
    let (status, info) = request(
        &app,
        "GET",
        &format!("/m/api/v1/session-send-info?session_id={THREAD_B}"),
        Some(&jar),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{info}");
    assert_eq!(info["injectable"], false, "{info}");
    assert_eq!(
        info["reasonCode"], "uia_a_only_target_not_current",
        "{info}"
    );
    assert_eq!(
        before,
        (
            count("codex_actions"),
            count("codex_uia_action_ticket"),
            count("codex_uia_action_phase")
        )
    );
    assert_a_only_no_desktop_calls(&provider);
}

async fn a_only_b_ledger_case(mode: &str) {
    let env = CandidateEnvGuard::enabled();
    let _off = AOnlyEnvRestore::off();
    let dir = tempfile::tempdir().unwrap();
    let (store, path) = file_store(&dir, "a-only-ledger-b");
    let mut b = session();
    b.id = THREAD_B.into();
    let app = crate::remote::server::router(state(&store, vec![session(), b]));
    let (name, value) = pair_via_pin(&app).await;
    let jar = format!("{name}={value}");
    std::fs::write(env.approved_device_path(), &value).unwrap();
    crate::remote::codex_uia_send::set_test_approved_device(Some(value));
    let issued = issue(&app, &jar, THREAD_B).await;
    let (script, provider) = scripted_desktop(THREAD_A, THREAD_B, THREAD_A);
    let _script = install_test_desktop_script(script);
    let conn = Connection::open(&path).unwrap();
    if mode == "expired" {
        conn.execute(
            "UPDATE codex_uia_action_ticket SET expires_at=0 WHERE action_id=?1",
            [&issued.id],
        )
        .unwrap();
    }
    if mode == "existing" {
        conn.execute("INSERT INTO codex_actions (action_id,device_id,device_name,thread_id,kind,payload_hash,client_message_id,state,route,created_at,updated_at) SELECT action_id,device_id,'synthetic',thread_id,'send','synthetic-hash',action_id,'reserved','desktop_uia',0,0 FROM codex_uia_action_ticket WHERE action_id=?1", [&issued.id]).unwrap();
    }
    let missing_app = if mode == "missing" {
        Some(crate::remote::server::router(state(
            &store,
            vec![session()],
        )))
    } else {
        None
    };
    let _only = AOnlyEnvRestore::active();
    let before = a_only_ledger_snapshot(&path, &issued.id);
    assert!(before.1.is_some());
    if mode != "existing" {
        assert!(before.0.is_none());
    }
    let (status, reply) = if mode == "get" || mode == "existing" {
        get_action(&app, &jar, &issued).await
    } else {
        send(
            missing_app.as_ref().unwrap_or(&app),
            &jar,
            &issued,
            "B must remain untouched",
        )
        .await
    };
    if mode == "expired" {
        assert_eq!(
            reply["reasonCode"], "uia_a_only_target_not_current",
            "{reply}"
        );
    }
    if mode == "get" {
        assert_eq!(status, StatusCode::NOT_FOUND, "{reply}");
        assert_eq!(reply, serde_json::json!({"error": "no_action"}));
    }
    assert_eq!(
        a_only_ledger_snapshot(&path, &issued.id),
        before,
        "mode={mode}, reply={reply}"
    );
    assert_a_only_no_desktop_calls(&provider);
}

#[cfg(feature = "uia-w4-candidate")]
#[tokio::test]
async fn a_only_b_w4_original_ticket_projects_without_ledger_writes() {
    let env = CandidateEnvGuard::enabled();
    let _off = AOnlyEnvRestore::off();
    let dir = tempfile::tempdir().unwrap();
    let (store, path) = file_store(&dir, "a-only-w4-b");
    let mut b = session();
    b.id = THREAD_B.into();
    let app = crate::remote::server::router(state(&store, vec![session(), b]));
    let (name, device) = pair_via_pin(&app).await;
    let jar = format!("{name}={device}");
    std::fs::write(env.approved_device_path(), &device).unwrap();
    crate::remote::codex_uia_send::set_test_approved_device(Some(device.clone()));
    let issued = issue(&app, &jar, THREAD_B).await;
    let text = "W4 original text";
    let conn = Connection::open(&path).unwrap();
    let now = crate::services::codex_control::queue::now_ms();
    conn.execute("INSERT INTO codex_uia_w4_purpose (action_id,device_id,thread_id,host_id,payload_digest,ticket_digest,expires_at,purpose,created_at) VALUES (?1,?2,?3,?4,?5,?6,?7,'w4_verify_refusal',?8)", rusqlite::params![issued.id, device, THREAD_B, crate::remote::codex_uia_scope::HOST_ID, sha256_hex(text), crate::remote::codex_uia_scope::ticket_digest(&issued.ticket), now + 60000, now]).unwrap();
    conn.execute("INSERT INTO codex_actions (action_id,device_id,device_name,thread_id,kind,payload_hash,client_message_id,state,route,created_at,updated_at) SELECT action_id,device_id,'synthetic',thread_id,'send',payload_digest,action_id,'reserved','desktop_uia',created_at,created_at FROM codex_uia_w4_purpose WHERE action_id=?1", [&issued.id]).unwrap();
    let (script, provider) = scripted_desktop(THREAD_A, THREAD_B, THREAD_A);
    let _script = install_test_desktop_script(script);
    let _only = AOnlyEnvRestore::active();
    let before = a_only_ledger_snapshot(&path, &issued.id);
    let (status, actual) = get_action(&app, &jar, &issued).await;
    assert_eq!(status, StatusCode::OK, "{actual}");
    assert_w4_reserved_projection(&actual);
    assert_eq!(a_only_ledger_snapshot(&path, &issued.id), before);
    for suffix in [
        String::new(),
        "&action_ticket=".into(),
        "&action_ticket=wrong".into(),
    ] {
        let uri = format!(
            "/m/api/v1/codex/action?action_id={}&uia_thread_id={}{}",
            issued.id, issued.thread, suffix
        );
        let (status, reply) = request(&app, "GET", &uri, Some(&jar), None).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{reply}");
        assert_eq!(reply["error"], "no_action", "{reply}");
        assert!(reply.get("receipt").is_none(), "{reply}");
        assert_eq!(a_only_ledger_snapshot(&path, &issued.id), before);
    }
    conn.execute(
        "UPDATE codex_actions SET payload_hash='different' WHERE action_id=?1",
        [&issued.id],
    )
    .unwrap();
    let mismatch = a_only_ledger_snapshot(&path, &issued.id);
    let (status, reply) = get_action(&app, &jar, &issued).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{reply}");
    assert_eq!(reply["error"], "no_action", "{reply}");
    assert!(reply.get("receipt").is_none(), "{reply}");
    assert_eq!(a_only_ledger_snapshot(&path, &issued.id), mismatch);
    conn.execute(
        "UPDATE codex_actions SET payload_hash=?1 WHERE action_id=?2",
        rusqlite::params![sha256_hex(text), issued.id],
    )
    .unwrap();
    assert_eq!(a_only_ledger_snapshot(&path, &issued.id), before);
    let bad = IssuedAction {
        id: issued.id.clone(),
        ticket: "wrong".into(),
        thread: issued.thread.clone(),
    };
    let (_, reply) = send(&app, &jar, &bad, text).await;
    assert_eq!(reply["status"], "desktop_uia_not_touched", "{reply}");
    assert_eq!(
        reply["reasonCode"], "uia_a_only_target_not_current",
        "{reply}"
    );
    assert_eq!(a_only_ledger_snapshot(&path, &issued.id), before);
    assert_a_only_no_desktop_calls(&provider);
    let (status, reply) = send(&app, &jar, &issued, text).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_w4_reserved_projection(&reply);
    assert_eq!(a_only_ledger_snapshot(&path, &issued.id), before);
    assert_a_only_no_desktop_calls(&provider);
}

#[tokio::test]
async fn a_only_expired_b_ticket_post_does_not_seal_or_register() {
    a_only_b_ledger_case("expired").await;
}
#[tokio::test]
async fn a_only_missing_b_session_post_does_not_register() {
    a_only_b_ledger_case("missing").await;
}
#[tokio::test]
async fn a_only_b_get_without_action_does_not_create_tombstone() {
    a_only_b_ledger_case("get").await;
}
#[tokio::test]
async fn a_only_b_get_existing_action_is_read_only() {
    a_only_b_ledger_case("existing").await;
}

#[cfg(feature = "uia-w4-candidate")]
fn assert_w4_reserved_projection(reply: &Value) {
    assert_eq!(reply["status"], "desktop_uia_in_progress", "{reply}");
    assert_eq!(reply["state"], "reserved", "{reply}");
    assert!(reply["reasonCode"].is_null(), "{reply}");
    assert!(reply["receipt"].is_null(), "{reply}");
    assert_eq!(reply["draftMayBeKept"], true, "{reply}");
    assert_eq!(reply["needsDesktopConfirmation"], false, "{reply}");
}

#[cfg(feature = "uia-w4-candidate")]
async fn a_only_w4_replay_case(case: &str) {
    let env = CandidateEnvGuard::enabled();
    let _off = AOnlyEnvRestore::off();
    let dir = tempfile::tempdir().unwrap();
    let (store, path) = file_store(&dir, "a-only-w4-replay");
    let mut b = session();
    b.id = THREAD_B.into();
    let app = crate::remote::server::router(state(&store, vec![session(), b]));
    let (name, device) = pair_via_pin(&app).await;
    let jar = format!("{name}={device}");
    std::fs::write(env.approved_device_path(), &device).unwrap();
    crate::remote::codex_uia_send::set_test_approved_device(Some(device.clone()));
    let issued = issue(&app, &jar, THREAD_B).await;
    let text = "W4 original text";
    let conn = Connection::open(&path).unwrap();
    let now = crate::services::codex_control::queue::now_ms();
    conn.execute("INSERT INTO codex_uia_w4_purpose (action_id,device_id,thread_id,host_id,payload_digest,ticket_digest,expires_at,purpose,created_at) VALUES (?1,?2,?3,?4,?5,?6,?7,'w4_verify_refusal',?8)", rusqlite::params![issued.id, device, THREAD_B, crate::remote::codex_uia_scope::HOST_ID, sha256_hex(text), crate::remote::codex_uia_scope::ticket_digest(&issued.ticket), now + 60000, now]).unwrap();
    let state = if case == "terminal" {
        "accepted"
    } else {
        "reserved"
    };
    conn.execute("INSERT INTO codex_actions (action_id,device_id,device_name,thread_id,kind,payload_hash,client_message_id,state,route,created_at,updated_at) SELECT action_id,device_id,'synthetic',thread_id,'send',payload_digest,action_id,?2,'desktop_uia',created_at,created_at FROM codex_uia_w4_purpose WHERE action_id=?1", rusqlite::params![issued.id, state]).unwrap();
    let (script, provider) = scripted_desktop(THREAD_A, THREAD_B, THREAD_A);
    let _script = install_test_desktop_script(script);
    let _only = AOnlyEnvRestore::active();
    let before = a_only_ledger_snapshot(&path, &issued.id);
    assert_eq!(before.1, Some(None));
    if case == "terminal" {
        for (status, reply) in [
            get_action(&app, &jar, &issued).await,
            send(&app, &jar, &issued, text).await,
        ] {
            assert_eq!(status, StatusCode::OK, "{reply}");
            assert_eq!(reply["status"], "desktop_uia_maybe_submitted", "{reply}");
            assert_eq!(reply["receipt"]["delivery"], "unknown_delivery", "{reply}");
            assert_eq!(reply["reasonCode"], "receipt_missing", "{reply}");
            assert_eq!(reply["actionId"], issued.id, "{reply}");
            assert_eq!(a_only_ledger_snapshot(&path, &issued.id), before);
        }
    } else {
        let mut body = json!({"sessionId": THREAD_B, "text": text, "actionId": issued.id, "codexRoute": "desktop_uia"});
        if case == "empty" {
            body["actionTicket"] = json!("");
        }
        let (_, reply) = request(
            &app,
            "POST",
            "/m/api/v1/session-send",
            Some(&jar),
            Some(body),
        )
        .await;
        assert_eq!(reply["status"], "desktop_uia_not_touched", "{reply}");
        assert_eq!(
            reply["reasonCode"], "uia_a_only_target_not_current",
            "{reply}"
        );
        assert_eq!(a_only_ledger_snapshot(&path, &issued.id), before);
    }
    assert_a_only_no_desktop_calls(&provider);
}

#[cfg(feature = "uia-w4-candidate")]
#[tokio::test]
async fn a_only_w4_terminal_original_ticket_replays_without_ledger_writes() {
    a_only_w4_replay_case("terminal").await;
}

#[cfg(feature = "uia-w4-candidate")]
#[tokio::test]
async fn a_only_w4_missing_ticket_post_does_not_write() {
    a_only_w4_replay_case("missing").await;
}

#[cfg(feature = "uia-w4-candidate")]
#[tokio::test]
async fn a_only_w4_empty_ticket_post_does_not_write() {
    a_only_w4_replay_case("empty").await;
}
