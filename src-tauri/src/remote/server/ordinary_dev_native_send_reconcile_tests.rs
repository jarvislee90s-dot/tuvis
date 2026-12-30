//! 普通 Windows dev 原生投递「对账与过期票」审查缺陷行为级 RED（2026-12-13 任务三）。
//!
//! 覆盖三组已确认缺陷（只写测试、不改生产代码）：
//! * A 对账在 DB 锁内同步等 reader 子进程（`store.with` 闭包内做绑定/忙闲/追加证据）；
//! * B `NoEvidence` 忙闲仍可结案并清屏障（必须 `Idle` 才允许 `ObservedInThread -> RepliedCompleted`）；
//! * C 普通模式过期票：POST 不封印、不返回完整 not_sent 投影；对账 GET 的 approved
//!   闭包恒用 M1 隔离批准文件，普通模式必 403。
//!
//! 夹具说明：本模块按 `server.rs` 同级注册（仿 `ordinary_dev_native_send_evidence_tests`），
//! 与旧夹具模块同级而非其子模块，故旧文件中的私有夹具项不可达。本文件内的
//! `Env`/`Fixture`/`BoundFixtureReader` 与 `ordinary_dev_native_send_tests.rs`
//! 的注入模式夹具逐字同形复制（旧文件一字未改），HTTP 与对账路径仍走真实
//! router + 真实临时账本 + 替身 reader/executor。纪律：不启动真实进程、
//! 不读真实用户目录、只用临时根与替身边界。

#![cfg(all(windows, debug_assertions))]
#![allow(dead_code)]

use super::*;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{header, Request, StatusCode};
use axum::Router;
use http_body_util::BodyExt;
use rusqlite::Connection;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use tower::ServiceExt;

use crate::remote::codex_native_queue as nq;
use crate::remote::codex_native_queue_delivery as delivery;
use crate::remote::codex_native_queue_identity as identity;
use crate::remote::pairing::DeviceStore;

const PINNED_CLI_SHA256: &str = "c1ef067ded4f73a84d01bef762949b2003e0d69a12d08397b362b343c199d20a";
const THREAD_A: &str = "01a17628-1111-7def-8123-000000000001";
const THREAD_B: &str = "01a17628-1111-7def-8123-000000000002";

fn session() -> crate::session::Session {
    crate::session::Session {
        id: THREAD_A.into(),
        agent_type: crate::session::AgentType::Codex,
        project_name: "普通 dev 整链".into(),
        project_path: r"C:\tmp\tuvis-ordinary-dev".into(),
        title: None,
        git_branch: None,
        github_url: None,
        status: crate::session::SessionStatus::Idle,
        last_message: None,
        last_message_role: None,
        last_message_subagent_report: false,
        flap_from_subagent_activity: false,
        last_activity_at: "2026-12-10T00:00:00Z".into(),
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

/// 与生产 `RemoteState` 同形；仅替换 store/hub/会话源，其余为空桩（零真实 IO）。
fn state(
    store: &DeviceStore,
    sessions: Vec<crate::session::Session>,
) -> Arc<crate::remote::server::RemoteState> {
    let hub = crate::remote::codex_ipc::CodexControlHub::disabled_with_store(store.clone());
    Arc::new(crate::remote::server::RemoteState {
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
        create_hub: Arc::new(crate::remote::server::CreateTaskHub::stub()),
        archive_source: Box::new(Vec::new),
        archive_delete: Arc::new(|_: Option<&crate::database::ArchiveDeleteTarget>| 0usize),
        confirm_probe: Arc::new(|_, _, _| true),
        dialog_probe: Arc::new(|_, _| None),
        screen_probe: Arc::new(|_, _| None),
        host_source: Box::new(|| serde_json::json!({"host": {"hostId": "test-host-stable"}})),
        message_source: Box::new(|_, _, _| Err("测试桩：不读内容".to_string())),
        path_source: Box::new(|_, _, _| (Vec::new(), false)),
        watcher_tx: tokio::sync::broadcast::channel(64).0,
        board_hidden_ids: Box::new(Vec::new),
        board_hidden_hide: Arc::new(|_| 0usize),
        board_hidden_unhide: Arc::new(|_| 0usize),
        unread_mark_read: Arc::new(|_, _, _| ()),
        session_close: Arc::new(|_| Ok(())),
        sse_registry: Arc::new(crate::remote::server::SseRegistry::default()),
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

/// 测试宿主事实（与既有 NQ 夹具同形；只注入线程本地槽，不建立 M1 运行态）。
fn facts() -> nq::NativeQueueHostFacts {
    nq::NativeQueueHostFacts {
        host_unique: true,
        package_full_name: Some("OpenAI.Codex_26.1201.5006.0_x64__2p2nqsd0c76g0".into()),
        package_family_name: Some("OpenAI.Codex_2p2nqsd0c76g0".into()),
        install_root: Some("C:/synthetic/package".into()),
        host_exe: Some("C:/synthetic/package/app/ChatGPT.exe".into()),
        host_pid: Some(123),
        host_create_time: Some("42".into()),
        cli_path: Some("C:/synthetic/package/app/resources/codex.exe".into()),
        cli_sha256: Some(PINNED_CLI_SHA256.to_owned()),
        cli_version: Some("0.174.0-alpha.17".into()),
        queue_help_ok: true,
        thread_idle: Some(false),
        formal_snapshot_complete: true,
        ipc_verified: false,
    }
}

/// 进程级环境/测试缝隔离（与既有 NQ 夹具同一把锁，串行化环境变量与计数）。
struct Env {
    _lock: std::sync::MutexGuard<'static, ()>,
    root: tempfile::TempDir,
    old: Vec<(&'static str, Option<std::ffi::OsString>)>,
}

impl Env {
    fn new() -> Self {
        let lock = crate::remote::codex_native_queue::CANDIDATE_ENV_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join(".tuvis")).unwrap();
        let keys = [
            "TUVIS_HOME",
            nq::ENV_SEND,
            nq::ENV_THREAD,
            "TUVIS_CODEX_UIA_SEND",
            "TUVIS_CODEX_UIA_THREADS",
            "TUVIS_CODEX_UIA_A_ONLY",
            "TUVIS_WINDOWS_UIA_CANDIDATE_PORT",
            "CODEX_HOME",
            "PATH",
        ];
        let old = keys.iter().map(|k| (*k, std::env::var_os(k))).collect();
        std::env::set_var("TUVIS_HOME", root.path());
        std::env::set_var(nq::ENV_SEND, "1");
        std::env::set_var(nq::ENV_THREAD, THREAD_A);
        std::env::remove_var("TUVIS_CODEX_UIA_SEND");
        std::env::remove_var("TUVIS_CODEX_UIA_THREADS");
        std::env::remove_var("TUVIS_CODEX_UIA_A_ONLY");
        std::env::remove_var("TUVIS_WINDOWS_UIA_CANDIDATE_PORT");
        std::env::remove_var("CODEX_HOME");
        std::env::set_var("PATH", "");
        // 关键：M1 运行态必须缺席（本整链只走普通策略）。
        identity::install_test_native_queue_runtime(None);
        // 忙闲三态是进程级槽：每个用例开始都复位，避免上一个用例的 `Busy`
        // 泄漏导致后续 GET 全被判线程忙（2026-12-11 实测）。
        identity::reset_ordinary_fixture_busy();
        set_refuse_watermark(false);
        set_refuse_read_messages(false);
        // 复位证据/观测注入槽（同属进程级共享状态）。
        crate::remote::ordinary_dev_native_send::evidence::install_test_evidence(None);
        crate::remote::ordinary_dev_native_send::probe::install_test_observation(None);
        identity::install_test_reader_expected(None);
        delivery::reset_delivery_test_state();
        nq::reset_test_state();
        nq::install_test_host_facts(Some(facts()));
        // tokio worker 线程不可见线程本地槽：普通整链同时装进程级共享槽。
        nq::install_test_host_facts_shared(Some(facts()));
        Self {
            _lock: lock,
            root,
            old,
        }
    }

    /// 在隔离根内建立可验证的 App 原线程身份（`state_5` + 正式 rollout）。
    ///
    /// 与 M1 夹具的差别：**不**建立 `NativeQueueRuntime` 运行态——普通策略必须
    /// 自己从认可根完成 Resolve/绑定证明。
    fn app_thread_fixture(&self) -> PathBuf {
        let codex_home = self.root.path().join(".codex");
        let dir = codex_home.join("sessions/2026/12/10");
        std::fs::create_dir_all(&dir).unwrap();
        let rollout = dir.join(format!("rollout-2026-12-10-{THREAD_A}.jsonl"));
        let records = [
            json!({"ordinal":0,"type":"session_meta","payload":{"id":THREAD_A,"cwd":"C:/synthetic","originator":"Codex Desktop"}}),
            json!({"ordinal":1,"type":"event_msg","payload":{"type":"item_completed","thread_id":THREAD_A,"turn_id":"turn-a","item":{"id":"u1","type":"userMessage"}}}),
            json!({"ordinal":2,"type":"event_msg","payload":{"type":"item_completed","thread_id":THREAD_A,"turn_id":"turn-a","item":{"id":"a1","type":"agentMessage"}}}),
        ];
        let data = records.iter().map(|v| format!("{v}\n")).collect::<String>();
        std::fs::write(&rollout, data).unwrap();
        let db = Connection::open(codex_home.join("state_5.sqlite")).unwrap();
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS threads(id TEXT PRIMARY KEY, source TEXT, archived INTEGER, rollout_path TEXT NOT NULL); DELETE FROM threads;",
        )
        .unwrap();
        db.execute(
            "INSERT INTO threads VALUES(?1,'app',0,?2)",
            rusqlite::params![THREAD_A, rollout.to_string_lossy()],
        )
        .unwrap();
        drop(db);
        // P0-6：正式正文（`ReadMessagesA`）从 history 库读回，必须有该库与两条哨兵。
        let history = Connection::open(codex_home.join("thread_history_1.sqlite")).unwrap();
        history
            .execute_batch(
                "CREATE TABLE IF NOT EXISTS thread_turns(thread_id TEXT, turn_id TEXT, rollout_ordinal INTEGER, status TEXT);                 CREATE TABLE IF NOT EXISTS thread_items(thread_id TEXT, turn_id TEXT, item_id TEXT, rollout_ordinal INTEGER, created_at_ms INTEGER, item_json TEXT, item_type TEXT);                 DELETE FROM thread_turns; DELETE FROM thread_items;",
            )
            .unwrap();
        history
            .execute(
                "INSERT INTO thread_turns VALUES(?1,'turn-a',1,'completed')",
                rusqlite::params![THREAD_A],
            )
            .unwrap();
        history
            .execute(
                "INSERT INTO thread_items VALUES(?1,'turn-a','u1',1,0,?2,'userMessage')",
                rusqlite::params![
                    THREAD_A,
                    json!({"content":[{"type":"text","text":"ORDINARY_READ_SENTINEL"}]})
                        .to_string()
                ],
            )
            .unwrap();
        history
            .execute(
                "INSERT INTO thread_items VALUES(?1,'turn-a','a1',2,0,?2,'agentMessage')",
                rusqlite::params![THREAD_A, json!({"text":"ORDINARY_READ_REPLY"}).to_string()],
            )
            .unwrap();
        drop(history);
        rollout
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        nq::reset_test_state();
        delivery::reset_delivery_test_state();
        identity::install_test_native_queue_runtime(None);
        identity::install_test_reader_expected(None);
        crate::remote::codex_native_queue_reader::reader_client::install_test_reader_client(None);
        crate::remote::codex_ipc::install_test_native_queue_ipc_key(None);
        // 复位进程级读拒绝开关：即使用例在置 true 后 panic，也不污染下一个用例。
        set_refuse_read_messages(false);
        for (k, v) in &self.old {
            match v {
                Some(v) => std::env::set_var(k, v),
                None => std::env::remove_var(k),
            }
        }
    }
}

/// 唯一替身执行边界：只替换最底层 `exec_queue`，计数并校验目标/正文/预算。
struct ScriptedExecutor {
    calls: Arc<AtomicUsize>,
}

impl nq::NativeQueueCliExecutor for ScriptedExecutor {
    fn exec_queue(
        &self,
        _: &std::path::Path,
        thread: &str,
        text: &str,
        timeout: u64,
    ) -> nq::NativeQueueCliOutcome {
        self.calls.fetch_add(1, Ordering::SeqCst);
        nq::record_cli_exec();
        assert_eq!(thread, THREAD_A, "替身执行边界必须收到已证明的原线程");
        assert_eq!(
            text, "synthetic ordinary dev",
            "替身执行边界必须收到合成正文"
        );
        assert_eq!(timeout, 10_000, "执行预算沿用既有 10s");
        nq::NativeQueueCliOutcome::Exited {
            code: 0,
            queue_id: Some("qmsg_ordinary_1".into()),
        }
    }
}

struct Fixture {
    _env: Env,
    path: PathBuf,
    app: Router,
    calls: Arc<AtomicUsize>,
    /// 与 `app` 共享的 Store（写设置/屏障必须走**同一连接**，否则跨连接不可见）。
    store: DeviceStore,
}

impl Fixture {
    fn new() -> Self {
        let mut a = session();
        a.form = crate::session::ProcessForm::App;
        let mut b = session();
        b.id = THREAD_B.into();
        Self::with_sessions(vec![a, b])
    }

    fn with_sessions(sessions: Vec<crate::session::Session>) -> Self {
        let env = Env::new();
        let rollout = env.app_thread_fixture();
        // 普通运行许可：生产由 `lib.rs` 装配；测试在这里显式安装（只含启动期事实）。
        crate::remote::ordinary_dev_native_send::install_runtime(
            env.root.path().to_string_lossy().into_owned(),
            env.root.path().join(".codex"),
            crate::remote::ordinary_dev_native_send::SNAPSHOT_EPOCH_FOR_TESTS,
        );
        install_ordinary_binding_reader(THREAD_A, env.root.path());
        // Task 3：夹具默认注入一条**本契约**的有效语义证据（写能力放行）。
        // 需要「无证据」负例的用例显式调用 `install_test_evidence(None)`。
        install_ordinary_fixture_evidence();
        // P0-5：普通运行态必须**先完成恢复**才允许原生资格（夹具显式置就绪）。
        crate::remote::ordinary_dev_native_send::mark_recovered_ready();
        // 正式 rollout 夹具：水位捕获/追加证据只在**同一** rollout 上证明。
        delivery::install_test_formal_rollout(Some(rollout.clone()));
        let path = env.root.path().join(".tuvis").join("tuvis.db");
        let conn = Connection::open(&path).unwrap();
        crate::database::schema::init(&conn).unwrap();
        crate::database::migration::migrate(&conn).unwrap();
        let store = DeviceStore::Owned(Arc::new(std::sync::Mutex::new(conn)));
        let app = crate::remote::server::router(state(&store, sessions));
        let store_for_fixture = store.clone();
        let calls = Arc::new(AtomicUsize::new(0));
        delivery::install_test_cli_executor(Some(Arc::new(ScriptedExecutor {
            calls: calls.clone(),
        })));
        Self {
            _env: env,
            path,
            app,
            calls,
            store: store_for_fixture,
        }
    }
    /// 夹具读者的忙闲三态（真实 reader 路径按它返回）。
    fn set_reader_busy(&self, busy: crate::remote::codex_native_queue_identity::NqBusy) {
        install_ordinary_fixture_busy(busy);
    }
}

fn connect_info() -> ConnectInfo<std::net::SocketAddr> {
    ConnectInfo("127.0.0.1:43210".parse::<std::net::SocketAddr>().unwrap())
}

async fn pair(app: &Router) -> (String, String) {
    pair_with_ua(app, "nq-test").await
}

/// 以指定 UA 配对（不同 UA ⇒ 不同设备指纹 ⇒ 第二台**独立且有效**的设备）。
async fn pair_with_ua(app: &Router, ua: &str) -> (String, String) {
    let req = Request::builder()
        .method("POST")
        .uri("http://127.0.0.1:9431/m/api/v1/pair/pin")
        .header(header::USER_AGENT, ua)
        .header(header::CONTENT_TYPE, "application/json")
        .extension(connect_info())
        .body(Body::from(r#"{"pin":"1234","name":"test"}"#))
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let jar = res
        .headers()
        .get(header::SET_COOKIE)
        .unwrap()
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();
    let (name, id) = jar.split_once('=').unwrap();
    assert_eq!(name, crate::remote::gate::device_cookie_name());
    let id = id.to_string();
    (jar, id)
}

async fn request(
    app: &Router,
    method: &str,
    uri: &str,
    jar: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut b = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::COOKIE, jar)
        .extension(connect_info());
    let data = if let Some(v) = body {
        b = b.header(header::CONTENT_TYPE, "application/json");
        Body::from(v.to_string())
    } else {
        Body::empty()
    };
    let res = app.clone().oneshot(b.body(data).unwrap()).await.unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

async fn get_info(f: &Fixture, jar: &str) -> (StatusCode, Value) {
    request(
        &f.app,
        "GET",
        &format!("/m/api/v1/session-send-info?session_id={THREAD_A}"),
        jar,
        None,
    )
    .await
}

async fn post_nq(
    f: &Fixture,
    jar: &str,
    action_id: &str,
    ticket: &str,
    text: &str,
) -> (StatusCode, Value) {
    request(
        &f.app,
        "POST",
        "/m/api/v1/session-send",
        jar,
        Some(json!({
            "sessionId": THREAD_A,
            "text": text,
            "expectedHostId": "test-host-stable",
            "agentType": "codex",
            "actionId": action_id,
            "actionTicket": ticket,
            "codexRoute": nq::ROUTE,
        })),
    )
    .await
}

fn issue_fields(view: &Value) -> (String, String) {
    (
        view["actionId"].as_str().unwrap().to_string(),
        view["actionTicket"].as_str().unwrap().to_string(),
    )
}

/// 夹具：是否让 `CaptureWatermarkA` 失败（P0-3「水位不全」逐项取证）。
static REFUSE_WATERMARK: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn fixture_refuses_watermark() -> bool {
    REFUSE_WATERMARK.load(Ordering::SeqCst)
}

fn set_refuse_watermark(refuse: bool) {
    REFUSE_WATERMARK.store(refuse, Ordering::SeqCst);
}

/// B1-1a 夹具：是否让 `ReadMessagesA` 失败（正文读证明逐项取证）。
///
/// 每个用例开始时由 `Env::new` 复位为 false（与 `REFUSE_WATERMARK` 同口径）；
/// 置 true 后 `BoundFixtureReader` 对 `ReadMessagesA` 返回业务拒绝
/// （`ReadUnavailable` / `History`），模拟正式正文读不出
/// （如 `thread_items` 缺 `item_json` 列时 SQL prepare 失败）的情形。
static REFUSE_READ_MESSAGES: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

fn fixture_refuses_read_messages() -> bool {
    REFUSE_READ_MESSAGES.load(Ordering::SeqCst)
}

fn set_refuse_read_messages(refuse: bool) {
    REFUSE_READ_MESSAGES.store(refuse, Ordering::SeqCst);
}

/// 夹具忙闲三态（存放在 identity 模块，跨测试模块可访问）。
fn ordinary_fixture_busy() -> crate::remote::codex_native_queue_identity::NqBusy {
    identity::ordinary_fixture_busy()
}

/// 设置夹具忙闲（供 P0-3 逐项取证使用）。
fn install_ordinary_fixture_busy(busy: crate::remote::codex_native_queue_identity::NqBusy) {
    identity::install_ordinary_fixture_busy(busy);
}

/// 夹具 `ReadMessagesA` 调用计数（证明正文真的经隔离读者，而非父端开库）。
static ORDINARY_READ_CALLS: AtomicUsize = AtomicUsize::new(0);

fn ordinary_read_calls() -> usize {
    ORDINARY_READ_CALLS.load(Ordering::SeqCst)
}

fn reset_ordinary_read_calls() {
    ORDINARY_READ_CALLS.store(0, Ordering::SeqCst);
}

/// Task 2 RED 计数（进程级 `AtomicUsize`，与 `ORDINARY_READ_CALLS` 同口径；
/// tokio worker 线程必须可见，故不用线程局部）。
static ORDINARY_RESOLVE_CALLS: AtomicUsize = AtomicUsize::new(0);
static ORDINARY_READ_BUSY_CALLS: AtomicUsize = AtomicUsize::new(0);
static ORDINARY_CAPTURE_WATERMARK_CALLS: AtomicUsize = AtomicUsize::new(0);

/// 最近一次 `ResolveApprovedA` 收到的 `roots.data_root` 原文（逐字记录，不 trim）。
static ORDINARY_RESOLVE_DATA_ROOTS: std::sync::Mutex<Vec<String>> =
    std::sync::Mutex::new(Vec::new());

fn ordinary_resolve_calls() -> usize {
    ORDINARY_RESOLVE_CALLS.load(Ordering::SeqCst)
}

fn ordinary_read_busy_calls() -> usize {
    ORDINARY_READ_BUSY_CALLS.load(Ordering::SeqCst)
}

fn ordinary_capture_watermark_calls() -> usize {
    ORDINARY_CAPTURE_WATERMARK_CALLS.load(Ordering::SeqCst)
}

fn last_resolve_data_root() -> Option<String> {
    ORDINARY_RESOLVE_DATA_ROOTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .last()
        .cloned()
}

fn reset_ordinary_reader_counters() {
    reset_ordinary_read_calls();
    ORDINARY_RESOLVE_CALLS.store(0, Ordering::SeqCst);
    ORDINARY_READ_BUSY_CALLS.store(0, Ordering::SeqCst);
    ORDINARY_CAPTURE_WATERMARK_CALLS.store(0, Ordering::SeqCst);
    ORDINARY_RESOLVE_DATA_ROOTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
}

/// 绑定夹具读者：所有资料来自用例的隔离临时根，对真实绑定内核做同核计算。
struct BoundFixtureReader;

impl crate::remote::codex_native_queue_reader::reader_client::ReaderClient for BoundFixtureReader {
    fn run_once(
        &self,
        call: &crate::remote::codex_native_queue_reader::reader_client::ReaderCall,
    ) -> Result<
        crate::remote::codex_native_queue_reader::reader_client::ReaderOutcome,
        crate::remote::codex_native_queue_reader::reader_client::ReaderClientError,
    > {
        use crate::remote::codex_native_queue_reader::protocol::{
            Nullable, ReadAppendEvidenceArgs, ReadMessagesArgs, ReaderArgs, VerifyWatermarkArgs,
        };
        use crate::remote::codex_native_queue_reader::reader_client::{
            ReaderClientError, ReaderOperation, ReaderOutcome,
        };
        let args = match &call.operation {
            ReaderOperation::ResolveApprovedA(roots) => {
                ORDINARY_RESOLVE_CALLS.fetch_add(1, Ordering::SeqCst);
                ORDINARY_RESOLVE_DATA_ROOTS
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(roots.roots.data_root.clone());
                ReaderArgs::ResolveApprovedA(roots.clone())
            }
            ReaderOperation::VerifyBoundA(expected) => ReaderArgs::VerifyBoundA(expected.clone()),
            ReaderOperation::ReadMessagesA { expected, limit } => {
                ORDINARY_READ_CALLS.fetch_add(1, Ordering::SeqCst);
                if fixture_refuses_read_messages() {
                    // B1-1a「正文读不出」：读者业务拒绝 ⇒ 写资格必须失败、不得签票。
                    // 模拟 `thread_items` 缺 `item_json` 等正式正文不可读情形。
                    return Err(ReaderClientError::ReaderRejected(
                        crate::remote::codex_native_queue_reader::protocol::ReaderError::new(
                            crate::remote::codex_native_queue_reader::protocol::ReaderErrorCode::ReadUnavailable,
                            crate::remote::codex_native_queue_reader::protocol::ReaderStage::History,
                        ),
                    ));
                }
                ReaderArgs::ReadMessagesA(ReadMessagesArgs {
                    expected: expected.clone(),
                    limit: *limit,
                })
            }
            ReaderOperation::ReadBusyA(_expected) => {
                ORDINARY_READ_BUSY_CALLS.fetch_add(1, Ordering::SeqCst);
                // P0-3：忙闲由夹具显式设定（默认 Idle），用于逐项资格取证。
                return Ok(ReaderOutcome {
                    id: "ordinary-fixture".into(),
                    result: match ordinary_fixture_busy() {
                        crate::remote::codex_native_queue_identity::NqBusy::Idle => {
                            crate::remote::codex_native_queue_reader::protocol::ReaderSuccess::ReadBusyA(
                                crate::remote::codex_native_queue_reader::protocol::BusyResult {
                                    state: crate::remote::codex_native_queue_reader::protocol::BusyState::Idle,
                                    basis: crate::remote::codex_native_queue_reader::protocol::BusyBasis::History,
                                },
                            )
                        }
                        crate::remote::codex_native_queue_identity::NqBusy::Busy => {
                            crate::remote::codex_native_queue_reader::protocol::ReaderSuccess::ReadBusyA(
                                crate::remote::codex_native_queue_reader::protocol::BusyResult {
                                    state: crate::remote::codex_native_queue_reader::protocol::BusyState::Busy,
                                    basis: crate::remote::codex_native_queue_reader::protocol::BusyBasis::History,
                                },
                            )
                        }
                        crate::remote::codex_native_queue_identity::NqBusy::NoEvidence => {
                            crate::remote::codex_native_queue_reader::protocol::ReaderSuccess::ReadBusyA(
                                crate::remote::codex_native_queue_reader::protocol::BusyResult {
                                    state: crate::remote::codex_native_queue_reader::protocol::BusyState::NoEvidence,
                                    basis: crate::remote::codex_native_queue_reader::protocol::BusyBasis::None,
                                },
                            )
                        }
                    },
                });
            }
            ReaderOperation::CaptureWatermarkA(expected) => {
                ORDINARY_CAPTURE_WATERMARK_CALLS.fetch_add(1, Ordering::SeqCst);
                if fixture_refuses_watermark() {
                    // P0-3「水位不全」：读者拒绝 ⇒ 资格必须失败、不得签票。
                    return Err(ReaderClientError::ReaderRejected(
                        crate::remote::codex_native_queue_reader::protocol::ReaderError::new(
                            crate::remote::codex_native_queue_reader::protocol::ReaderErrorCode::SnapshotIncomplete,
                            crate::remote::codex_native_queue_reader::protocol::ReaderStage::Rollout,
                        ),
                    ));
                }
                ReaderArgs::CaptureWatermarkA(expected.clone())
            }
            ReaderOperation::VerifyWatermarkA {
                expected,
                watermark,
                ..
            } => ReaderArgs::VerifyWatermarkA(VerifyWatermarkArgs {
                expected: expected.clone(),
                watermark: watermark.clone(),
            }),
            ReaderOperation::CaptureStopProofA {
                expected,
                target_turn_id,
            } => ReaderArgs::CaptureStopProofA(
                crate::remote::codex_native_queue_reader::protocol::CaptureStopProofArgs {
                    expected: expected.clone(),
                    target_turn_id: target_turn_id.clone(),
                },
            ),
            ReaderOperation::ReadStopProofA { expected, pre } => ReaderArgs::ReadStopProofA(
                crate::remote::codex_native_queue_reader::protocol::ReadStopProofArgs {
                    expected: expected.clone(),
                    pre: pre.clone(),
                },
            ),
            ReaderOperation::ReadAppendEvidenceA {
                expected,
                watermark,
                stored_user_end,
            } => ReaderArgs::ReadAppendEvidenceA(ReadAppendEvidenceArgs {
                expected: expected.clone(),
                watermark: watermark.clone(),
                stored_user_end: Nullable(*stored_user_end),
            }),
        };
        struct Observer;
        impl identity::ReaderObserver for Observer {
            fn reached(
                &mut self,
                _: identity::ReaderPoint,
            ) -> Result<(), crate::remote::codex_native_queue_reader::protocol::ReaderError>
            {
                Ok(())
            }
        }
        // Task 4 夹具校正：生产读者子进程的启动范围来自**本次调用**的私有环境
        // 白名单（`ReaderCall.startup`），不是全局测试槽。本夹具在调用自带
        // startup 时按同一语义先对位（`check_startup_scope`）再进裸内核，使
        // 「全局槽必须为空」的对账用例能真实穿透按动作 scope；未自带 startup
        // 的调用保持既有测试槽回落路径（逐字不变）。
        let result = if let Some(startup) = call.startup.clone() {
            let roots = match &args {
                ReaderArgs::ResolveApprovedA(roots) => &roots.roots,
                ReaderArgs::VerifyBoundA(expected) => &expected.roots,
                ReaderArgs::ReadMessagesA(args) => &args.expected.roots,
                ReaderArgs::ReadBusyA(expected) => &expected.roots,
                ReaderArgs::CaptureWatermarkA(expected) => &expected.roots,
                ReaderArgs::VerifyWatermarkA(args) => &args.expected.roots,
                ReaderArgs::ReadAppendEvidenceA(args) => &args.expected.roots,
                ReaderArgs::CaptureStopProofA(args) => &args.expected.roots,
                ReaderArgs::ReadStopProofA(args) => &args.expected.roots,
            };
            crate::remote::codex_native_queue_reader::windows_process::check_startup_scope(
                &startup,
                &call.thread_id,
                roots,
            )
            .map_err(ReaderClientError::ReaderRejected)?;
            identity::execute_reader_operation_raw(
                identity::ReaderScope {
                    thread_id: &call.thread_id,
                },
                &args,
                &mut Observer,
                &mut identity::ReaderDiagnostics::default(),
            )
            .map_err(ReaderClientError::ReaderRejected)?
        } else {
            identity::execute_reader_operation(
                identity::ReaderScope {
                    thread_id: &call.thread_id,
                },
                &args,
                &mut Observer,
                &mut identity::ReaderDiagnostics::default(),
            )
            .map_err(ReaderClientError::ReaderRejected)?
        };
        Ok(ReaderOutcome {
            id: "ordinary-fixture".into(),
            result,
        })
    }
}

/// 安装夹具的**有效语义证据**（Task 3）：契约用规则侧常量（与探针无关），
/// 指纹按当前三项契约实算，确保写能力在夹具下可放行。
fn install_ordinary_fixture_evidence() {
    use crate::remote::ordinary_dev_native_send::capability as cap;
    let argv = crate::remote::ordinary_dev_native_send::probe::canonical_argv_contract();
    let storage = crate::remote::ordinary_dev_native_send::probe::canonical_storage_contract();
    let formal = crate::remote::ordinary_dev_native_send::probe::canonical_formal_contract();
    let evidence = cap::SemanticEvidence {
        operation: cap::OrdinaryCapability::EnqueueLoadedIdleText
            .as_str()
            .to_string(),
        fingerprint: cap::contract_fingerprint(&argv, &storage, &formal),
        argv_hash: Some(cap::argv_contract_hash(&argv)),
        storage_hash: Some(cap::storage_contract_hash(&storage)),
        formal_hash: Some(cap::formal_contract_hash(&formal)),
        revoked: false,
        rule_version: cap::CONTRACT_RULE_VERSION,
    };
    crate::remote::ordinary_dev_native_send::evidence::install_test_evidence(Some(
        crate::remote::ordinary_dev_native_send::evidence::EvidenceLoad::Usable(evidence.clone()),
    ));
    // 同一份契约作为「本次观测」注入（探针不 spawn，纯夹具）。
    let facts = cap::ObservedFacts {
        host: cap::HostFacts {
            unique_host: true,
            package_full_name: Some("OpenAI.Codex_26.1201.5006.0_x64__2p2nqsd0c76g0".into()),
            package_family_name: Some("OpenAI.Codex_2p2nqsd0c76g0".into()),
            cli_in_package: true,
            cli_identity_proven: true,
            host_alive_and_appx_verified: true,
            cli_version: Some("0.174.0-alpha.17".into()),
            cli_sha256: Some(PINNED_CLI_SHA256.into()),
        },
        argv: Some(argv),
        storage: Some(storage),
        formal: Some(formal),
        runtime: cap::RuntimeFacts {
            idle: true,
            watermark_complete: true,
        },
    };
    crate::remote::ordinary_dev_native_send::probe::install_test_observation(Some(
        crate::remote::ordinary_dev_native_send::probe::ProbeObservation {
            facts,
            cache_key: crate::remote::ordinary_dev_native_send::probe::ProbeCacheKey {
                package_full_name: None,
                host_generation: None,
                cli_identity: None,
                cli_len: None,
                cli_mtime: None,
                storage_signal: None,
                rule_generation: cap::CONTRACT_RULE_VERSION,
            },
            argv: None,
            storage: None,
            formal: None,
            approved_cli: None,
        },
    ));
}

/// 安装普通绑定夹具读者（**不**写全局 `Expected`；启动范围按夹具显式安装）。
fn install_ordinary_binding_reader(thread_id: &str, data_root: &std::path::Path) {
    let codex_home = data_root.join(".codex");
    let startup = crate::remote::codex_native_queue_reader::windows_process::StartupScope::new(
        thread_id,
        &data_root.to_string_lossy(),
        &codex_home.to_string_lossy(),
    )
    .expect("fixture startup scope must be well-formed");
    identity::install_test_startup_scope(Some(startup));
    crate::remote::codex_native_queue_reader::reader_client::install_test_reader_client(Some(
        Arc::new(BoundFixtureReader),
    ));
}

// ============================================================
// 对账与过期票辅助（同形复用 repair_task4 口径）
// ============================================================

fn reconcile_rollout_path(f: &Fixture) -> PathBuf {
    f._env
        .root
        .path()
        .join(".codex/sessions/2026/12/10")
        .join(format!("rollout-2026-12-10-{THREAD_A}.jsonl"))
}

fn reconcile_user_record(text: &str) -> Value {
    json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":text}]}})
}

fn reconcile_assistant_record(text: &str) -> Value {
    json!({"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"text","text":text}]}})
}

fn reconcile_event_record(kind: &str) -> Value {
    json!({"type":"event_msg","payload":{"type":kind,"turn_id":"turn_1"}})
}

fn reconcile_append_records(path: &std::path::Path, records: &[Value]) {
    use std::io::Write;
    let mut file = std::fs::OpenOptions::new().append(true).open(path).unwrap();
    for record in records {
        writeln!(file, "{record}").unwrap();
    }
    file.flush().unwrap();
}

/// 授权 GET `/codex/action`（原动作对账入口）。
async fn reconcile_get_action(
    f: &Fixture,
    jar: &str,
    action_id: &str,
    ticket: &str,
) -> (StatusCode, Value) {
    request(
        &f.app,
        "GET",
        &format!(
            "/m/api/v1/codex/action?action_id={action_id}&nq_thread_id={THREAD_A}&action_ticket={ticket}"
        ),
        jar,
        None,
    )
    .await
}

fn reconcile_outstanding(f: &Fixture, action_id: &str) -> i64 {
    Connection::open(&f.path)
        .unwrap()
        .query_row(
            "SELECT compat_outstanding FROM codex_actions WHERE action_id = ?1",
            rusqlite::params![action_id],
            |r| r.get(0),
        )
        .unwrap()
}

fn reconcile_disposition(f: &Fixture, action_id: &str) -> Option<String> {
    Connection::open(&f.path)
        .unwrap()
        .query_row(
            "SELECT disposition FROM codex_native_queue_ticket WHERE action_id = ?1",
            rusqlite::params![action_id],
            |r| r.get(0),
        )
        .unwrap()
}

/// 把已签原票改成已过期（`expires_at = 1`，与既有到期用例同口径）。
fn reconcile_expire_ticket(f: &Fixture, action_id: &str) {
    let conn = Connection::open(&f.path).unwrap();
    conn.execute(
        "UPDATE codex_native_queue_ticket SET expires_at = 1 WHERE action_id = ?1",
        rusqlite::params![action_id],
    )
    .unwrap();
}

/// 签票 + 同票 POST 成功受理（`queued_waiting`，执行计数恰 1）。
async fn reconcile_sign_and_post(f: &Fixture, jar: &str) -> (String, String) {
    let (status, view) = get_info(f, jar).await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(
        view["codexWindowsText"]["presentation"], "native_ready",
        "{view}"
    );
    let (action_id, ticket) = issue_fields(&view);
    let (status, body) = post_nq(f, jar, &action_id, &ticket, "synthetic ordinary dev").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["phase"], "queued_waiting", "{body}");
    assert_eq!(f.calls.load(Ordering::SeqCst), 1, "POST 恰一次执行边界");
    (action_id, ticket)
}

// ============================================================
// A 对账不得在 DB 锁内等 reader
// ============================================================

/// 慢 reader 代理：只在 `ReadAppendEvidenceA` 上先置位、再睡 400ms，
/// 其余操作原样委托夹具读者（仿 rework 的延迟代理写法）。
struct SlowAppendEvidenceReader {
    inner: Arc<BoundFixtureReader>,
    entered_append: Arc<std::sync::atomic::AtomicBool>,
    append_calls: Arc<AtomicUsize>,
    /// 追加证据读取前的延迟（0 = 纯计数不睡眠，用于「只计次」用例）。
    delay_ms: u64,
    /// 每次 `ReadBusyA` / `ReadAppendEvidenceA` 携带的绑定标识
    /// （`(op, expected.session_meta.id, expected.rollout.path, startup.scope_id)`）。
    ///
    /// 用来证明「两次读取复用同一次绑定」：不仅是次数各 1，携带的
    /// `expected` 与 `startup` 也必须**逐字一致**。
    #[allow(clippy::type_complexity)]
    binding_log: Arc<Mutex<Vec<(String, String, String, String)>>>,
}

/// 取一次 `ReaderCall` 的绑定标识（instance 侧字段名与 reader 同形）。
fn binding_identity(
    call: &crate::remote::codex_native_queue_reader::reader_client::ReaderCall,
) -> Option<(String, String, String, String)> {
    use crate::remote::codex_native_queue_reader::reader_client::ReaderOperation;
    let expected = match &call.operation {
        ReaderOperation::ReadBusyA(expected) => expected,
        ReaderOperation::ReadAppendEvidenceA { expected, .. } => expected,
        _ => return None,
    };
    let scope_id = call
        .startup
        .as_ref()
        .map(|startup| format!("{startup:?}"))
        .unwrap_or_default();
    Some((
        call.operation.op().as_str().to_string(),
        expected.session_meta.id.clone(),
        expected.rollout.path.clone(),
        scope_id,
    ))
}

/// 只计数、不延迟的同一代理（Task 4-1「复用同一绑定」断言用）。
type CountingAppendEvidenceReader = SlowAppendEvidenceReader;

impl crate::remote::codex_native_queue_reader::reader_client::ReaderClient
    for SlowAppendEvidenceReader
{
    fn run_once(
        &self,
        call: &crate::remote::codex_native_queue_reader::reader_client::ReaderCall,
    ) -> Result<
        crate::remote::codex_native_queue_reader::reader_client::ReaderOutcome,
        crate::remote::codex_native_queue_reader::reader_client::ReaderClientError,
    > {
        use crate::remote::codex_native_queue_reader::reader_client::ReaderOperation;
        if matches!(call.operation, ReaderOperation::ReadAppendEvidenceA { .. }) {
            self.append_calls.fetch_add(1, Ordering::SeqCst);
            self.entered_append.store(true, Ordering::SeqCst);
            if self.delay_ms > 0 {
                std::thread::sleep(std::time::Duration::from_millis(self.delay_ms));
            }
        }
        if let Some(identity) = binding_identity(call) {
            self.binding_log
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .push(identity);
        }
        self.inner.run_once(call)
    }
}

/// A：状态对账期间短 DB 操作不得被 reader 延迟挡住。
///
/// 构造：动作已受理（`queued_waiting`）后装慢读者代理，另起线程等代理
/// 进入 `ReadAppendEvidenceA` 后立刻测一条短 `store.with(SELECT 1)` 的耗时。
/// 若对账仍在 `store.with` 同步闭包内等 reader，短操作会被挡住约 400ms；
/// 修复后（锁外对账）应远小于 250ms。用置位旗标同步起点，避免靠猜测时序。
#[tokio::test(flavor = "current_thread")]
async fn ordinary_dev_native_send_reconcile_status_does_not_hold_store_lock_during_reader() {
    let f = Fixture::new();
    let (jar, _) = pair(&f.app).await;
    let (action_id, ticket) = reconcile_sign_and_post(&f, &jar).await;
    assert_eq!(reconcile_outstanding(&f, &action_id), 1, "受理后屏障应在位");

    let entered_append = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let append_calls = Arc::new(AtomicUsize::new(0));
    let proxy: Arc<dyn crate::remote::codex_native_queue_reader::reader_client::ReaderClient> =
        Arc::new(SlowAppendEvidenceReader {
            inner: Arc::new(BoundFixtureReader),
            entered_append: entered_append.clone(),
            append_calls: append_calls.clone(),
            delay_ms: 400,
            binding_log: Arc::new(Mutex::new(Vec::new())),
        });
    crate::remote::codex_native_queue_reader::reader_client::install_test_reader_client(Some(
        proxy,
    ));

    let store = f.store.clone();
    let entered_probe = entered_append.clone();
    let db_handle = std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !entered_probe.load(Ordering::SeqCst) && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let began = std::time::Instant::now();
        let value: i64 = store.with(|conn| {
            conn.query_row("SELECT 1", [], |r| r.get::<_, i64>(0))
                .unwrap_or(-1)
        });
        (began.elapsed(), value)
    });

    let (status, body) = reconcile_get_action(&f, &jar, &action_id, &ticket).await;
    let (elapsed, value) = db_handle.join().expect("短 DB 操作线程不得 panic");

    assert_eq!(value, 1, "短 DB 操作必须真的读到 1");
    assert!(
        append_calls.load(Ordering::SeqCst) >= 1,
        "前置：慢读者代理必须真的进入 ReadAppendEvidenceA（次数={}），否则耗时断言无意义",
        append_calls.load(Ordering::SeqCst)
    );
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        body["phase"] == "queued_waiting" || body["phase"] == "observed_in_thread",
        "无新增记录时状态阶段必须保持 queued_waiting/observed_in_thread: {body}"
    );
    assert!(
        elapsed < std::time::Duration::from_millis(250),
        "对账不得在 DB 锁内同步等 reader：短 DB 操作耗时 {}ms，应 <250ms（慢读者延迟 400ms）",
        elapsed.as_millis()
    );
}

// ============================================================
// B NoEvidence 不得结案、不得清屏障
// ============================================================

/// B：已观察到同回合证据时，忙闲为 `NoEvidence` 不得结案。
///
/// `reconcile_events` 为私有函数不可直达，故走真实 GET 对账入口：先用
/// `Idle` 把动作推进到 `observed_in_thread`（正基线），再补同回合助手回复
/// 与 `task_complete`，并把夹具忙闲切到 typed `NoEvidence`
/// （`ReadBusyA` 成功返回三态中的不可证态；返回 `Err` 是另一条 `Unproven`
/// 路径，会在读追加证据前早退，不能证明本缺陷）。审查要求：只有
/// `Idle` 才允许结案并清 `compat_outstanding`。
#[tokio::test]
async fn ordinary_dev_native_send_reconcile_no_evidence_never_completes_or_clears_barrier() {
    let f = Fixture::new();
    let (jar, _) = pair(&f.app).await;
    let (action_id, ticket) = reconcile_sign_and_post(&f, &jar).await;

    // 正基线：Idle + 同回合开始与用户记录 => observed_in_thread，屏障仍在。
    reconcile_append_records(
        &reconcile_rollout_path(&f),
        &[
            reconcile_event_record("task_started"),
            reconcile_user_record("synthetic ordinary dev"),
        ],
    );
    let (status, body) = reconcile_get_action(&f, &jar, &action_id, &ticket).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["phase"], "observed_in_thread",
        "正基线必须先到观察阶段: {body}"
    );
    assert_eq!(
        reconcile_outstanding(&f, &action_id),
        1,
        "观察阶段屏障必须在位"
    );

    // 同回合补齐正式回复与完成事件，但忙闲改为 NoEvidence：不得结案、不得清屏障。
    reconcile_append_records(
        &reconcile_rollout_path(&f),
        &[
            reconcile_assistant_record("synthetic reply"),
            reconcile_event_record("task_complete"),
        ],
    );
    f.set_reader_busy(crate::remote::codex_native_queue_identity::NqBusy::NoEvidence);

    let (status, body) = reconcile_get_action(&f, &jar, &action_id, &ticket).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["phase"], "observed_in_thread",
        "NoEvidence 不得结案为 replied_completed: {body}"
    );
    assert_eq!(
        reconcile_outstanding(&f, &action_id),
        1,
        "NoEvidence 不得清 compat_outstanding 屏障"
    );
    assert_eq!(f.calls.load(Ordering::SeqCst), 1, "对账绝不二次派发");
}

// ============================================================
// C 普通模式过期票（POST 封印+投影 / GET 分叉 / 封印落地）
// ============================================================

/// C-POST：普通模式过期票 POST 必须在事务内封印并返回完整 not_sent 投影。
#[tokio::test]
async fn ordinary_dev_native_send_reconcile_ordinary_expired_ticket_post_seals_and_returns_not_sent(
) {
    let f = Fixture::new();
    let (jar, _) = pair(&f.app).await;
    let (status, view) = get_info(&f, &jar).await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(
        view["codexWindowsText"]["presentation"], "native_ready",
        "{view}"
    );
    let (action_id, ticket) = issue_fields(&view);

    reconcile_expire_ticket(&f, &action_id);
    let (status, body) = post_nq(&f, &jar, &action_id, &ticket, "synthetic ordinary dev").await;

    assert_eq!(
        status,
        StatusCode::OK,
        "过期票 POST 必须 200: {status} {body}"
    );
    assert_eq!(
        body["route"], "desktop_native_queue",
        "过期投影必须带 route: {body}"
    );
    assert_eq!(
        body["status"], "desktop_native_queue_not_sent",
        "过期投影必须带 status=desktop_native_queue_not_sent: {body}"
    );
    assert_eq!(
        body["phase"], "not_sent",
        "过期投影 phase 必须为 not_sent: {body}"
    );
    assert_eq!(
        body["draftMayBeKept"], true,
        "过期投影必须允许保留草稿: {body}"
    );
    assert_eq!(
        body["actionId"].as_str(),
        Some(action_id.as_str()),
        "过期投影必须带本次 actionId: {body}"
    );
    assert_eq!(
        reconcile_disposition(&f, &action_id).as_deref(),
        Some("expired"),
        "过期票必须在事务内被封印为 expired"
    );
    assert_eq!(f.calls.load(Ordering::SeqCst), 0, "过期票必须零执行");
    assert_eq!(nq::cli_exec_count(), 0, "过期票不得产生 CLI 执行");
}

/// C-GET：普通模式过期票对账 GET 必须投影 not_sent（approved 按普通分叉放行）。
///
/// 本夹具没有 M1 隔离根批准文件；若批准闭包仍恒用 M1 批准文件，普通
/// 设备会被判 `AuthRevoked` 而误得 403。普通模式应改用 `device_valid` 分叉。
#[tokio::test]
async fn ordinary_dev_native_send_reconcile_ordinary_expired_ticket_get_projects_not_sent() {
    let f = Fixture::new();
    let (jar, _) = pair(&f.app).await;
    let (status, view) = get_info(&f, &jar).await;
    assert_eq!(status, StatusCode::OK, "{view}");
    let (action_id, ticket) = issue_fields(&view);

    reconcile_expire_ticket(&f, &action_id);
    let (status, body) = reconcile_get_action(&f, &jar, &action_id, &ticket).await;

    assert_eq!(
        status,
        StatusCode::OK,
        "普通过期票 GET 必须 200（不得走 M1 批准分叉误得 403）: {status} {body}"
    );
    assert_eq!(
        body["status"], "desktop_native_queue_not_sent",
        "普通过期票 GET 必须投影 not_sent: {body}"
    );
    assert_eq!(body["phase"], "not_sent", "{body}");
    assert_eq!(f.calls.load(Ordering::SeqCst), 0, "过期票 GET 必须零执行");
}

/// C-分叉：普通状态查询的 approved 必须走 `device_valid`，放行后把过期票真封印。
///
/// 与 C-GET 同源互补：C-GET 断言 HTTP 投影，本条断言批准分叉放行后 DAO
/// 在 IMMEDIATE 事务内确实把票封印为 `expired`（`device_valid` 分叉有效的
/// 落地证据）；现有动作行路径不经过该批准闭包，故以过期票路径直接证明。
#[tokio::test]
async fn ordinary_dev_native_send_reconcile_ordinary_status_approved_uses_device_valid() {
    let f = Fixture::new();
    let (jar, _) = pair(&f.app).await;
    let (status, view) = get_info(&f, &jar).await;
    assert_eq!(status, StatusCode::OK, "{view}");
    let (action_id, ticket) = issue_fields(&view);

    reconcile_expire_ticket(&f, &action_id);
    let (status, body) = reconcile_get_action(&f, &jar, &action_id, &ticket).await;

    assert_eq!(
        status,
        StatusCode::OK,
        "普通模式状态查询必须按 device_valid 放行（不得 403）: {status} {body}"
    );
    assert_eq!(body["status"], "desktop_native_queue_not_sent", "{body}");
    assert_eq!(
        reconcile_disposition(&f, &action_id).as_deref(),
        Some("expired"),
        "device_valid 分叉放行后过期票必须被封印为 expired"
    );
    assert_eq!(f.calls.load(Ordering::SeqCst), 0, "过期票查询必须零执行");
}

// ============================================================
// 阶段 A · Task 4 验收锚点（计划 `2026-12-14-codex-desktop-native-control-plan.md`）
//
// 语义与上方既有用例重叠，按计划点名名称落位；第 1 条额外把
// 「单次绑定脱离 DB 锁」量化为 ResolveApprovedA 的增量上限。
// ============================================================

/// Task 4-1：`GET /codex/action` 与同票重放 POST 的核对必须**复用同一绑定**
/// ——`ReadBusyA` 与 `ReadAppendEvidenceA` 各恰 1 次（不是每次探测都重新绑定），
/// 且核对期间不持 DB 锁（由同文件的 `..._status_does_not_hold_store_lock_during_reader`
/// 以耗时口径单独证明）。
///
/// 注意 ResolveApprovedA 的**总次数**不是判据：GET 完整流程还包含「重签票」这一
/// 独立绑定（签新票必须重新解析目标），因此这里只断言证据读取本身不重复绑定。
#[tokio::test]
async fn ordinary_dev_native_send_reconcile_uses_single_binding_off_db_lock() {
    let f = Fixture::new();
    let (jar, _) = pair(&f.app).await;
    let (action_id, ticket) = reconcile_sign_and_post(&f, &jar).await;
    assert_eq!(reconcile_outstanding(&f, &action_id), 1, "受理后屏障应在位");

    // 补一条用户记录，让对账进入观察阶段（不结案）。
    reconcile_append_records(
        &reconcile_rollout_path(&f),
        &[
            reconcile_event_record("task_started"),
            reconcile_user_record("synthetic ordinary dev"),
        ],
    );

    // 装慢/计数读者：只统计 ReadAppendEvidenceA 调次，验证证据读取不复用错。
    let append_calls = Arc::new(AtomicUsize::new(0));
    #[allow(clippy::type_complexity)]
    let binding_log: Arc<Mutex<Vec<(String, String, String, String)>>> =
        Arc::new(Mutex::new(Vec::new()));
    let proxy: Arc<dyn crate::remote::codex_native_queue_reader::reader_client::ReaderClient> =
        Arc::new(CountingAppendEvidenceReader {
            inner: Arc::new(BoundFixtureReader),
            entered_append: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            append_calls: append_calls.clone(),
            delay_ms: 0,
            binding_log: binding_log.clone(),
        });
    crate::remote::codex_native_queue_reader::reader_client::install_test_reader_client(Some(
        proxy,
    ));

    // GET 对账：忙闲证据与追加证据各恰 1 次（同一绑定内顺序读取）。
    let busy_before = ordinary_read_busy_calls();
    let append_before = append_calls.load(Ordering::SeqCst);
    let (status, body) = reconcile_get_action(&f, &jar, &action_id, &ticket).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["phase"], "observed_in_thread", "{body}");
    assert_eq!(
        ordinary_read_busy_calls().saturating_sub(busy_before),
        1,
        "GET 对账必须恰读一次忙闲证据（复用同一绑定）"
    );
    assert_eq!(
        append_calls
            .load(Ordering::SeqCst)
            .saturating_sub(append_before),
        1,
        "GET 对账必须恰读一次追加证据（复用同一绑定，不得重复绑定重读）"
    );
    // 绑定一致：这两次读取必须携带**逐字相同**的 `expected` 与 `startup`
    //（「复用同一绑定」的判别性证据——只数次数无法区分「重新绑定后再读」）。
    {
        let log = binding_log
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        assert_eq!(log.len(), 2, "一次对账必须恰有两条绑定读取记录: {log:?}");
        assert_eq!(log[0].0, "ReadBusyA", "第一条必须是 ReadBusyA: {log:?}");
        assert_eq!(
            log[1].0, "ReadAppendEvidenceA",
            "第二条必须是 ReadAppendEvidenceA: {log:?}"
        );
        assert_eq!(
            log[0].1, log[1].1,
            "两次读取的 expected.session_meta.id 必须逐字一致: {log:?}"
        );
        assert_eq!(
            log[0].2, log[1].2,
            "两次读取的 expected.rollout.path 必须逐字一致: {log:?}"
        );
        assert_eq!(
            log[0].3, log[1].3,
            "两次读取的 startup scope 必须逐字一致: {log:?}"
        );
    }
    binding_log
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();

    // 同票重放 POST：零二次派发，且同样各恰一次。
    let busy_before = ordinary_read_busy_calls();
    let append_before = append_calls.load(Ordering::SeqCst);
    let (status, body) = post_nq(&f, &jar, &action_id, &ticket, "synthetic ordinary dev").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        ordinary_read_busy_calls().saturating_sub(busy_before),
        1,
        "重放 POST 必须恰读一次忙闲证据"
    );
    assert_eq!(
        append_calls
            .load(Ordering::SeqCst)
            .saturating_sub(append_before),
        1,
        "重放 POST 必须恰读一次追加证据"
    );
    assert_eq!(f.calls.load(Ordering::SeqCst), 1, "重放绝不得二次派发");
    assert_eq!(nq::cli_exec_count(), 1, "重放后 CLI 执行计数仍为 1");
    // 重放同样必须复用同一绑定（与 GET 同一对，「两次读取」逐字一致）。
    {
        let log = binding_log
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        assert_eq!(log.len(), 2, "重放对账必须恰有两条绑定读取记录: {log:?}");
        assert_eq!(log[0].0, "ReadBusyA", "{log:?}");
        assert_eq!(log[1].0, "ReadAppendEvidenceA", "{log:?}");
        assert_eq!(
            log[0].1, log[1].1,
            "重放两次读取的 Expected 必须一致: {log:?}"
        );
        assert_eq!(
            log[0].2, log[1].2,
            "重放两次读取的 rollout 路径必须一致: {log:?}"
        );
        assert_eq!(
            log[0].3, log[1].3,
            "重放两次读取的 startup scope 必须一致: {log:?}"
        );
    }
    crate::remote::codex_native_queue_reader::reader_client::install_test_reader_client(None);
}

/// Task 4-2：追加段含完整回复与 `TurnComplete`，但 `ReadBusyA` 返回
/// `NoEvidence` ⇒ 停在 `observed_in_thread`、屏障不释放；只有 `Idle` 才结案。
#[tokio::test]
async fn ordinary_dev_native_send_reconcile_no_evidence_never_settles_or_clears_barrier() {
    let f = Fixture::new();
    let (jar, _) = pair(&f.app).await;
    let (action_id, ticket) = reconcile_sign_and_post(&f, &jar).await;

    // 先到观察阶段。
    reconcile_append_records(
        &reconcile_rollout_path(&f),
        &[
            reconcile_event_record("task_started"),
            reconcile_user_record("synthetic ordinary dev"),
        ],
    );
    let (status, body) = reconcile_get_action(&f, &jar, &action_id, &ticket).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["phase"], "observed_in_thread", "{body}");

    // 补齐完整回复 + 完成事件，但忙闲为 NoEvidence。
    reconcile_append_records(
        &reconcile_rollout_path(&f),
        &[
            reconcile_assistant_record("synthetic reply"),
            reconcile_event_record("task_complete"),
        ],
    );
    f.set_reader_busy(crate::remote::codex_native_queue_identity::NqBusy::NoEvidence);
    let (status, body) = reconcile_get_action(&f, &jar, &action_id, &ticket).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["phase"], "observed_in_thread",
        "NoEvidence 绝不得结案: {body}"
    );
    assert_eq!(
        reconcile_outstanding(&f, &action_id),
        1,
        "NoEvidence 绝不得释放屏障"
    );

    // 忙闲变 Idle ⇒ 才结案。
    f.set_reader_busy(crate::remote::codex_native_queue_identity::NqBusy::Idle);
    let (status, body) = reconcile_get_action(&f, &jar, &action_id, &ticket).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["phase"], "replied_completed",
        "Idle 才允许结案: {body}"
    );
    assert_eq!(
        reconcile_outstanding(&f, &action_id),
        0,
        "结案后才允许释放屏障"
    );
}

/// Task 4-3：原票过期后 `POST /session-send` 必须 200 + 完整 not_sent 结构，
/// 且账本中该票 `disposition == "expired"`（封印）。
#[tokio::test]
async fn ordinary_dev_native_send_expired_ticket_post_seals_and_returns_not_sent_projection() {
    let f = Fixture::new();
    let (jar, _) = pair(&f.app).await;
    let (status, view) = get_info(&f, &jar).await;
    assert_eq!(status, StatusCode::OK, "{view}");
    let (action_id, ticket) = issue_fields(&view);

    reconcile_expire_ticket(&f, &action_id);
    let (status, body) = post_nq(&f, &jar, &action_id, &ticket, "synthetic ordinary dev").await;

    assert_eq!(
        status,
        StatusCode::OK,
        "过期票 POST 必须 200: {status} {body}"
    );
    assert_eq!(
        body["status"], "desktop_native_queue_not_sent",
        "必须给完整 not_sent 投影: {body}"
    );
    assert_eq!(body["route"], "desktop_native_queue", "{body}");
    assert_eq!(body["phase"], "not_sent", "{body}");
    assert_eq!(body["draftMayBeKept"], true, "必须允许保留草稿: {body}");
    assert_eq!(
        body["actionId"].as_str(),
        Some(action_id.as_str()),
        "{body}"
    );
    assert_eq!(
        reconcile_disposition(&f, &action_id).as_deref(),
        Some("expired"),
        "过期票必须在账本内被封印为 expired"
    );
    assert_eq!(f.calls.load(Ordering::SeqCst), 0, "过期票必须零执行");
}

/// Task 4-4：普通模式无 M1 批准文件时，`GET /codex/action` 对过期票必须
/// 返回 `200 desktop_native_queue_not_sent`，不得误得 `403`。
#[tokio::test]
async fn ordinary_dev_native_send_expired_ticket_get_action_seals_without_m1_file() {
    let f = Fixture::new();
    let (jar, _) = pair(&f.app).await;
    let (status, view) = get_info(&f, &jar).await;
    assert_eq!(status, StatusCode::OK, "{view}");
    let (action_id, ticket) = issue_fields(&view);

    reconcile_expire_ticket(&f, &action_id);
    let (status, body) = reconcile_get_action(&f, &jar, &action_id, &ticket).await;

    assert_eq!(
        status,
        StatusCode::OK,
        "无 M1 批准文件的普通过期票 GET 必须 200（不得 403）: {status} {body}"
    );
    assert_eq!(
        body["status"], "desktop_native_queue_not_sent",
        "必须投影 not_sent: {body}"
    );
    assert_eq!(body["phase"], "not_sent", "{body}");
    assert_eq!(
        reconcile_disposition(&f, &action_id).as_deref(),
        Some("expired"),
        "GET 同样必须把票封印为 expired"
    );
    assert_eq!(f.calls.load(Ordering::SeqCst), 0, "过期票 GET 必须零执行");
}
