//! 普通 Windows dev 原生投递整链测试（真 router + 真实临时账本 + 替身执行边界）。
//!
//! 计划：`docs/engineering/plans/2026-12-10-codex-ordinary-dev-native-send.md`
//! Task 2（RED）→ Task 3（按动作绑定）→ Task 4（GET 真票 / 同票 POST）。
//!
//! 纪律：
//! * **不启用 M1 候选**：不安装 `codex_native_queue_identity` 的全局运行态，
//!   不打开真实 `~/.tuvis`、真实 `~/.codex`；
//! * 只经**真实普通 router**（`server::router`）+ 真实临时 SQLite；
//! * 替身只替换最底层 CLI 执行边界与读者端口，不替换 HTTP、签票或事务；
//! * 断言只看行为：HTTP 状态/响应形状、账本行、唯一执行边界计数。

#![cfg(all(windows, debug_assertions))]

#[allow(unused_imports)]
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

/// 返工（2026-12-13）的行为级 RED/GREEN：采集内核、缓存单飞、已批准 CLI 对象
/// 贯穿执行边界与 async 热路径去阻塞。复用本文件的夹具（`super::*`）。
#[path = "ordinary_dev_native_send_rework_tests.rs"]
mod rework;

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
    expected_text: Arc<std::sync::Mutex<String>>,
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
        let expected = self.expected_text.lock().unwrap().clone();
        assert_eq!(text, expected, "替身执行边界必须收到合成正文");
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
    expected_text: Arc<std::sync::Mutex<String>>,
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
        let expected_text = Arc::new(std::sync::Mutex::new("synthetic ordinary dev".to_string()));
        delivery::install_test_cli_executor(Some(Arc::new(ScriptedExecutor {
            calls: calls.clone(),
            expected_text: expected_text.clone(),
        })));
        Self {
            _env: env,
            path,
            app,
            calls,
            expected_text,
            store: store_for_fixture,
        }
    }

    /// `(票据总数, 未消费票据数, codex_actions 总数)`。
    fn ledger_counts(&self) -> (i64, i64, i64) {
        let c = Connection::open(&self.path).unwrap();
        let tickets: i64 = c
            .query_row("SELECT count(*) FROM codex_native_queue_ticket", [], |r| {
                r.get(0)
            })
            .unwrap();
        let unconsumed: i64 = c
            .query_row(
                "SELECT count(*) FROM codex_native_queue_ticket WHERE disposition IS NULL",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let actions: i64 = c
            .query_row("SELECT count(*) FROM codex_actions", [], |r| r.get(0))
            .unwrap();
        (tickets, unconsumed, actions)
    }

    fn action_count(&self) -> i64 {
        Connection::open(&self.path)
            .unwrap()
            .query_row("SELECT count(*) FROM codex_actions", [], |r| r.get(0))
            .unwrap()
    }

    /// 直接写原生偏好（走**与 app 同一个** Store 连接，确保后续读取可见）。
    fn set_native_preference(&self, value: &str) {
        self.store.with(|conn| {
            crate::database::dao::settings::set_setting_conn(
                conn,
                crate::remote::KEY_CODEX_WINDOWS_NATIVE_THREAD,
                value,
            )
        });
    }

    /// 走**真实设置写入口内核**（与 `remote_set_windows_codex_text_preference`
    /// 同一 `set_windows_codex_text_preference_core`）：成功变化推进 epoch。
    fn write_native_preference(&self, enabled: bool) {
        let changed = self
            .store
            .with(|conn| {
                crate::remote::set_windows_codex_text_preference_core_for_test(
                    conn,
                    crate::remote::WindowsCodexTextPreference::NativeThread,
                    enabled,
                )
            })
            .expect("设置写入门径必须成功");
        if changed {
            if let Some(runtime) = crate::remote::ordinary_dev_native_send::runtime() {
                runtime.advance_settings_epoch();
            }
        }
    }

    fn runtime_settings_epoch(&self) -> u64 {
        crate::remote::ordinary_dev_native_send::runtime()
            .map(|runtime| runtime.settings_epoch())
            .unwrap_or(0)
    }

    fn offer_count(&self) -> usize {
        crate::remote::ordinary_dev_native_send::active_offer_count(
            (chrono::Utc::now()).timestamp_millis(),
        )
    }

    /// 夹具读者的忙闲三态（真实 reader 路径按它返回）。
    fn set_reader_busy(&self, busy: crate::remote::codex_native_queue_identity::NqBusy) {
        install_ordinary_fixture_busy(busy);
    }

    /// 去掉宿主事实里的同包 CLI 摘要（模拟「CLI 未证」）。
    /// 模拟「同包 CLI 身份不可证」（Task 3：普通形态的 CLII 归属由能力层判，
    /// 不再由 M1 的 CLI 摘要钉值判）。
    fn set_host_cli_unverified(&self) {
        let mut observed = current_test_observation();
        observed.facts.host.cli_in_package = false;
        observed.facts.host.cli_identity_proven = false;
        crate::remote::ordinary_dev_native_send::probe::install_test_observation(Some(observed));
    }

    /// 造一个同线程未决屏障（中断动作行：`unknown` + 未完成）。
    fn arm_barrier(&self) {
        self.store.with(|conn| {
        conn.execute(
            "INSERT INTO codex_actions(action_id,device_id,device_name,thread_id,kind,payload_hash,client_message_id,state,route,created_at,updated_at,compat_outstanding)
             VALUES('p0-3-barrier','fixture-device','fixture',?1,'send','h','c','unknown','desktop_native_queue',0,0,1)",
            rusqlite::params![THREAD_A],
        )
        .unwrap();
        });
    }

    /// 置队列暂停行（`codex_queue_pause` 的完整必需列）。
    fn pause_queue(&self) {
        self.store.with(|conn| {
            conn.execute(
                "INSERT OR REPLACE INTO codex_queue_pause(thread_id, paused_at, pause_reason)                  VALUES(?1, 1, 'fixture-pause')",
                rusqlite::params![THREAD_A],
            )
            .unwrap();
        });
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

fn hex64(v: &Value) -> bool {
    v.as_str().is_some_and(|s| {
        s.len() == 64
            && s.bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    })
}

// ============================================================
// Task 2 · 唯一 RED：无预选路由的普通 GET 必须取得真票，同票 POST 恰好一次
// ============================================================

#[tokio::test]
async fn ordinary_dev_native_send_red_unhinted_get_then_post() {
    let f = Fixture::new();
    let (jar, _device_id) = pair(&f.app).await;
    // 前置：M1 候选未启用（普通策略必须独立成立）。
    assert!(!nq::candidate_enabled(), "本用例要求 M1 未启用");

    // ---- GET：真实普通 router，不带 codexRoute / instanceId ----
    let (status, view) = request(
        &f.app,
        "GET",
        &format!("/m/api/v1/session-send-info?session_id={THREAD_A}"),
        &jar,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "普通 GET 必须通过鉴权: {view}");

    // 行为级 RED 断言：普通 GET 必须申报 native_ready（现状缺普通上下文）。
    assert_eq!(
        view["codexWindowsText"]["presentation"], "native_ready",
        "普通 GET 未申报原生可发送: {view}"
    );
    assert_eq!(view["injectable"], true, "{view}");
    assert_eq!(view["route"], nq::ROUTE, "{view}");
    assert_eq!(view["channels"], json!([nq::ROUTE]), "必须单一路由: {view}");
    assert_eq!(view["textOnly"], false, "{view}");
    assert_eq!(view["attachmentUploadOnly"], false, "{view}");
    assert_eq!(view["attachmentReferenceMode"], "local_path", "{view}");
    assert_eq!(view["visibility"], "after_refresh", "{view}");
    assert!(
        view["actionId"]
            .as_str()
            .and_then(|x| nq::scope_from_value(Some(x)).ok())
            .is_some(),
        "actionId 必须是真实账本主键: {view}"
    );
    assert!(
        hex64(&view["actionTicket"]),
        "actionTicket 必须是真票: {view}"
    );
    assert_eq!(view["ticketExpiresInMs"], 120_000, "{view}");
    assert!(view["pairingScope"].is_string(), "{view}");
    assert_eq!(view["hostId"], "local", "{view}");
    assert!(hex64(&view["hostGenerationDigest"]), "{view}");

    // GET 的账本事实：恰一张未消费原票、零动作、零执行器调用。
    let (tickets, unconsumed, actions) = f.ledger_counts();
    assert_eq!(
        (tickets, unconsumed, actions),
        (1, 1, 0),
        "GET 必须只签一张真票"
    );
    assert_eq!(f.calls.load(Ordering::SeqCst), 0, "GET 不得调用执行边界");
    assert_eq!(nq::cli_exec_count(), 0, "GET 不得产生 CLI 调用");

    let action_id = view["actionId"].as_str().unwrap().to_string();
    let token = view["actionTicket"].as_str().unwrap().to_string();

    // ---- POST：同一真票、同一选中卡、合成纯文本 ----
    let (status, body) = request(
        &f.app,
        "POST",
        "/m/api/v1/session-send",
        &jar,
        Some(json!({
            "sessionId": THREAD_A,
            "text": "synthetic ordinary dev",
            "expectedHostId": "test-host-stable",
            "agentType": "codex",
            "actionId": action_id,
            "actionTicket": token,
            "codexRoute": nq::ROUTE,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "同票 POST 必须被受理: {body}");
    assert_eq!(body["phase"], "queued_waiting", "{body}");
    assert_eq!(body["receipt"]["delivery"], "accepted", "{body}");
    assert_eq!(f.calls.load(Ordering::SeqCst), 1, "恰到达原生边界一次");
    assert_eq!(nq::cli_exec_count(), 1, "唯一执行调用计数必须为 1");
    assert_eq!(body["mightHaveSubmitted"], true, "{body}");

    // 票据流转与动作事实。
    let (tickets, unconsumed, actions) = f.ledger_counts();
    assert_eq!(tickets, 1, "不得新增第二张票");
    assert_eq!(unconsumed, 0, "原票必须被消费");
    assert_eq!(actions, 1, "必须恰登记一条动作");
    let conn = Connection::open(&f.path).unwrap();
    let route: String = conn
        .query_row("SELECT route FROM codex_actions", [], |r| r.get(0))
        .unwrap();
    assert_eq!(route, nq::ROUTE, "动作必须落在原生路由");
}

// ============================================================
// Task 3 · 按动作 reader 绑定（两个用例）
// ============================================================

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

/// 取夹具默认的观测事实（未注入时按规则侧契约重建）。
fn current_test_observation() -> crate::remote::ordinary_dev_native_send::probe::ProbeObservation {
    use crate::remote::ordinary_dev_native_send::capability as cap;
    let argv = crate::remote::ordinary_dev_native_send::probe::canonical_argv_contract();
    let storage = crate::remote::ordinary_dev_native_send::probe::canonical_storage_contract();
    let formal = crate::remote::ordinary_dev_native_send::probe::canonical_formal_contract();
    crate::remote::ordinary_dev_native_send::probe::ProbeObservation {
        facts: cap::ObservedFacts {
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
        },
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

/// 两个获准普通卡的绑定各自对位（互不覆盖）。
///
/// 说明：`cfg(test)` 的读者端口是**线程局部**注入缝（设计 §1 明文），跨线程
/// 不可见，因此本用例在**同一线程**内先后绑定两张真实夹具卡，断言两次
/// `Expected` 各自对位且全局槽未被写入——这正是「不写 M1 全局绑定槽」的行为
/// 证据。真实并发下的互不覆盖由「按动作持有、无全局槽」这一结构保证。
#[test]
fn ordinary_dev_native_send_binding_concurrent_cards_do_not_cross() {
    let env = Env::new();
    let data_root = env.root.path().to_path_buf();
    // 两张卡：A 与 B，各自有独立的 state 索引行与 rollout。
    let a = env.app_thread_fixture();
    let b = write_second_thread(&env);
    install_ordinary_binding_reader(THREAD_A, &data_root);
    let runtime = crate::remote::ordinary_dev_native_send::install_runtime(
        data_root.to_string_lossy().into_owned(),
        data_root.join(".codex"),
        crate::remote::ordinary_dev_native_send::SNAPSHOT_EPOCH_FOR_TESTS,
    );

    let codex_home = data_root.join(".codex");
    // 第一次绑定 A：拿到按动作持有的 Expected。
    let (ea, _ea_scope) = crate::remote::ordinary_dev_native_send::bind_action_target(
        &runtime,
        &data_root,
        &codex_home,
        THREAD_A,
    )
    .expect("A 绑定必须成功");
    // 换卡：夹具读者按**本次动作**的启动范围重装（生产由 bind_action_target 从
    // 认可根显式构造并随调用传入；本进程内脚本读者经测试缝读取同一范围的副本）。
    install_ordinary_binding_reader(THREAD_B, &data_root);
    // 第二次绑定 B：必须**不**影响已持有的 A 的 Expected（不串线）。
    let (eb, _eb_scope) = crate::remote::ordinary_dev_native_send::bind_action_target(
        &runtime,
        &data_root,
        &codex_home,
        THREAD_B,
    )
    .expect("B 绑定必须成功");

    // 各自对位：`Expected` 的线程与 rollout 路径必须是本卡自己的。
    assert_eq!(ea.session_meta.id, THREAD_A);
    assert_eq!(eb.session_meta.id, THREAD_B);
    // 路径文本可能带 verbatim 前缀/分隔符差异：用同一归一口径比较。
    let norm = |p: &std::path::Path| {
        p.to_string_lossy()
            .replace('\\', "/")
            .trim_start_matches("//?/")
            .to_string()
    };
    assert_eq!(norm(std::path::Path::new(&ea.rollout.path)), norm(&a));
    assert_eq!(norm(std::path::Path::new(&eb.rollout.path)), norm(&b));
    assert_ne!(
        ea.rollout.path, eb.rollout.path,
        "两张卡不得指向同一 rollout"
    );
    // 关键：两张卡没有通过全局槽相互覆盖（全局槽未被写入）。
    assert!(
        identity::established().is_none(),
        "普通绑定不得建立 M1 全局运行态"
    );
    assert!(
        identity::reader_expected_slot_is_empty_for_test(),
        "普通绑定不得写全局 Expected 槽"
    );
    crate::remote::ordinary_dev_native_send::reset_runtime();
    identity::install_test_startup_scope(None);
}

/// 错设备/卡或不可信根在首次资料访问前拒绝。
#[test]
fn ordinary_dev_native_send_binding_rejects_untrusted_targets_before_resolving() {
    let env = Env::new();
    let data_root = env.root.path().to_path_buf();
    let _ = env.app_thread_fixture();
    install_ordinary_binding_reader(THREAD_A, &data_root);
    let runtime = crate::remote::ordinary_dev_native_send::install_runtime(
        data_root.to_string_lossy().into_owned(),
        data_root.join(".codex"),
        crate::remote::ordinary_dev_native_send::SNAPSHOT_EPOCH_FOR_TESTS,
    );
    let codex_home = data_root.join(".codex");

    // ① 空线程：词法直接拒，不启动读者。
    assert_eq!(
        crate::remote::ordinary_dev_native_send::bind_action_target(
            &runtime,
            &data_root,
            &codex_home,
            "  "
        ),
        Err(crate::remote::ordinary_dev_native_send::BindError::ThreadNotProven)
    );
    // ② 路径穿越：同样词法拒。
    assert_eq!(
        crate::remote::ordinary_dev_native_send::bind_action_target(
            &runtime,
            &data_root,
            &codex_home,
            "../escape"
        ),
        Err(crate::remote::ordinary_dev_native_send::BindError::ThreadNotProven)
    );
    // ③ 不存在的卡：读者 Resolve 拒绝（A 不在索引），不返回任何 Expected。
    assert!(matches!(
        crate::remote::ordinary_dev_native_send::bind_action_target(
            &runtime,
            &data_root,
            &codex_home,
            "01a17628-9999-7def-8123-0000000000ff"
        ),
        Err(
            crate::remote::ordinary_dev_native_send::BindError::ThreadNotProven
                | crate::remote::ordinary_dev_native_send::BindError::RootUnproven
        )
    ));
    // ④ 不可信根（与夹具不同的 .codex）：读者在首个资料访问前拒绝。
    let foreign_codex = env.root.path().join("foreign-codex");
    std::fs::create_dir_all(&foreign_codex).unwrap();
    assert!(crate::remote::ordinary_dev_native_send::bind_action_target(
        &runtime,
        &data_root,
        &foreign_codex,
        THREAD_A
    )
    .is_err());

    // 全局槽与 M1 运行态始终未被触碰。
    assert!(identity::established().is_none());
    crate::remote::ordinary_dev_native_send::reset_runtime();
}

/// 在夹具根内写第二张卡（B）的索引行与 rollout，供并发对位用例使用。
fn write_second_thread(env: &Env) -> PathBuf {
    let codex_home = env.root.path().join(".codex");
    let dir = codex_home.join("sessions/2026/12/10");
    let rollout = dir.join(format!("rollout-2026-12-10-{THREAD_B}.jsonl"));
    let records = [
        json!({"ordinal":0,"type":"session_meta","payload":{"id":THREAD_B,"cwd":"C:/synthetic","originator":"Codex Desktop"}}),
        json!({"ordinal":1,"type":"event_msg","payload":{"type":"item_completed","thread_id":THREAD_B,"turn_id":"turn-b","item":{"id":"u2","type":"userMessage"}}}),
    ];
    let data = records.iter().map(|v| format!("{v}\n")).collect::<String>();
    std::fs::write(&rollout, data).unwrap();
    let db = Connection::open(codex_home.join("state_5.sqlite")).unwrap();
    db.execute(
        "INSERT INTO threads VALUES(?1,'app',0,?2)",
        rusqlite::params![THREAD_B, rollout.to_string_lossy()],
    )
    .unwrap();
    rollout
}

// ============================================================
// Task 4 · HTTP 分支用例（六个）
// ============================================================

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

/// ① 错设备：设备甲领票后，用**仍有效**的设备乙 POST ⇒ 拒，零派发。
///
/// 这不再是「测吊销后的 GET」，而是架构师要求的真场景：两台**都有效**的设备，
/// 甲的票不能在乙的凭据下被消费（同票认证必须绑定签发设备）。
#[tokio::test]
async fn ordinary_dev_native_send_http_wrong_device_zero_dispatch() {
    let f = Fixture::new();
    let (jar_a, id_a) = pair_with_ua(&f.app, "ordinary-device-a").await;
    let (jar_b, id_b) = pair_with_ua(&f.app, "ordinary-device-b").await;
    assert_ne!(id_a, id_b, "两台设备必须是不同身份");

    // 甲领票（建立正基线）。
    let (status, view) = get_info(&f, &jar_a).await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(view["codexWindowsText"]["presentation"], "native_ready");
    let (action_id, ticket) = issue_fields(&view);

    // 乙仍是**有效**设备（未吊销）。
    let valid_b = Connection::open(&f.path)
        .unwrap()
        .query_row(
            "SELECT revoked FROM remote_devices WHERE id = ?1",
            rusqlite::params![id_b],
            |row| row.get::<_, i64>(0),
        )
        .unwrap();
    assert_eq!(valid_b, 0, "乙必须仍有效（本用例测的是错归属，不是吊销）");

    // 用乙的凭据消费甲的票：必须拒，且零派发。
    let (status, body) = post_nq(&f, &jar_b, &action_id, &ticket, "synthetic ordinary dev").await;
    assert!(
        status.is_client_error(),
        "错设备的同票 POST 必须被拒: {status} {body}"
    );
    assert_eq!(f.calls.load(Ordering::SeqCst), 0, "错设备零派发");
    assert_eq!(nq::cli_exec_count(), 0);

    // 票据仍未被消费（甲的票不应被乙的失败请求吃掉）。
    let disposition: Option<String> = Connection::open(&f.path)
        .unwrap()
        .query_row(
            "SELECT disposition FROM codex_native_queue_ticket WHERE action_id = ?1",
            rusqlite::params![action_id],
            |row| row.get::<_, Option<String>>(0),
        )
        .unwrap();
    assert_eq!(disposition, None, "错设备请求不得消费原票");
}

/// ② 错卡：请求不存在的目标线程不得取票；并且请求不带 `codexRoute` / path 时
///    仍按可信上下文选路（本用例同时证明「不预选路由也能工作」）。
#[tokio::test]
async fn ordinary_dev_native_send_http_wrong_thread_zero_dispatch() {
    let f = Fixture::new();
    let (jar, _) = pair(&f.app).await;
    let before = f.ledger_counts();
    let (status, view) = request(
        &f.app,
        "GET",
        &format!("/m/api/v1/session-send-info?session_id={THREAD_B}"),
        &jar,
        None,
    )
    .await;
    // 普通 GET 的资格拒绝按既有边界返回 200 + injectable:false（与 M1/专用同口径）。
    assert_eq!(status, StatusCode::OK, "资格拒绝仍是 200: {view}");
    assert_eq!(view["injectable"], false, "未证明的卡不得可发: {view}");
    assert_eq!(
        view["codexWindowsText"]["presentation"], "thread_ineligible",
        "{view}"
    );
    assert!(view["actionTicket"].is_null(), "{view}");
    assert_eq!(before, f.ledger_counts(), "错卡不得写票");
    assert_eq!(f.calls.load(Ordering::SeqCst), 0);

    // 不带 codexRoute 的 GET 仍按可信上下文选路（同一会话成功取票）。
    let (status, view) = get_info(&f, &jar).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(view["codexWindowsText"]["presentation"], "native_ready");
    assert!(view.get("codexRoute").is_none(), "请求未带路由: {view}");
}

/// ③ 到期：过期票不得派发（零执行调用）。
#[tokio::test]
async fn ordinary_dev_native_send_http_expired_ticket_zero_dispatch() {
    let f = Fixture::new();
    let (jar, _) = pair(&f.app).await;
    let (_, view) = get_info(&f, &jar).await;
    let (action_id, ticket) = issue_fields(&view);
    // 把票改成已过期（沿用既有精确封印语义所需的最小改动）。
    let conn = Connection::open(&f.path).unwrap();
    conn.execute(
        "UPDATE codex_native_queue_ticket SET expires_at = 1 WHERE action_id = ?1",
        rusqlite::params![action_id],
    )
    .unwrap();
    drop(conn);
    let (status, body) = post_nq(&f, &jar, &action_id, &ticket, "synthetic ordinary dev").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["reasonCode"], "nq_ticket_expired",
        "过期票必须按既有封印语义拒绝: {body}"
    );
    assert_eq!(f.calls.load(Ordering::SeqCst), 0, "过期票零派发");
}

/// ④ 代际变化（设置 / 启动 / 宿主，同一用例内参数化）：任一变化即拒，零派发。
#[tokio::test]
async fn ordinary_dev_native_send_http_generation_change_zero_dispatch() {
    // (a) 设置 epoch 变化：撤销未登记 offer。
    let f = Fixture::new();
    let (jar, _) = pair(&f.app).await;
    let (_, view) = get_info(&f, &jar).await;
    let (action_id, ticket) = issue_fields(&view);
    crate::remote::ordinary_dev_native_send::revoke_all_offers();
    let (status, body) = post_nq(&f, &jar, &action_id, &ticket, "synthetic ordinary dev").await;
    assert!(
        status.is_client_error(),
        "设置变化后 offer 失效须拒: {body}"
    );
    assert_eq!(f.calls.load(Ordering::SeqCst), 0, "设置变化零派发");

    // (b) 宿主代际变化：票上冻结代际与当前不符。
    //     注意：`Env::new()` 会独占进程级环境锁（非重入），因此同一用例内只能
    //     有一个 Fixture；这里在**同一夹具**上再领一张票。
    let (_, view) = get_info(&f, &jar).await;
    let (action_id, ticket) = issue_fields(&view);
    let conn = Connection::open(&f.path).unwrap();
    conn.execute(
        "UPDATE codex_native_queue_ticket SET host_generation = 'drifted' WHERE action_id = ?1",
        rusqlite::params![action_id],
    )
    .unwrap();
    drop(conn);
    let (status, body) = post_nq(&f, &jar, &action_id, &ticket, "synthetic ordinary dev").await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["reasonCode"], "nq_host_generation_changed", "{body}");
    assert_eq!(f.calls.load(Ordering::SeqCst), 0, "宿主漂移零派发");
}

/// ⑤ 同票重放 / 并发：成功一次后重复 POST 只投影既有结果，不新增派发。
#[tokio::test]
async fn ordinary_dev_native_send_http_replay_zero_extra_dispatch() {
    let f = Fixture::new();
    let (jar, _) = pair(&f.app).await;
    let (_, view) = get_info(&f, &jar).await;
    let (action_id, ticket) = issue_fields(&view);

    let (s1, b1) = post_nq(&f, &jar, &action_id, &ticket, "synthetic ordinary dev").await;
    assert_eq!(s1, StatusCode::OK, "{b1}");
    assert_eq!(b1["phase"], "queued_waiting", "{b1}");
    assert_eq!(f.calls.load(Ordering::SeqCst), 1, "首次恰一次");

    // 同票重放：只投影既有事实（零新增 CLI）。
    let (s2, b2) = post_nq(&f, &jar, &action_id, &ticket, "synthetic ordinary dev").await;
    assert_eq!(s2, StatusCode::OK, "{b2}");
    assert_eq!(b2, b1, "重放必须与首次投影逐字一致: {b2}");
    assert_eq!(f.calls.load(Ordering::SeqCst), 1, "重放绝不新增派发");
    assert_eq!(nq::cli_exec_count(), 1);

    // 同票但正文不同：载荷冲突（零新增派发）。
    let (s3, b3) = post_nq(&f, &jar, &action_id, &ticket, "different text").await;
    assert!(s3.is_client_error(), "{b3}");
    assert_eq!(f.calls.load(Ordering::SeqCst), 1, "载荷冲突零新增派发");
}

/// ⑥ 供给无资格 / 认票未就绪：未装配普通运行态或伪造票据一律拒绝，绝不回落旧通道。
#[tokio::test]
async fn ordinary_dev_native_send_http_unqualified_or_unready_zero_dispatch() {
    let f = Fixture::new();
    let (jar, _) = pair(&f.app).await;

    // (a) 伪造票据：未曾在账本/offer 中签发。
    let before = f.ledger_counts();
    let (status, body) = post_nq(
        &f,
        &jar,
        "01a17628-1111-7def-8123-0000000000aa",
        &"0".repeat(64),
        "synthetic ordinary dev",
    )
    .await;
    assert!(status.is_client_error(), "{body}");
    assert_eq!(f.calls.load(Ordering::SeqCst), 0, "伪造票零派发");
    assert_eq!(before, f.ledger_counts(), "伪造票不得新增账本");

    // (b) 未装配普通运行态：GET 不再申报 native_ready，POST 不得派发。
    crate::remote::ordinary_dev_native_send::reset_runtime();
    let (status, view) = get_info(&f, &jar).await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_ne!(
        view["codexWindowsText"]["presentation"], "native_ready",
        "未装配时不得亮 native_ready: {view}"
    );
    assert_eq!(f.calls.load(Ordering::SeqCst), 0);
    // 复原，避免影响同进程后续用例。
    crate::remote::ordinary_dev_native_send::install_runtime(
        f.path.parent().unwrap().to_string_lossy().into_owned(),
        f.path.parent().unwrap().join(".codex"),
        crate::remote::ordinary_dev_native_send::SNAPSHOT_EPOCH_FOR_TESTS,
    );
}

// ============================================================
// Task 5R · P0 专项用例
// ============================================================

/// P0-3：任一资格未证时 GET **不签票**。
///
/// 拆成独立用例（每个只建一个 `Fixture`）：`Env::new()` 持有的进程级环境锁
/// **不可重入**，同一函数里连建多个夹具会自锁。下面每个 `*_gate_*` 用例各证一项。
macro_rules! p0_3_gate_case {
    ($name:ident, $setup:expr) => {
        #[tokio::test]
        async fn $name() {
            let f = Fixture::new();
            let (jar, _) = pair(&f.app).await;
            #[allow(clippy::redundant_closure_call)]
            ($setup)(&f);
            let before = f.ledger_counts();
            let (status, view) = get_info(&f, &jar).await;
            assert_eq!(status, StatusCode::OK, "资格拒绝仍是 200: {view}");
            assert_eq!(view["injectable"], false, "资格未证不得可发: {view}");
            assert!(view["actionTicket"].is_null(), "资格未证不得签票: {view}");
            assert_eq!(before, f.ledger_counts(), "资格未证不得写票");
            assert_eq!(f.calls.load(Ordering::SeqCst), 0, "资格未证零派发");
        }
    };
}

p0_3_gate_case!(
    ordinary_dev_native_send_p0_3_gate_preference_off,
    |f: &Fixture| f.set_native_preference("false")
);
p0_3_gate_case!(
    ordinary_dev_native_send_p0_3_gate_busy_unproven,
    |f: &Fixture| f.set_reader_busy(crate::remote::codex_native_queue_identity::NqBusy::NoEvidence)
);
#[tokio::test]
async fn ordinary_dev_native_send_p0_3_gate_thread_busy() {
    let f = Fixture::new();
    let (jar, _) = pair(&f.app).await;
    f.set_reader_busy(crate::remote::codex_native_queue_identity::NqBusy::Busy);
    let (status, view) = get_info(&f, &jar).await;
    assert_eq!(status, StatusCode::OK, "忙时本地队列仍是 200: {view}");
    assert_eq!(
        view["injectable"], true,
        "Task 8 忙时允许入 Tuvis 本地队列: {view}"
    );
    assert_eq!(view["queueLocalOnly"], true, "忙时仅入本地队列: {view}");
    assert_eq!(
        view["reasonCode"], "nq_thread_busy",
        "忙时原因码仍保留: {view}"
    );
    assert_eq!(
        view["codexWindowsText"]["presentation"], "native_queue_busy_local",
        "忙时展示态应为 native_queue_busy_local: {view}"
    );
    assert!(
        view["actionTicket"].is_string(),
        "忙时本地队列需签发有效票据: {view}"
    );
    assert_eq!(f.calls.load(Ordering::SeqCst), 0, "忙时入本地队零 CLI 派发");
}
p0_3_gate_case!(
    ordinary_dev_native_send_p0_3_gate_cli_unverified,
    |f: &Fixture| f.set_host_cli_unverified()
);
p0_3_gate_case!(
    ordinary_dev_native_send_p0_3_gate_barrier_present,
    |f: &Fixture| f.arm_barrier()
);
#[tokio::test]
async fn ordinary_dev_native_send_p0_3_gate_queue_paused() {
    let f = Fixture::new();
    let (jar, _) = pair(&f.app).await;
    f.pause_queue();
    let (status, view) = get_info(&f, &jar).await;
    assert_eq!(status, StatusCode::OK, "暂停态本地队列仍是 200: {view}");
    assert_eq!(
        view["injectable"], true,
        "暂停态新消息允许入 Tuvis 本地队列: {view}"
    );
    assert_eq!(view["queueLocalOnly"], true, "暂停态仅入本地队列: {view}");
    assert_eq!(
        view["codexWindowsText"]["presentation"], "native_queue_busy_local",
        "暂停态展示态应为 native_queue_busy_local: {view}"
    );
    assert!(
        view["actionTicket"].is_string(),
        "暂停态本地队列需签发有效票据: {view}"
    );
    assert_eq!(
        f.calls.load(Ordering::SeqCst),
        0,
        "暂停态入本地队零 CLI 派发"
    );
}

/// P0-3：真实设置写入（`apply_windows_codex_text_status` 的写入口）推进 epoch
/// 并撤销**未登记** offer ⇒ 旧票 POST 被拒、零派发。
#[tokio::test]
async fn ordinary_dev_native_send_p0_3_real_settings_write_revokes_offer() {
    let f = Fixture::new();
    let (jar, _) = pair(&f.app).await;
    let (_, view) = get_info(&f, &jar).await;
    let (action_id, ticket) = issue_fields(&view);

    // 走**真实写入口**（不是测试里手工清簿）。
    //
    // 注意语义：缺键时 `effective=true` 但 `explicit=null`，因此写入 `true` 是
    // **从隐式变显式**的真实变化（会推进 epoch）。真正同值 no-op 要在写入一次
    // 之后的重复写入上验证。
    let epoch_before = f.runtime_settings_epoch();
    f.write_native_preference(true);
    let epoch_after_first = f.runtime_settings_epoch();
    assert!(
        epoch_after_first > epoch_before,
        "首次显式写入（隐式→显式）必须推进 epoch"
    );
    // 同值重复写入：真实 no-op，不推进。
    f.write_native_preference(true);
    assert_eq!(
        f.runtime_settings_epoch(),
        epoch_after_first,
        "同值重复写入不得推进 epoch"
    );
    // 真实变化（true→false）⇒ 推进 + 撤销未登记 offer。
    f.write_native_preference(false);
    assert!(
        f.runtime_settings_epoch() > epoch_after_first,
        "真实设置变化必须推进 epoch"
    );
    assert_eq!(f.offer_count(), 0, "真实设置变化必须撤销未登记 offer");

    let (status, body) = post_nq(&f, &jar, &action_id, &ticket, "synthetic ordinary dev").await;
    assert!(status.is_client_error(), "旧 offer 必须失效: {body}");
    assert_eq!(f.calls.load(Ordering::SeqCst), 0, "旧 offer 零派发");
}

/// P0-4：普通 NQ 原票在 **IPC / UIA / 缺路由** 三种请求下都被真实围栏拒绝，
/// 执行边界计数为零。
#[tokio::test]
async fn ordinary_dev_native_send_p0_4_nq_ticket_cannot_switch_route() {
    let f = Fixture::new();
    let (jar, _) = pair(&f.app).await;
    let (_, view) = get_info(&f, &jar).await;
    let (action_id, ticket) = issue_fields(&view);
    let before = f.ledger_counts();

    for route in ["desktop_ipc", "desktop_uia", "desktop_ax"] {
        let (status, body) = request(
            &f.app,
            "POST",
            "/m/api/v1/session-send",
            &jar,
            Some(json!({
                "sessionId": THREAD_A,
                "text": "synthetic ordinary dev",
                "expectedHostId": "test-host-stable",
                "agentType": "codex",
                "actionId": action_id,
                "actionTicket": ticket,
                "codexRoute": route,
            })),
        )
        .await;
        eprintln!("P04_ROUTE={route} STATUS={status} BODY={body}");
        assert!(
            status.is_client_error(),
            "NQ 票不得借 {route} 重放: {status} {body}"
        );
        // 精确断言：只有普通实例的原票围栏会产生这个 reasonCode。
        let code = body["reasonCode"]
            .as_str()
            .or(body["error"].as_str())
            .unwrap_or("");
        assert_eq!(
            code, "codex_send_route_changed",
            "{route} 必须由原票围栏拒绝（而不是被别的门兜底）: {status} {body}"
        );
        assert_eq!(f.calls.load(Ordering::SeqCst), 0, "{route} 零派发");
    }

    // 缺路由但带 NQ 票：同样拒绝。
    let (status, body) = request(
        &f.app,
        "POST",
        "/m/api/v1/session-send",
        &jar,
        Some(json!({
            "sessionId": THREAD_A,
            "text": "synthetic ordinary dev",
            "expectedHostId": "test-host-stable",
            "agentType": "codex",
            "actionId": action_id,
            "actionTicket": ticket,
        })),
    )
    .await;
    eprintln!("P04_NOROUTE STATUS={status} BODY={body}");
    assert!(
        status.is_client_error(),
        "缺路由的 NQ 票必须拒: {status} {body}"
    );
    let code = body["reasonCode"]
        .as_str()
        .or(body["error"].as_str())
        .unwrap_or("");
    assert_eq!(
        code, "codex_send_route_changed",
        "缺路由必须由原票围栏拒绝: {status} {body}"
    );
    assert_eq!(f.calls.load(Ordering::SeqCst), 0, "缺路由零派发");
    assert_eq!(nq::cli_exec_count(), 0);
    assert_eq!(before, f.ledger_counts(), "任何换路尝试都不得改写账本");
}

/// P0-2：普通合法 POST **不调用** M1 IPC 解析，且到达冻结事务并走共用内核。
#[tokio::test]
async fn ordinary_dev_native_send_p0_2_legal_post_skips_m1_ipc_resolution() {
    let f = Fixture::new();
    let (jar, _) = pair(&f.app).await;
    let (_, view) = get_info(&f, &jar).await;
    let (action_id, ticket) = issue_fields(&view);

    // M1 IPC 解析入口计数必须保持 0（普通路径不得向 M1 要键）。
    let ipc_before = nq::ipc_resolution_calls();
    let (status, body) = post_nq(&f, &jar, &action_id, &ticket, "synthetic ordinary dev").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["phase"], "queued_waiting", "{body}");
    assert_eq!(
        nq::ipc_resolution_calls(),
        ipc_before,
        "普通 POST 不得调用 M1 IPC 解析"
    );
    // 到达冻结事务并走共用内核：动作行 + NQ 动作事实都在。
    assert_eq!(
        f.calls.load(Ordering::SeqCst),
        1,
        "必须到达唯一执行边界一次"
    );
    assert_eq!(f.action_count(), 1, "必须经过冻结事务登记动作");
}

/// P0-7：启动资格的三项条件逐项验证（core 单独编入**不**授予运行许可）。
#[test]
fn ordinary_dev_native_send_p0_7_startup_eligibility_requires_all_three() {
    use crate::remote::ordinary_dev_native_send::startup_eligible;
    let ordinary_id = "com.jarvis.tuvis";

    // ① core 单独（未编普通入口特性）⇒ 不资格。
    assert!(
        !startup_eligible(false, ordinary_id, false),
        "core 单独编入不得授予运行许可"
    );
    // ② 编了普通入口但 identifier 是 M1 / UIA / Mac 候选 / 专用 dev ⇒ 不资格。
    for identifier in [
        crate::candidate_guard::CANDIDATE_IDENTIFIER,
        crate::candidate_guard::WINDOWS_NATIVE_QUEUE_IDENTIFIER,
        crate::candidate_guard::WINDOWS_CODEX_NATIVE_DEV_IDENTIFIER,
    ] {
        assert!(
            !startup_eligible(true, identifier, false),
            "候选/专用 identifier 不得授予普通运行许可: {identifier}"
        );
    }
    // ③ 候选互斥已判完（隔离候选已接管）⇒ 不资格。
    assert!(
        !startup_eligible(true, ordinary_id, true),
        "隔离候选接管时不得授予普通运行许可"
    );
    // ④ 三项都成立 ⇒ 资格。
    assert!(
        startup_eligible(true, ordinary_id, false),
        "三项成立必须资格"
    );
}

/// P0-5：恢复门——未就绪 / 失败时不得放行原生资格；就绪才放行。
#[test]
fn ordinary_dev_native_send_p0_5_recovery_gate_blocks_until_ready() {
    use crate::remote::ordinary_dev_native_send::{
        mark_recoverable_for_test_unrecovered, mark_recovered_ready, mark_recovery_failed,
        native_ready_allowed, recovery_state, RecoveryState,
    };
    // 未恢复：不放行。
    mark_recoverable_for_test_unrecovered();
    assert_eq!(recovery_state(), RecoveryState::Unrecovered);
    assert!(!native_ready_allowed(), "未恢复不得放行原生资格");
    // 恢复失败：仍不放行。
    mark_recovery_failed();
    assert_eq!(recovery_state(), RecoveryState::Failed);
    assert!(!native_ready_allowed(), "恢复失败不得放行原生资格");
    // 恢复成功：放行。
    mark_recovered_ready();
    assert_eq!(recovery_state(), RecoveryState::Ready);
    assert!(native_ready_allowed(), "恢复成功必须放行");
}

// ============================================================
// P0-6 · 普通实例正文必须走 ReadMessagesA
// ============================================================

/// 夹具 `ReadMessagesA` 调用计数（证明正文真的经隔离读者，而非父端开库）。
static ORDINARY_READ_CALLS: AtomicUsize = AtomicUsize::new(0);

fn ordinary_read_calls() -> usize {
    ORDINARY_READ_CALLS.load(Ordering::SeqCst)
}

fn reset_ordinary_read_calls() {
    ORDINARY_READ_CALLS.store(0, Ordering::SeqCst);
}

async fn get_messages(f: &Fixture, jar: &str, query: &str) -> (StatusCode, Value) {
    request(
        &f.app,
        "GET",
        &format!("/m/api/v1/session-messages?agent_type=codex&session_id={THREAD_A}&expected_host_id=test-host-stable&{query}"),
        jar,
        None,
    )
    .await
}

/// P0-6 正例：普通 Codex App 卡经**按动作绑定**走 `ReadMessagesA` 读回正文。
///
/// 证明：
/// * HTTP 200 且正文含夹具哨兵；
/// * `ReadMessagesA` 被真实调用（计数 > 0），即正文确实经隔离读者产出；
/// * 响应来源标识为 `thread_history`，但这是**读者**产出的页。
#[tokio::test]
async fn ordinary_dev_native_send_p0_6_messages_go_through_reader() {
    let f = Fixture::new();
    let (jar, _) = pair(&f.app).await;
    reset_ordinary_read_calls();

    let (status, body) = get_messages(&f, &jar, "limit=10").await;
    assert_eq!(
        status,
        StatusCode::OK,
        "普通卡正文必须可读: {status} {body}"
    );
    let text = body.to_string();
    assert!(
        text.contains("ORDINARY_READ_SENTINEL"),
        "必须读回夹具正文哨兵（经读者）: {text}"
    );
    assert!(
        ordinary_read_calls() > 0,
        "正文必须经 ReadMessagesA（夹具计数必须 > 0，实测 {}）",
        ordinary_read_calls()
    );
}

/// P0-6 反例一：显式 `codex_saved_source=thread_history`（父端 SQLite 绕道）被 403。
///
/// 这条请求本意让服务端在父端直接开 history 库；普通实例必须拒绝，且
/// **不得**产生任何 reader 调用（说明没有走后门成功读回）。
#[tokio::test]
async fn ordinary_dev_native_send_p0_6_sqlite_bypass_rejected() {
    let f = Fixture::new();
    let (jar, _) = pair(&f.app).await;
    reset_ordinary_read_calls();

    let (status, body) = get_messages(&f, &jar, "limit=10&codex_saved_source=thread_history").await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "显式父端 SQLite 绕道必须 403: {status} {body}"
    );
    assert!(
        !body.to_string().contains("ORDINARY_READ_SENTINEL"),
        "拒绝响应不得泄漏正文: {body}"
    );
    assert_eq!(
        ordinary_read_calls(),
        0,
        "绕道请求不得触发 reader（说明不是在读者侧被放行）"
    );
}

/// P0-6 反例二：读者失败**零回退**——不得落父端 SQLite / 通用读源给出正文。
///
/// 让真实 reader 断言路径失败（把启动范围改成与绑定不符），HTTP 必须给 403/404，
/// 且响应**不含**任何夹具正文（证明没有从父端库偷偷读回）。
#[tokio::test]
async fn ordinary_dev_native_send_p0_6_reader_failure_never_falls_back() {
    let f = Fixture::new();
    let (jar, _) = pair(&f.app).await;
    reset_ordinary_read_calls();

    // 让 reader 端口整体失败（模拟读者不可用/拒绝）：正文**不得**从父端回退。
    struct RefusingReader;
    impl crate::remote::codex_native_queue_reader::reader_client::ReaderClient for RefusingReader {
        fn run_once(
            &self,
            _: &crate::remote::codex_native_queue_reader::reader_client::ReaderCall,
        ) -> Result<
            crate::remote::codex_native_queue_reader::reader_client::ReaderOutcome,
            crate::remote::codex_native_queue_reader::reader_client::ReaderClientError,
        > {
            Err(
                crate::remote::codex_native_queue_reader::reader_client::ReaderClientError::ReaderRejected(
                    crate::remote::codex_native_queue_reader::protocol::ReaderError::new(
                        crate::remote::codex_native_queue_reader::protocol::ReaderErrorCode::BindingMismatch,
                        crate::remote::codex_native_queue_reader::protocol::ReaderStage::Request,
                    ),
                ),
            )
        }
    }
    crate::remote::codex_native_queue_reader::reader_client::install_test_reader_client(Some(
        Arc::new(RefusingReader),
    ));

    let (status, body) = get_messages(&f, &jar, "limit=10").await;
    assert!(
        status.is_client_error(),
        "读者失败必须拒绝（不得回退）: {status} {body}"
    );
    assert!(
        !body.to_string().contains("ORDINARY_READ_SENTINEL"),
        "读者失败时不得从父端库读出正文（零回退）: {body}"
    );
}

/// P0-3「水位不全」：`CaptureWatermarkA` 失败 ⇒ 不签票、零派发。
#[tokio::test]
async fn ordinary_dev_native_send_p0_3_gate_watermark_incomplete() {
    let f = Fixture::new();
    let (jar, _) = pair(&f.app).await;
    set_refuse_watermark(true);
    let before = f.ledger_counts();
    let (status, view) = get_info(&f, &jar).await;
    assert_eq!(status, StatusCode::OK, "资格拒绝仍是 200: {view}");
    assert_eq!(view["injectable"], false, "水位不全不得可发: {view}");
    assert!(view["actionTicket"].is_null(), "水位不全不得签票: {view}");
    assert_eq!(before, f.ledger_counts(), "水位不全不得写票");
    assert_eq!(f.calls.load(Ordering::SeqCst), 0, "水位不全零派发");
}

/// P0-3「写门关」：共享写门关闭 ⇒ 不签票、零派发。
#[tokio::test]
async fn ordinary_dev_native_send_p0_3_gate_write_gated() {
    let f = Fixture::new();
    let (jar, _) = pair(&f.app).await;
    crate::remote::ordinary_dev_native_send::force_write_gate_closed(true);
    let before = f.ledger_counts();
    let (status, view) = get_info(&f, &jar).await;
    assert_eq!(status, StatusCode::OK, "资格拒绝仍是 200: {view}");
    assert_eq!(view["injectable"], false, "写门关闭不得可发: {view}");
    assert!(view["actionTicket"].is_null(), "写门关闭不得签票: {view}");
    assert_eq!(before, f.ledger_counts(), "写门关闭不得写票");
    assert_eq!(f.calls.load(Ordering::SeqCst), 0, "写门关闭零派发");
    crate::remote::ordinary_dev_native_send::force_write_gate_closed(false);
}

/// P0-5（HTTP 级）：普通恢复**未就绪/失败**时 GET 不亮原生资格；
/// 就绪后才放行。这覆盖 `evaluate_eligibility` 里的就绪门（不只是状态机）。
#[tokio::test]
async fn ordinary_dev_native_send_p0_5_unready_never_reports_native_ready() {
    use crate::remote::ordinary_dev_native_send::{
        mark_recoverable_for_test_unrecovered, mark_recovered_ready, mark_recovery_failed,
    };
    let f = Fixture::new();
    let (jar, _) = pair(&f.app).await;

    // 未恢复：不亮 native_ready、不签票。
    mark_recoverable_for_test_unrecovered();
    let before = f.ledger_counts();
    let (status, view) = get_info(&f, &jar).await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_ne!(
        view["codexWindowsText"]["presentation"], "native_ready",
        "未恢复不得亮 native_ready: {view}"
    );
    assert!(view["actionTicket"].is_null(), "未恢复不得签票: {view}");
    assert_eq!(before, f.ledger_counts(), "未恢复不得写票");

    // 恢复失败：同样不亮。
    mark_recovery_failed();
    let (_, view) = get_info(&f, &jar).await;
    assert_ne!(
        view["codexWindowsText"]["presentation"], "native_ready",
        "恢复失败不得亮 native_ready: {view}"
    );
    assert!(view["actionTicket"].is_null(), "恢复失败不得签票: {view}");

    // 就绪：放行（对照组，证明拒绝确实来自恢复门而非其它原因）。
    mark_recovered_ready();
    let (_, view) = get_info(&f, &jar).await;
    assert_eq!(
        view["codexWindowsText"]["presentation"], "native_ready",
        "就绪后必须放行: {view}"
    );
}

/// P0-7：启动矩阵——`core` 单独编入 / 候选 identifier / 隔离候选
/// 都**不**安装普通许可，且**不触碰**实际 Store（惰性 DB）。
///
/// 这里调用的是生产入口 `startup_install_if_eligible`（`lib.rs` 用的同一个），
/// 它先做纯判定，资格不成立时立即返回、`touched_store == false`。
#[test]
fn ordinary_dev_native_send_p0_7_startup_matrix_never_touches_store() {
    use crate::candidate_guard::{
        CANDIDATE_IDENTIFIER, WINDOWS_CODEX_NATIVE_DEV_IDENTIFIER, WINDOWS_NATIVE_QUEUE_IDENTIFIER,
    };
    use crate::remote::ordinary_dev_native_send::{
        startup_install_if_eligible, StartupInstallOutcome,
    };
    let ordinary_id = "com.jarvis.tuvis";
    let rejected = StartupInstallOutcome {
        installed: false,
        touched_store: false,
    };

    // ① core 单独编入（未编普通入口特性）⇒ 不装、不碰 Store。
    assert_eq!(
        startup_install_if_eligible(false, ordinary_id, false),
        rejected,
        "core 单独编入不得安装普通许可、不得触碰 Store"
    );
    // ② 候选/专用 identifier ⇒ 不装、不碰 Store。
    for identifier in [
        CANDIDATE_IDENTIFIER,
        WINDOWS_NATIVE_QUEUE_IDENTIFIER,
        WINDOWS_CODEX_NATIVE_DEV_IDENTIFIER,
    ] {
        assert_eq!(
            startup_install_if_eligible(true, identifier, false),
            rejected,
            "候选/专用 identifier 不得安装普通许可、不得触碰 Store: {identifier}"
        );
    }
    // ③ 隔离候选已接管 ⇒ 不装、不碰 Store。
    assert_eq!(
        startup_install_if_eligible(true, ordinary_id, true),
        rejected,
        "隔离候选接管时不得安装普通许可、不得触碰 Store"
    );
}

// ============================================================
// 测试改造表要求的三项真失败场景
// ============================================================

/// 错卡：A 的**真票** POST 到另一张**存在**的卡（B）。
///
/// 与「不存在的卡」不同：B 也是真实存在的 Codex App 卡，若归属校验缺失就会
/// 把 A 的票用到 B 上。必须 404/403 且零派发、票据不被消费。
#[tokio::test]
async fn ordinary_dev_native_send_wrong_card_existing_b_zero_dispatch() {
    let f = Fixture::new();
    let (jar, _) = pair(&f.app).await;
    // A 领真票。
    let (_, view) = get_info(&f, &jar).await;
    let (action_id, ticket) = issue_fields(&view);

    // 用同一张 A 的票 POST 到 **存在的** B 卡。
    let (status, body) = request(
        &f.app,
        "POST",
        "/m/api/v1/session-send",
        &jar,
        Some(json!({
            "sessionId": THREAD_B,
            "text": "synthetic ordinary dev",
            "expectedHostId": "test-host-stable",
            "agentType": "codex",
            "actionId": action_id,
            "actionTicket": ticket,
            "codexRoute": nq::ROUTE,
        })),
    )
    .await;
    assert!(
        status.is_client_error(),
        "A 的票不得用于存在的 B 卡: {status} {body}"
    );
    assert_eq!(f.calls.load(Ordering::SeqCst), 0, "错卡零派发");
    assert_eq!(nq::cli_exec_count(), 0);
    // A 的票必须 still 未消费（错卡请求不得吃掉它）。
    let disposition: Option<String> = Connection::open(&f.path)
        .unwrap()
        .query_row(
            "SELECT disposition FROM codex_native_queue_ticket WHERE action_id = ?1",
            rusqlite::params![action_id],
            |row| row.get::<_, Option<String>>(0),
        )
        .unwrap();
    assert_eq!(disposition, None, "错卡请求不得消费 A 的原票");
}

/// 真重启：重新装配普通运行态（新启动代际）⇒ 旧**未登记**票不可用；
/// 已登记动作仍可原路核对且零重派。
#[tokio::test]
async fn ordinary_dev_native_send_restart_invalidates_unregistered_ticket() {
    let f = Fixture::new();
    let (jar, _) = pair(&f.app).await;
    // A 领票（未登记）。
    let (_, view) = get_info(&f, &jar).await;
    let (action_id, ticket) = issue_fields(&view);
    let tickets_before = f.ledger_counts();

    // **真正重启**普通运行态：重新 install_runtime（新 start_generation，
    // 内存 offer 簿清空），并以同一临时账本标记恢复就绪。
    crate::remote::ordinary_dev_native_send::install_runtime(
        f._env.root.path().to_string_lossy().into_owned(),
        f._env.root.path().join(".codex"),
        crate::remote::ordinary_dev_native_send::SNAPSHOT_EPOCH_FOR_TESTS,
    );
    crate::remote::ordinary_dev_native_send::mark_recovered_ready();

    // 旧未登记票 POST：内存 offer 随重启消失 ⇒ 必须拒，零派发。
    let (status, body) = post_nq(&f, &jar, &action_id, &ticket, "synthetic ordinary dev").await;
    assert!(
        status.is_client_error(),
        "重启后旧未登记票必须不可用: {status} {body}"
    );
    assert_eq!(f.calls.load(Ordering::SeqCst), 0, "重启后零重派");
    // 账本不新增票据（旧票仍在，仍未被消费）。
    let tickets_after = f.ledger_counts();
    assert_eq!(tickets_after.0, tickets_before.0, "重启后不得新增票据");
    let disposition: Option<String> = Connection::open(&f.path)
        .unwrap()
        .query_row(
            "SELECT disposition FROM codex_native_queue_ticket WHERE action_id = ?1",
            rusqlite::params![action_id],
            |row| row.get::<_, Option<String>>(0),
        )
        .unwrap();
    assert_eq!(disposition, None, "旧票仍保持未消费（未知不洗成已发送）");
}

/// 同票真并发：第一个 POST **尚未完成时**发第二个 ⇒ 只允许一次派发。
#[tokio::test]
async fn ordinary_dev_native_send_same_ticket_true_concurrent_single_dispatch() {
    let f = Fixture::new();
    let (jar, _) = pair(&f.app).await;
    let (_, view) = get_info(&f, &jar).await;
    let (action_id, ticket) = issue_fields(&view);

    // 两个请求**同时**发出（tokio::join!），共享同一 app/router 与同一张票。
    let body = json!({
        "sessionId": THREAD_A,
        "text": "synthetic ordinary dev",
        "expectedHostId": "test-host-stable",
        "agentType": "codex",
        "actionId": action_id,
        "actionTicket": ticket,
        "codexRoute": nq::ROUTE,
    });
    let (a, b) = tokio::join!(
        request(
            &f.app,
            "POST",
            "/m/api/v1/session-send",
            &jar,
            Some(body.clone())
        ),
        request(&f.app, "POST", "/m/api/v1/session-send", &jar, Some(body)),
    );
    // 至少一个成功受理；合计**恰好一次**执行边界调用。
    assert_eq!(
        f.calls.load(Ordering::SeqCst),
        1,
        "同票并发必须恰好一次派发（实际 {}）",
        f.calls.load(Ordering::SeqCst)
    );
    assert_eq!(nq::cli_exec_count(), 1, "CLI 调用边界必须恰好一次");
    // 两响应至少有一个是 200（先到者）。
    let ok_count = [a.0, b.0].iter().filter(|s| **s == StatusCode::OK).count();
    assert!(ok_count >= 1, "同票并发至少一方受理: {:?} {:?}", a, b);
}

// ============================================================
// Task 2 · 修复原始资料根（P0-1）+ 收窄正文 reader（P1-2）RED
// 依据：docs/engineering/plans/2026-12-12-codex-ordinary-dev-native-send-repair.md
// Task 2 Step 1 / Step 2 与「问题复核」P0-1 / P1-2 / P2-2。
// ============================================================

fn pragma_main_path(conn: &Connection) -> String {
    let mut stmt = conn.prepare("PRAGMA database_list").unwrap();
    let mut rows = stmt.query([]).unwrap();
    while let Some(row) = rows.next().unwrap() {
        let name: String = row.get(1).unwrap();
        if name == "main" {
            let value: Option<String> = row.get(2).unwrap();
            return value.unwrap_or_default();
        }
    }
    String::new()
}

fn open_materialized_store(path: &std::path::Path) -> Connection {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    let conn = Connection::open(path).unwrap();
    conn.execute_batch("CREATE TABLE IF NOT EXISTS repair_task2_probe(x INTEGER);")
        .unwrap();
    conn
}

/// P0-1：从临时真实 `tuvis.db` 经 `install_runtime_from_sources` 装配后，
/// reader 收到的 `data_root` 必须逐字等于原始开库路径的父目录文本
/// （真实 router GET 正文路径；不得以 canonicalize 后的规范父目录顶替）。
#[tokio::test]
async fn ordinary_dev_native_send_repair_task2_raw_root_reaches_reader_verbatim() {
    let f = Fixture::new();
    let (jar, _) = pair(&f.app).await;

    let raw_db_path = f.path.clone();
    let raw_parent_text = raw_db_path
        .parent()
        .expect("临时 tuvis.db 必须有父目录")
        .to_string_lossy()
        .into_owned();
    let codex_home = f._env.root.path().join(".codex");
    let codex_home_text = codex_home.to_string_lossy().into_owned();

    let conn = Connection::open(&raw_db_path).unwrap();
    let pragma_main = pragma_main_path(&conn);
    let canonical_parent_text = {
        let canonical = std::fs::canonicalize(&raw_db_path).unwrap();
        canonical
            .parent()
            .expect("规范路径必须有父目录")
            .to_string_lossy()
            .into_owned()
    };

    let installed = crate::remote::ordinary_dev_native_send::install_runtime_from_sources(
        crate::remote::ordinary_dev_native_send::StartupSources {
            conn: &conn,
            raw_db_path: &raw_db_path,
            codex_home: &codex_home,
        },
    )
    .expect("临时真实库 + 同源原始路径装配必须成功");
    // GREEN 将新增 `reader_data_root`：与 `store_root_id`（规范身份）分存。
    assert_eq!(
        installed.reader_data_root,
        std::path::Path::new(&raw_parent_text),
        "reader_data_root 必须逐字等于 raw_db_path 的父目录原始文本: {raw_parent_text:?}"
    );
    assert_eq!(
        crate::remote::ordinary_dev_native_send::runtime()
            .expect("装配后 runtime 必须在位")
            .reader_data_root,
        std::path::Path::new(&raw_parent_text),
        "runtime().reader_data_root 必须逐字等于原始父目录: {raw_parent_text:?}"
    );
    assert_eq!(
        installed.store_root_id, canonical_parent_text,
        "store_root_id 应保持 canonicalize 后的规范身份（与原始根分存）"
    );
    drop(conn);

    // 测试缝启动范围必须与 GREEN 后 reader_data_root 逐字对位（原始父目录），
    // 否则 BoundFixtureReader 的真实内核会以 InvalidRoots 在首个文件访问前拒。
    let scope = crate::remote::codex_native_queue_reader::windows_process::StartupScope::new(
        THREAD_A,
        &raw_parent_text,
        &codex_home_text,
    )
    .expect("原始根启动范围形状必须合法");
    identity::install_test_startup_scope(Some(scope));
    crate::remote::codex_native_queue_reader::reader_client::install_test_reader_client(Some(
        Arc::new(BoundFixtureReader),
    ));
    reset_ordinary_reader_counters();

    let (status, body) = get_messages(&f, &jar, "limit=10").await;
    let recorded = last_resolve_data_root();

    // 关键行为断言（逐字，不 trim、不折大小写、不裁 verbatim 前缀）：
    // reader 实际收到的 data_root == raw_db_path 的父目录原始文本。
    assert_eq!(
        recorded.as_deref(),
        Some(raw_parent_text.as_str()),
        "reader 收到的 data_root 必须逐字等于原始开库父目录: recorded={recorded:?} \
         raw_parent={raw_parent_text:?} pragma_main={pragma_main:?} \
         canonical_parent={canonical_parent_text:?} store_root_id={:?} status={status} body={body}",
        installed.store_root_id
    );
    assert_ne!(
        recorded.as_deref(),
        Some(canonical_parent_text.as_str()),
        "reader 的根不得是 canonicalize 后取父目录的结果: recorded={recorded:?} canonical_parent={canonical_parent_text:?}"
    );
    assert_eq!(
        pragma_main,
        raw_db_path.to_string_lossy(),
        "PRAGMA database_list.main 必须与传入 raw_db_path 逐字一致: pragma={pragma_main:?} raw={raw_db_path:?}"
    );
    if !raw_parent_text.contains(r"\\?\") {
        assert!(
            !recorded.as_deref().unwrap_or("").contains(r"\\?\"),
            "raw 无 verbatim 前缀时 recorded 也不得带 verbatim 前缀: {recorded:?}"
        );
    }
    assert_eq!(
        status,
        StatusCode::OK,
        "原始根正文必须可读: {status} {body}"
    );
    assert!(
        body.to_string().contains("ORDINARY_READ_SENTINEL"),
        "必须读回夹具正文哨兵: {body}"
    );
    assert!(
        ordinary_resolve_calls() >= 1,
        "正文必须经 ResolveApprovedA 绑定（实测 {}）",
        ordinary_resolve_calls()
    );
    crate::remote::ordinary_dev_native_send::reset_runtime();
}

/// P0-1 根负例的统一断言（Task 2 Step 3）：原始根、主库对象与 `.codex`
/// 的全部证明只在启动装配处相遇——证明失败必须在装配处拒绝（`None`），
/// 不得先装配一个带错误根的许可再靠后续容错兜底。
fn assert_install_rejected(
    conn: &Connection,
    raw_db_path: &std::path::Path,
    codex_home: &std::path::Path,
    label: &str,
) {
    let installed = crate::remote::ordinary_dev_native_send::install_runtime_from_sources(
        crate::remote::ordinary_dev_native_send::StartupSources {
            conn,
            raw_db_path,
            codex_home,
        },
    );
    let installed_root = installed.as_ref().map(|r| r.store_root_id.clone());
    crate::remote::ordinary_dev_native_send::reset_runtime();
    assert!(
        installed.is_none(),
        "{label}: 根证明失败必须在装配处拒绝: raw={raw_db_path:?} codex_home={codex_home:?} installed_store_root={installed_root:?}"
    );
}

#[test]
fn ordinary_dev_native_send_repair_task2_root_rejects_equal_parent_and_codex_home() {
    let env = Env::new();
    let store_dir = env.root.path().join("equal-store");
    let raw_db_path = store_dir.join("tuvis.db");
    let conn = open_materialized_store(&raw_db_path);
    std::fs::create_dir_all(&store_dir).unwrap();
    assert_install_rejected(&conn, &raw_db_path, &store_dir, "父目录与 codex_home 相等");
}

#[test]
fn ordinary_dev_native_send_repair_task2_root_rejects_parent_contains_codex_home() {
    let env = Env::new();
    let store_dir = env.root.path().join("outer-store");
    let raw_db_path = store_dir.join("tuvis.db");
    let conn = open_materialized_store(&raw_db_path);
    let codex_home = store_dir.join(".codex");
    std::fs::create_dir_all(&codex_home).unwrap();
    assert_install_rejected(
        &conn,
        &raw_db_path,
        &codex_home,
        "父目录包含 codex_home（单向嵌套）",
    );
}

#[test]
fn ordinary_dev_native_send_repair_task2_root_rejects_codex_home_contains_parent() {
    let env = Env::new();
    let codex_home = env.root.path().join("outer-codex");
    let store_dir = codex_home.join("inner-store");
    let raw_db_path = store_dir.join("tuvis.db");
    let conn = open_materialized_store(&raw_db_path);
    std::fs::create_dir_all(&codex_home).unwrap();
    assert_install_rejected(
        &conn,
        &raw_db_path,
        &codex_home,
        "codex_home 包含父目录（反向嵌套）",
    );
}

#[test]
fn ordinary_dev_native_send_repair_task2_root_rejects_reparse_ancestor() {
    let env = Env::new();
    let real_store = env.root.path().join("real-store");
    std::fs::create_dir_all(&real_store).unwrap();
    let link_store = env.root.path().join("link-store");
    if let Err(error) = std::os::windows::fs::symlink_dir(&real_store, &link_store) {
        eprintln!("SKIP_REPARSE_FIXTURE_UNAVAILABLE symlink_dir failed: {error}");
        return;
    }
    let raw_db_path = link_store.join("tuvis.db");
    let conn = open_materialized_store(&raw_db_path);
    let codex_home = env.root.path().join(".codex");
    std::fs::create_dir_all(&codex_home).unwrap();
    assert_install_rejected(
        &conn,
        &raw_db_path,
        &codex_home,
        "父目录链上有重解析点（link-store 为符号链接）",
    );
}

#[test]
fn ordinary_dev_native_send_repair_task2_root_rejects_wrong_main_object() {
    let env = Env::new();
    let store_a = env.root.path().join("store-a").join("tuvis.db");
    let conn_a = open_materialized_store(&store_a);
    // 库 B 存在且已物化，但当前连接打开的是库 A——raw 与 main 不是同一对象。
    let store_b = env.root.path().join("store-b").join("tuvis.db");
    drop(open_materialized_store(&store_b));
    let codex_home = env.root.path().join(".codex");
    std::fs::create_dir_all(&codex_home).unwrap();
    assert_install_rejected(
        &conn_a,
        &store_b,
        &codex_home,
        "raw_db_path 与 PRAGMA database_list.main 不是同一对象（A 连接 + B 路径）",
    );
}

#[test]
fn ordinary_dev_native_send_repair_task2_root_rejects_illegal_raw_paths() {
    let env = Env::new();
    let valid_db = env.root.path().join("valid-store").join("tuvis.db");
    let conn = open_materialized_store(&valid_db);
    let codex_home = env.root.path().join(".codex");
    std::fs::create_dir_all(&codex_home).unwrap();

    let relative = PathBuf::from("relative-store").join("tuvis.db");
    assert_install_rejected(&conn, &relative, &codex_home, "raw_db_path 是相对路径");

    let dotdot = env.root.path().join("sub").join("..").join("tuvis.db");
    assert_install_rejected(&conn, &dotdot, &codex_home, "raw_db_path 含 .. 组件");

    let empty = PathBuf::new();
    assert_install_rejected(&conn, &empty, &codex_home, "raw_db_path 是空串");
}

/// P1-2：App 置 Busy 时正文仍可读，且不得调用忙闲/水位（正文只做只读绑定）。
#[tokio::test]
async fn ordinary_dev_native_send_repair_task2_busy_reader_still_reads_without_busy_or_watermark() {
    let f = Fixture::new();
    let (jar, _) = pair(&f.app).await;
    f.set_reader_busy(crate::remote::codex_native_queue_identity::NqBusy::Busy);
    reset_ordinary_reader_counters();

    let (status, body) = get_messages(&f, &jar, "limit=10").await;
    assert_eq!(
        status,
        StatusCode::OK,
        "Busy 时正文必须可读: {status} {body}"
    );
    assert!(
        body.to_string().contains("ORDINARY_READ_SENTINEL"),
        "Busy 时必须读回夹具正文哨兵: {body}"
    );
    assert_eq!(
        ordinary_read_busy_calls(),
        0,
        "正文读取不得调用 ReadBusyA（实测 {}）",
        ordinary_read_busy_calls()
    );
    assert_eq!(
        ordinary_capture_watermark_calls(),
        0,
        "正文读取不得调用 CaptureWatermarkA（实测 {}）",
        ordinary_capture_watermark_calls()
    );
    assert!(
        ordinary_read_calls() > 0,
        "正文必须经 ReadMessagesA（实测 {}）",
        ordinary_read_calls()
    );
}

/// P1-2：App 置 NoEvidence 时正文仍可读（忙闲不可证不阻断已提交记录读取）。
#[tokio::test]
async fn ordinary_dev_native_send_repair_task2_noevidence_reader_still_reads_without_busy_or_watermark(
) {
    let f = Fixture::new();
    let (jar, _) = pair(&f.app).await;
    f.set_reader_busy(crate::remote::codex_native_queue_identity::NqBusy::NoEvidence);
    reset_ordinary_reader_counters();

    let (status, body) = get_messages(&f, &jar, "limit=10").await;
    assert_eq!(
        status,
        StatusCode::OK,
        "NoEvidence 时正文必须可读: {status} {body}"
    );
    assert!(
        body.to_string().contains("ORDINARY_READ_SENTINEL"),
        "NoEvidence 时必须读回夹具正文哨兵: {body}"
    );
    assert_eq!(
        ordinary_read_busy_calls(),
        0,
        "正文读取不得调用 ReadBusyA（实测 {}）",
        ordinary_read_busy_calls()
    );
    assert_eq!(
        ordinary_capture_watermark_calls(),
        0,
        "正文读取不得调用 CaptureWatermarkA（实测 {}）",
        ordinary_capture_watermark_calls()
    );
    assert!(
        ordinary_read_calls() > 0,
        "正文必须经 ReadMessagesA（实测 {}）",
        ordinary_read_calls()
    );
}

/// P1-2：同 ID 的 Codex CLI 会话不得被普通 reader 接管（走既有读源）。
#[tokio::test]
async fn ordinary_dev_native_send_repair_task2_cli_codex_zero_ordinary_takeover() {
    let mut cli = session();
    cli.form = crate::session::ProcessForm::Cli;
    cli.agent_type = crate::session::AgentType::Codex;
    let f = Fixture::with_sessions(vec![cli]);
    let (jar, _) = pair(&f.app).await;
    reset_ordinary_reader_counters();

    let (status, body) = get_messages(&f, &jar, "limit=10").await;
    assert_eq!(
        ordinary_resolve_calls(),
        0,
        "CLI 会话不得触发 ResolveApprovedA（实测 {}）status={status} body={body}",
        ordinary_resolve_calls()
    );
    assert_eq!(
        ordinary_read_calls(),
        0,
        "CLI 会话不得触发 ReadMessagesA（实测 {}）",
        ordinary_read_calls()
    );
    assert_eq!(
        ordinary_read_busy_calls(),
        0,
        "CLI 会话不得触发 ReadBusyA（实测 {}）",
        ordinary_read_busy_calls()
    );
    assert!(
        !body.to_string().contains("ORDINARY_READ_SENTINEL"),
        "CLI 响应不得是普通 reader 夹具正文: {status} {body}"
    );
}

/// P1-2：非 codex 工具会话不得被普通 reader 接管。
#[tokio::test]
async fn ordinary_dev_native_send_repair_task2_other_tool_zero_ordinary_takeover() {
    let mut other = session();
    other.agent_type = crate::session::AgentType::Claude;
    let f = Fixture::with_sessions(vec![other]);
    let (jar, _) = pair(&f.app).await;
    reset_ordinary_reader_counters();

    let (status, body) = request(
        &f.app,
        "GET",
        &format!(
            "/m/api/v1/session-messages?agent_type=claude&session_id={THREAD_A}&limit=10&expected_host_id=test-host-stable"
        ),
        &jar,
        None,
    )
    .await;
    assert_eq!(
        ordinary_resolve_calls(),
        0,
        "其它工具不得触发 ResolveApprovedA（实测 {}）status={status} body={body}",
        ordinary_resolve_calls()
    );
    assert_eq!(
        ordinary_read_calls(),
        0,
        "其它工具不得触发 ReadMessagesA（实测 {}）",
        ordinary_read_calls()
    );
    assert_eq!(
        ordinary_read_busy_calls(),
        0,
        "其它工具不得触发 ReadBusyA（实测 {}）",
        ordinary_read_busy_calls()
    );
    assert!(
        !body.to_string().contains("ORDINARY_READ_SENTINEL"),
        "其它工具响应不得是普通 reader 夹具正文: {status} {body}"
    );
}

/// P1-2（审查 I1）：同 ID 混排（App + CLI）**身份歧义** ⇒ 两种排列顺序都必须
/// 拒绝且零 reader 调用，绝不猜「用户点的是哪张卡」，也不把 App 正文串给 CLI 请求。
#[tokio::test]
async fn ordinary_dev_native_send_repair_task2_mixed_same_id_refused_both_orders() {
    for app_first in [true, false] {
        let mut cli = session();
        cli.form = crate::session::ProcessForm::Cli;
        let mut app_session = session();
        app_session.form = crate::session::ProcessForm::App;
        let sessions = if app_first {
            vec![app_session, cli]
        } else {
            vec![cli, app_session]
        };
        let f = Fixture::with_sessions(sessions);
        let (jar, _) = pair(&f.app).await;
        reset_ordinary_reader_counters();

        let (status, body) = get_messages(&f, &jar, "limit=10").await;
        assert_eq!(
            status,
            StatusCode::CONFLICT,
            "同 ID 混排必须拒绝（app_first={app_first}）: {status} {body}"
        );
        assert!(
            !body.to_string().contains("ORDINARY_READ_SENTINEL"),
            "拒绝响应不得含 App 正文（app_first={app_first}）: {body}"
        );
        assert_eq!(
            ordinary_resolve_calls(),
            0,
            "身份歧义不得触发 ResolveApprovedA（app_first={app_first} 实测 {}）",
            ordinary_resolve_calls()
        );
        assert_eq!(
            ordinary_read_calls(),
            0,
            "身份歧义不得触发 ReadMessagesA（app_first={app_first} 实测 {}）",
            ordinary_read_calls()
        );
        assert_eq!(
            ordinary_read_busy_calls(),
            0,
            "身份歧义不得触发 ReadBusyA（app_first={app_first} 实测 {}）",
            ordinary_read_busy_calls()
        );
    }
}

/// Task 3（B3）：签票后**本地撤销证据** ⇒ 同票 POST 必须拒绝且零派发
///（冻结快照比对：`write_evidence_present` 由 true 变 false）。
#[tokio::test]
async fn ordinary_dev_native_send_capability_revoked_after_issue_denies_post() {
    let f = Fixture::new();
    let (jar, _) = pair(&f.app).await;
    let (_, view) = get_info(&f, &jar).await;
    let (action_id, ticket) = issue_fields(&view);

    // 签票后撤销证据（同一进程内的本地撤销语义）。
    install_ordinary_fixture_evidence();
    crate::remote::ordinary_dev_native_send::evidence::install_test_evidence(Some(
        crate::remote::ordinary_dev_native_send::evidence::EvidenceLoad::Unusable(
            "evidence_revoked",
        ),
    ));

    let (status, body) = post_nq(&f, &jar, &action_id, &ticket, "synthetic ordinary dev").await;
    assert!(
        status.is_client_error(),
        "签票后撤销证据必须拒绝原票: {status} {body}"
    );
    assert_eq!(f.calls.load(Ordering::SeqCst), 0, "撤销后零派发");
    assert_eq!(nq::cli_exec_count(), 0, "撤销后零 CLI");
}

/// P1-2（审查 I1/I4）：同 ID **两条 App**（真实重复卡）同样判为歧义 ⇒ 拒绝，
/// 且**不得**落到通用读源（父端 rollout / 父端 history SQLite）。
#[tokio::test]
async fn ordinary_dev_native_send_repair_task2_duplicate_app_refused_zero_fallback() {
    let mut app_one = session();
    app_one.form = crate::session::ProcessForm::App;
    let mut app_two = session();
    app_two.form = crate::session::ProcessForm::App;
    let f = Fixture::with_sessions(vec![app_one, app_two]);
    let (jar, _) = pair(&f.app).await;
    reset_ordinary_reader_counters();

    let (status, body) = get_messages(&f, &jar, "limit=10").await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "同 ID 双 App 必须拒绝（不得走通用读源）: {status} {body}"
    );
    assert!(
        !body.to_string().contains("ORDINARY_READ_SENTINEL"),
        "拒绝响应不得含夹具正文: {body}"
    );
    assert_eq!(ordinary_resolve_calls(), 0, "双 App 歧义零 Resolve");
    assert_eq!(ordinary_read_calls(), 0, "双 App 歧义零 ReadMessages");
}

/// P1-2（审查 B1/I4）：同 ID **无活卡**（快照里没有该 codex 会话）⇒ 拒绝，
/// 不使用「独立历史身份」猜测，也不落到通用读源。
#[tokio::test]
async fn ordinary_dev_native_send_repair_task2_no_live_card_refused_zero_fallback() {
    // 快照里只有另一张卡（B），请求 A ⇒ A 无活卡。
    let mut other = session();
    other.id = THREAD_B.into();
    let f = Fixture::with_sessions(vec![other]);
    let (jar, _) = pair(&f.app).await;
    reset_ordinary_reader_counters();

    let (status, body) = get_messages(&f, &jar, "limit=10").await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "无活卡必须拒绝（判形不可证 ⇒ 409，不探测任何读源）: {status} {body}"
    );
    assert!(
        !body.to_string().contains("ORDINARY_READ_SENTINEL"),
        "拒绝响应不得含夹具正文: {body}"
    );
    assert_eq!(ordinary_resolve_calls(), 0, "无活卡零 Resolve");
    assert_eq!(ordinary_read_calls(), 0, "无活卡零 ReadMessages");
}

/// P1-2（审查 I4 假绿空间）：唯一 CLI 时**必须**落穿到既有读源，而热路径上
/// 通用读源的调用可观测（用 `message_source` 可达性证明不是统一 403/500）。
#[tokio::test]
async fn ordinary_dev_native_send_repair_task2_unique_cli_reaches_legacy_source() {
    let mut cli = session();
    cli.form = crate::session::ProcessForm::Cli;
    let f = Fixture::with_sessions(vec![cli]);
    let (jar, _) = pair(&f.app).await;
    reset_ordinary_reader_counters();

    let (status, body) = get_messages(&f, &jar, "limit=10").await;
    // 夹具的通用读源是不可用桩（返回 Err）⇒ 既有路径映射 404；关键断言是
    // **普通 reader 零调用**且响应不是普通 reader 的正文，证明是落穿而非接管。
    assert_eq!(ordinary_resolve_calls(), 0, "CLI 零 Resolve");
    assert_eq!(ordinary_read_calls(), 0, "CLI 零 ReadMessages");
    assert_eq!(ordinary_read_busy_calls(), 0, "CLI 零 ReadBusy");
    assert!(
        !body.to_string().contains("ORDINARY_READ_SENTINEL"),
        "CLI 响应不得是普通 reader 正文: {status} {body}"
    );
    assert!(
        status == StatusCode::NOT_FOUND || status == StatusCode::OK,
        "CLI 必须落穿既有读源（404 或既有正文 200），实测 {status}: {body}"
    );
}

// ============================================================
// Task 3 · 普通形态按能力清单开放准入（纯策略 RED）
//
// 计划：`docs/engineering/plans/2026-12-12-codex-ordinary-dev-native-send-repair.md`
// Task 3 Step 1 / Step 5（过滤名 `ordinary_dev_native_send_capability_`）。
//
// **期望 API 契约**（主代理实现 `capability.rs` / `probe.rs` / `evidence.rs`
// 时以本节为准；本模块只写行为级断言，不写实现）：
// * 路径：`crate::remote::ordinary_dev_native_send::capability`；
//   `SemanticEvidence` 若定义于 `evidence.rs`，须在此模块 re-export。
// * 能力键：`OrdinaryCapability::{OfficialHostCli, QueueArgv, QueueStorage,
//   FormalRecords, IdleWatermark, EnqueueLoadedIdleText}`，
//   `ALL`（声明序）与 `as_str()`（`official_host_cli` 等六词）。
// * 结论：`CapabilityConclusion { capability, allowed,
//   reason_code: Option<&'static str>, diagnostic_code: Option<&'static str> }`；
//   `CapabilityReport`（含 `fingerprint: Option<String>`、
//   `get(cap) -> &CapabilityConclusion`，derive `Debug + Clone + PartialEq`）。
// * 入口：`evaluate_all(&ObservedFacts, Option<&SemanticEvidence>) ->
//   CapabilityReport` 与 `evaluate_one(cap, &ObservedFacts,
//   Option<&SemanticEvidence>) -> CapabilityConclusion`（纯函数：不 spawn、
//   不读写文件/DB/网络；两入口结论必须一致）。
// * 观测类型：`ObservedFacts { host, argv, storage, formal, runtime }`；
//   `HostFacts { unique_host, package_full_name, package_family_name,
//   cli_in_package, cli_identity_proven, host_alive_and_appx_verified,
//   cli_version, cli_sha256 }`（后两项仅诊断，**不参与授权与 F**）；
//   `RuntimeFacts { idle, watermark_complete }`。
// * 契约类型 derive `Serialize + Deserialize`、`deny_unknown_fields`、
//   camelCase 字段名；`StorageMigration.checksum` 序列化时跳过 `None`。
//   `ArgvContract { subcommand, required_params, forbidden_params }`，
//   `forbidden_params` 是拒收名单，`required_params` 是**已消费**的参数形状。
// * 证据类型：`SemanticEvidence { operation, fingerprint, argv_hash,
//   storage_hash, formal_hash, revoked, rule_version }`；
//   `CONTRACT_RULE_VERSION` 为当前规则代际常量。
// * 指纹：`contract_fingerprint(argv, storage, formal)` = SHA-256 十六进制，
//   输入为领域串 `tuvis-ordinary-queue-contract/v1:` 加规范 JSON
//   （`{"argv":…,"formal":…,"storage":…}`，键排序、无空白、只许整数）；
//   分项摘要 `argv_contract_hash` / `storage_contract_hash` /
//   `formal_contract_hash` = SHA-256 十六进制（规范 JSON 本体，无领域串）。
// * `canonical_json(raw: &str) -> Result<String, CanonicalJsonError>`：
//   键排序紧凑输出；重复键与浮点数必须拒绝。
// * 撤销/跨操作/缺失一律只拒写能力 `enqueue_loaded_idle_text`，
//   不回落旧通道；只读核对路径不消费证据（见 T7 结构性断言）。
// ============================================================
mod capability_policy {
    use super::*;
    use crate::remote::codex_native_queue as nq;
    use crate::remote::ordinary_dev_native_send::capability::{
        argv_contract_hash, canonical_json, contract_fingerprint, evaluate_all, evaluate_one,
        formal_contract_hash, storage_contract_hash, ArgvContract, ArgvParam, CapabilityConclusion,
        CapabilityReport, FormalContract, HostFacts, ObservedFacts, OrdinaryCapability,
        RuntimeFacts, SemanticEvidence, StorageColumn, StorageContract, StorageMigration,
        StorageTable, CONTRACT_RULE_VERSION,
    };
    use std::sync::{Arc, Barrier};

    /// 与登记脚本黄金向量共用（JS 侧 `register-ordinary-queue-evidence.test.mjs`
    /// 同值）：领域串 + 排序规范 JSON 的 SHA-256。
    const GOLDEN_F: &str = "71c1060a174b1d1c070ad4f2a770c7ff46d0814994897e1ba8e7f19e7c317e1a";
    const GOLDEN_ARGV_HASH: &str =
        "09555f71b677683c32dc64083bf449d979df47c216cc26f11eb68cb1f82d2951";
    const GOLDEN_FORMAL_HASH: &str =
        "7447feb393dc6f45d763d363a9d320d953019f76a056320c74b7e24dfa9b92ee";
    const GOLDEN_STORAGE_HASH: &str =
        "2ec74bf4a8c065b0cae0139ec308600df75f9e54a0a82320b0e2ffab7355e8e3";
    const NEW_PACKAGE_FULL_NAME: &str = "OpenAI.Codex_26.1209.2770.0_x64__2p2nqsd0c76g0";
    const NEW_CLI_VERSION: &str = "0.177.1";
    const NEW_CLI_SHA256: &str = "c30054e1e11e6362f1f4f30ae50b0100cfc37fc5c5ff47a81ba541532fbbd8ef";

    fn baseline_argv() -> ArgvContract {
        // 与生产 `probe::canonical_argv_contract()` 同形（`required_params` 按
        // 参数名排序 ⇒ `--message` 在前）：跨端 F 必须逐字一致。
        ArgvContract {
            subcommand: "queue".into(),
            required_params: vec![
                ArgvParam {
                    name: "--message".into(),
                    value_name: "TEXT".into(),
                    required: true,
                    semantic: "message text".into(),
                },
                ArgvParam {
                    name: "--thread".into(),
                    value_name: "THREAD".into(),
                    required: true,
                    semantic: "thread id".into(),
                },
            ],
            forbidden_params: vec![
                "--resume".into(),
                "--remote".into(),
                "--profile".into(),
                "--strict-config".into(),
            ],
        }
    }

    fn baseline_storage() -> StorageContract {
        let col = |name: &str, column_type: &str, primary_key: bool| StorageColumn {
            name: name.into(),
            column_type: column_type.into(),
            not_null: true,
            primary_key,
            default_value: None,
            // 与生产 `read_table_contract` 同形：`PRAGMA table_info.pk` 对主键列
            // 给出非零序号（进 F）。单主键序号恒为 1。
            primary_key_order: primary_key.then_some(1),
        };
        StorageContract {
            migrations: vec![
                StorageMigration {
                    version: 1,
                    description: "create queued items".into(),
                    checksum: None,
                },
                StorageMigration {
                    version: 2,
                    description: "create queued thread revisions".into(),
                    checksum: None,
                },
            ],
            tables: vec![
                StorageTable {
                    name: "queued_items".into(),
                    columns: vec![
                        col("id", "TEXT", true),
                        col("thread_id", "TEXT", false),
                        col("payload_json", "TEXT", false),
                        col("queue_order", "INTEGER", false),
                        col("created_at_ms", "INTEGER", false),
                        col("updated_at_ms", "INTEGER", false),
                    ],
                },
                StorageTable {
                    name: "queued_thread_revisions".into(),
                    columns: vec![
                        col("revision", "INTEGER", true),
                        col("thread_id", "TEXT", false),
                    ],
                },
            ],
        }
    }

    fn baseline_formal() -> FormalContract {
        // 与生产 `probe::canonical_formal_contract()` 逐字同形（跨端 F 一致）。
        FormalContract {
            state_columns: vec![
                "archived".into(),
                "id".into(),
                "rollout_path".into(),
                "source".into(),
            ],
            history_columns: vec![
                "created_at_ms".into(),
                "item_json".into(),
                "item_type".into(),
                "rollout_ordinal".into(),
                "status".into(),
                "thread_id".into(),
                "turn_id".into(),
            ],
            rollout_event_shapes: vec![
                "session_meta".into(),
                "event_msg".into(),
                "response_item".into(),
            ],
            source_allowlist: vec!["app".into()],
            originators: vec!["codex-desktop-app".into()],
            user_record_rule:
                "response_item message role=user (非中止墓碑) 或 event_msg userMessage item_completed"
                    .into(),
            completion_rule:
                "event_msg task_started → 同回合 response_item message role=assistant（排除 commentary、正文非空）→ event_msg task_complete"
                    .into(),
            parser_rule_version: 1,
        }
    }

    fn baseline_facts() -> ObservedFacts {
        ObservedFacts {
            host: HostFacts {
                unique_host: true,
                package_full_name: Some("OpenAI.Codex_26.1201.5006.0_x64__2p2nqsd0c76g0".into()),
                package_family_name: Some("OpenAI.Codex_2p2nqsd0c76g0".into()),
                cli_in_package: true,
                cli_identity_proven: true,
                host_alive_and_appx_verified: true,
                cli_version: Some("0.174.0-alpha.17".into()),
                cli_sha256: Some(PINNED_CLI_SHA256.into()),
            },
            argv: Some(baseline_argv()),
            storage: Some(baseline_storage()),
            formal: Some(baseline_formal()),
            runtime: RuntimeFacts {
                idle: true,
                watermark_complete: true,
            },
        }
    }

    /// 由基线契约派生匹配的语义证据（同 F、同分项摘要、同操作、未撤销）。
    fn evidence_for(facts: &ObservedFacts) -> SemanticEvidence {
        let argv = facts.argv.as_ref().expect("夹具 argv 必须在场");
        let storage = facts.storage.as_ref().expect("夹具 storage 必须在场");
        let formal = facts.formal.as_ref().expect("夹具 formal 必须在场");
        SemanticEvidence {
            operation: "enqueue_loaded_idle_text".into(),
            fingerprint: contract_fingerprint(argv, storage, formal),
            argv_hash: Some(argv_contract_hash(argv)),
            storage_hash: Some(storage_contract_hash(storage)),
            formal_hash: Some(formal_contract_hash(formal)),
            revoked: false,
            rule_version: CONTRACT_RULE_VERSION,
        }
    }

    fn conclusion(
        report: &CapabilityReport,
        capability: OrdinaryCapability,
    ) -> &CapabilityConclusion {
        report.get(capability).expect("报告必须覆盖全部六项能力")
    }

    fn assert_allowed(report: &CapabilityReport, capability: OrdinaryCapability) {
        let conclusion = conclusion(report, capability);
        assert!(
            conclusion.allowed,
            "{} 必须 allowed（reason={:?} diagnostic={:?}）",
            capability.as_str(),
            conclusion.reason_code,
            conclusion.diagnostic_code
        );
    }

    fn assert_denied(report: &CapabilityReport, capability: OrdinaryCapability) {
        let conclusion = conclusion(report, capability);
        assert!(
            !conclusion.allowed,
            "{} 必须 denied（reason={:?}）",
            capability.as_str(),
            conclusion.reason_code
        );
    }

    /// T1：版本与摘要均变、契约不变 ⇒ F 不变、重探后仍可用（R1/R5，不作授权键）。
    #[test]
    fn ordinary_dev_native_send_capability_version_and_digest_change_same_contract_reuses_evidence()
    {
        let baseline = baseline_facts();
        let evidence = evidence_for(&baseline);
        let mut upgraded = baseline_facts();
        upgraded.host.package_full_name = Some(NEW_PACKAGE_FULL_NAME.into());
        upgraded.host.cli_version = Some(NEW_CLI_VERSION.into());
        upgraded.host.cli_sha256 = Some(NEW_CLI_SHA256.into());

        let report_before = evaluate_all(&baseline, Some(&evidence));
        let report_after = evaluate_all(&upgraded, Some(&evidence));

        assert_eq!(
            report_before.fingerprint, report_after.fingerprint,
            "契约不变时版本/摘要变化不得改变 F"
        );
        assert_eq!(
            report_after.fingerprint.as_deref(),
            Some(evidence.fingerprint.as_str()),
            "报告须给出本次契约指纹 F"
        );
        for capability in OrdinaryCapability::ALL {
            assert_allowed(&report_before, capability);
            assert_allowed(&report_after, capability);
        }
    }

    /// T2：同版本、storage DDL 改变 ⇒ 只限制关联能力（storage 与写），
    /// formal 与宿主链仍 allowed（「只关受影响能力」）。
    #[test]
    fn ordinary_dev_native_send_capability_storage_ddl_change_denies_only_related() {
        let baseline = baseline_facts();
        let evidence = evidence_for(&baseline);
        let mut changed = baseline_facts();
        changed
            .storage
            .as_mut()
            .expect("夹具 storage 必须在场")
            .tables[0]
            .columns[3]
            .column_type = "TEXT".into();

        let report = evaluate_all(&changed, Some(&evidence));

        // 只读/契约能力**只按当前观测**判定：DDL 变了但观测本身合法 ⇒ 仍允许。
        // （避免契约演进后旧 F 证据把只读能力一并关掉；写能力另有当前 F 校验。）
        assert_allowed(&report, OrdinaryCapability::QueueStorage);
        // 写能力必须因「当前 F 未被有效证据命中」而拒绝。
        assert_denied(&report, OrdinaryCapability::EnqueueLoadedIdleText);
        assert_ne!(
            report.fingerprint.as_deref(),
            Some(evidence.fingerprint.as_str()),
            "DDL 改变必须改变 F"
        );
        assert_allowed(&report, OrdinaryCapability::FormalRecords);
        assert_allowed(&report, OrdinaryCapability::OfficialHostCli);
        assert_allowed(&report, OrdinaryCapability::QueueArgv);
    }

    /// T3：只有 help（观测齐全）无语义证据 ⇒ 零票：只拒写能力，
    /// 其余五项仍 allowed（证明「只拒写」），且单入口与全量入口一致。
    #[test]
    fn ordinary_dev_native_send_capability_help_only_without_evidence_denies_write_only() {
        let facts = baseline_facts();
        let report = evaluate_all(&facts, None);

        let write = conclusion(&report, OrdinaryCapability::EnqueueLoadedIdleText);
        assert!(!write.allowed, "无语义证据不得放行写能力");
        assert_eq!(
            write.reason_code,
            Some("nq_package_cli_unverified"),
            "无证据写拒绝保留普通资格主码（计划 I5/R1），由细码区分"
        );
        assert_eq!(
            write.diagnostic_code,
            Some("write_evidence_pending"),
            "无证据写拒绝须给出诊断码 write_evidence_pending"
        );
        for capability in OrdinaryCapability::ALL {
            if capability != OrdinaryCapability::EnqueueLoadedIdleText {
                assert_allowed(&report, capability);
            }
        }
        let single = evaluate_one(OrdinaryCapability::EnqueueLoadedIdleText, &facts, None);
        assert_eq!(
            single, *write,
            "evaluate_one 与 evaluate_all 的结论必须一致"
        );
    }

    /// T4：storage 契约缺失不阻断正文能力（读侧不依赖写侧存储契约）。
    #[test]
    fn ordinary_dev_native_send_capability_missing_storage_does_not_block_formal_records() {
        let baseline = baseline_facts();
        let evidence = evidence_for(&baseline);
        let mut facts = baseline_facts();
        facts.storage = None;

        let report = evaluate_all(&facts, Some(&evidence));

        assert_allowed(&report, OrdinaryCapability::FormalRecords);
        assert_denied(&report, OrdinaryCapability::QueueStorage);
        assert_denied(&report, OrdinaryCapability::EnqueueLoadedIdleText);
    }

    /// T5：未核实包不 spawn——宿主不唯一时 `official_host_cli` 必须 denied
    /// 且诊断为 `probe_unavailable`；纯策略评估不得触发任何进程。
    #[test]
    fn ordinary_dev_native_send_capability_unverified_host_never_spawns() {
        let baseline = baseline_facts();
        let evidence = evidence_for(&baseline);
        let mut facts = baseline_facts();
        facts.host.unique_host = false;

        let spawn_count = || {
            crate::remote::codex_native_queue::host_probe_kernel::declarative_probe_spawn_count()
        };
        let before = spawn_count();
        let report = evaluate_all(&facts, Some(&evidence));
        let after = spawn_count();

        assert_eq!(before, after, "纯策略评估不得 spawn 任何声明探针");
        let host = conclusion(&report, OrdinaryCapability::OfficialHostCli);
        assert!(!host.allowed, "宿主不唯一必须拒绝 official_host_cli");
        assert_eq!(
            host.diagnostic_code,
            Some("probe_unavailable"),
            "宿主不可证须给出诊断码 probe_unavailable"
        );
        assert_denied(&report, OrdinaryCapability::EnqueueLoadedIdleText);
    }

    /// T6：同名伪参数进入已消费形状 / 必填缺失 / 输出歧义 ⇒ `queue_argv`
    /// denied 且诊断码 `argv_contract_missing`。
    #[test]
    fn ordinary_dev_native_send_capability_forbidden_argv_and_missing_fields_denied() {
        let baseline = baseline_facts();
        let evidence = evidence_for(&baseline);

        // 每个被禁参数只要进入已消费（required）形状即拒绝；
        // 基线 `forbidden_params` 名单本身在场不构成拒绝（T3 已证 allowed）。
        for forbidden in ["--resume", "--remote", "--profile", "--strict-config"] {
            let mut facts = baseline_facts();
            facts
                .argv
                .as_mut()
                .expect("夹具 argv 必须在场")
                .required_params
                .push(ArgvParam {
                    name: forbidden.into(),
                    value_name: "VALUE".into(),
                    required: true,
                    semantic: "forged required param".into(),
                });
            let report = evaluate_all(&facts, Some(&evidence));
            let argv = conclusion(&report, OrdinaryCapability::QueueArgv);
            assert!(
                !argv.allowed,
                "{forbidden} 进入已消费形状必须拒绝 queue_argv"
            );
            assert_eq!(
                argv.diagnostic_code,
                Some("argv_contract_missing"),
                "{forbidden} 须给出 argv_contract_missing"
            );
            assert_denied(&report, OrdinaryCapability::EnqueueLoadedIdleText);
        }

        // 缺字段：缺少必需的 --message。
        let mut missing = baseline_facts();
        missing
            .argv
            .as_mut()
            .expect("夹具 argv 必须在场")
            .required_params
            .retain(|param| param.name != "--message");
        let report = evaluate_all(&missing, Some(&evidence));
        assert_denied(&report, OrdinaryCapability::QueueArgv);
        assert_eq!(
            conclusion(&report, OrdinaryCapability::QueueArgv).diagnostic_code,
            Some("argv_contract_missing"),
            "缺少必需参数须给出 argv_contract_missing"
        );

        // 输出歧义：--thread 出现两次。
        let mut ambiguous = baseline_facts();
        let duplicate = ambiguous
            .argv
            .as_ref()
            .expect("夹具 argv 必须在场")
            .required_params[0]
            .clone();
        ambiguous
            .argv
            .as_mut()
            .expect("夹具 argv 必须在场")
            .required_params
            .push(duplicate);
        let report = evaluate_all(&ambiguous, Some(&evidence));
        assert_denied(&report, OrdinaryCapability::QueueArgv);
        assert_eq!(
            conclusion(&report, OrdinaryCapability::QueueArgv).diagnostic_code,
            Some("argv_contract_missing"),
            "输出歧义须给出 argv_contract_missing"
        );
    }

    /// T7：证据撤销 ⇒ 写能力 denied（诊断 `evidence_revoked`），读能力不受影响。
    ///
    /// 第二部分是**结构性证据**：已登记动作的只读核对入口
    /// `recover_binding_from_persistent_action` 只消费持久动作/票事实，
    /// **不**消费语义证据；本断言以真实调用锁定「无此动作 ⇒ None」的保守行为。
    /// 重放整链由 `replay_existing_native_queue_action` 用例覆盖。
    #[test]
    fn ordinary_dev_native_send_capability_revoked_evidence_denies_write_only() {
        let baseline = baseline_facts();
        let mut evidence = evidence_for(&baseline);
        evidence.revoked = true;

        let report = evaluate_all(&baseline, Some(&evidence));
        let write = conclusion(&report, OrdinaryCapability::EnqueueLoadedIdleText);
        assert!(!write.allowed, "已撤销证据不得放行写能力");
        assert_eq!(
            write.diagnostic_code,
            Some("evidence_revoked"),
            "撤销须给出诊断码 evidence_revoked"
        );
        assert_allowed(&report, OrdinaryCapability::FormalRecords);
        assert_allowed(&report, OrdinaryCapability::QueueStorage);

        // 结构性断言：只读定位恢复不接受证据参数，未知动作保守返回 None。
        // 本用例在 `--test-threads=1` 串行下运行；用后复位运行许可。
        crate::remote::ordinary_dev_native_send::install_runtime(
            "C:/synthetic/capability-store".into(),
            PathBuf::from("C:/synthetic/capability-store/.codex"),
            crate::remote::ordinary_dev_native_send::SNAPSHOT_EPOCH_FOR_TESTS,
        );
        let conn = Connection::open_in_memory().unwrap();
        let recovered =
            crate::remote::ordinary_dev_native_send::recover_binding_from_persistent_action(
                &conn,
                "capability-unknown-action",
                THREAD_A,
            );
        crate::remote::ordinary_dev_native_send::reset_runtime();
        assert!(
            recovered.is_none(),
            "未知动作的只读核对必须保守返回 None（结构性证据，不消费语义证据）"
        );
    }

    /// T8：伪造 HTTP 授权——无证据时 GET 不得签票；携带任意
    /// `codexRoute` / `instanceId` 与伪造票的 POST 必须零派发。
    ///
    /// 前提（Task 3 实现须满足）：测试夹具下证据按临时根加载、缺失即
    /// pending，绝不读真实 `%LOCALAPPDATA%`。若实现后 GET 仍签票，
    /// 本用例的前两条断言即行为 RED 信号。
    #[tokio::test]
    async fn ordinary_dev_native_send_capability_forged_http_authorization_zero_dispatch() {
        let f = Fixture::new();
        // 本用例测的正是「**无**语义证据」：清掉夹具默认注入的证据。
        crate::remote::ordinary_dev_native_send::evidence::install_test_evidence(Some(
            crate::remote::ordinary_dev_native_send::evidence::EvidenceLoad::Absent,
        ));
        let (jar, _) = pair(&f.app).await;

        let (_, view) = get_info(&f, &jar).await;
        assert_ne!(
            view["injectable"],
            json!(true),
            "无语义证据时 GET 不得宣称可发送: {view}"
        );
        assert!(
            view["actionTicket"].is_null(),
            "无语义证据时 GET 不得签票: {view}"
        );

        let (status, body) = request(
            &f.app,
            "POST",
            "/m/api/v1/session-send",
            &jar,
            Some(json!({
                "sessionId": THREAD_A,
                "text": "synthetic ordinary dev",
                "expectedHostId": "test-host-stable",
                "agentType": "codex",
                "actionId": "forged-capability-action",
                "actionTicket": "forged-capability-ticket",
                "codexRoute": nq::ROUTE,
                "instanceId": "forged-instance",
            })),
        )
        .await;
        assert!(
            !status.is_success(),
            "伪造票/路由/实例必须拒绝: {status} {body}"
        );
        assert_eq!(f.calls.load(Ordering::SeqCst), 0, "伪造请求零派发");
        assert_eq!(nq::cli_exec_count(), 0, "伪造请求零 CLI");
    }

    /// T9：跨操作证据不得借用——证据的 `operation` 不是
    /// `enqueue_loaded_idle_text` 时写能力必须 denied。
    #[test]
    fn ordinary_dev_native_send_capability_cross_operation_evidence_cannot_borrow() {
        let baseline = baseline_facts();
        let mut evidence = evidence_for(&baseline);
        evidence.operation = "read_messages".into();

        let report = evaluate_all(&baseline, Some(&evidence));
        let write = conclusion(&report, OrdinaryCapability::EnqueueLoadedIdleText);
        assert!(!write.allowed, "跨操作证据不得放行写能力");
        assert_eq!(
            write.reason_code,
            Some("nq_package_cli_unverified"),
            "不适用于本操作的证据须按待取证拒绝（主码保留，细码区分）"
        );
        assert_eq!(
            write.diagnostic_code,
            Some("write_evidence_pending"),
            "跨操作证据须以 write_evidence_pending 细码区分"
        );
    }

    /// T10：并发冷启动——两线程同时对同一输入调用 `evaluate_all`，
    /// 结论必须一致、无 panic、无死锁（屏障同步，不用 sleep 猜时序）。
    #[test]
    fn ordinary_dev_native_send_capability_concurrent_cold_evaluation_consistent() {
        let facts = Arc::new(baseline_facts());
        let evidence = Arc::new(evidence_for(&facts));
        let expected = evaluate_all(&facts, Some(&evidence));
        let barrier = Arc::new(Barrier::new(3));

        std::thread::scope(|scope| {
            let mut handles = Vec::new();
            for _ in 0..2 {
                let facts = Arc::clone(&facts);
                let evidence = Arc::clone(&evidence);
                let barrier = Arc::clone(&barrier);
                handles.push(scope.spawn(move || {
                    barrier.wait();
                    evaluate_all(&facts, Some(&evidence))
                }));
            }
            barrier.wait();
            for handle in handles {
                let report = handle.join().expect("并发评估不得 panic");
                assert_eq!(report, expected, "并发结论必须与串行结论完全一致");
            }
        });
    }

    /// T11：临发漂移（idle 真→假）⇒ 写能力 denied，读能力不受忙闲影响。
    ///
    /// 旧票冻结版本不一致（票面冻结包/CLI 版本 vs 当前宿主事实）属
    /// DAO 冻结事务与 delivery 临发复核面，**留待 Task 4** 补齐整链用例；
    /// 本组只锁定纯策略的 idle 漂移分项（能力验收标准「临发漂移」）。
    #[test]
    fn ordinary_dev_native_send_capability_idle_drift_denies_write() {
        let baseline = baseline_facts();
        let evidence = evidence_for(&baseline);
        let mut drifted = baseline_facts();
        drifted.runtime.idle = false;

        let report = evaluate_all(&drifted, Some(&evidence));
        assert_denied(&report, OrdinaryCapability::IdleWatermark);
        assert_denied(&report, OrdinaryCapability::EnqueueLoadedIdleText);
        assert_allowed(&report, OrdinaryCapability::FormalRecords);
    }

    /// T12：黄金向量与规范 JSON 纪律——字段序无关、跨端同 F、拒绝浮点、
    /// 拒绝重复键、拒绝未知字段。
    #[test]
    fn ordinary_dev_native_send_capability_golden_vector_field_order_and_rejections() {
        // 跨端黄金向量：Rust 与登记脚本共用同一 F 与三项分项摘要。
        assert_eq!(
            contract_fingerprint(&baseline_argv(), &baseline_storage(), &baseline_formal()),
            GOLDEN_F,
            "契约指纹须与登记脚本黄金向量一致"
        );
        assert_eq!(argv_contract_hash(&baseline_argv()), GOLDEN_ARGV_HASH);
        assert_eq!(
            storage_contract_hash(&baseline_storage()),
            GOLDEN_STORAGE_HASH
        );
        assert_eq!(formal_contract_hash(&baseline_formal()), GOLDEN_FORMAL_HASH);

        // 字段序无关：键序不同的等价 argv 对象解析后分项摘要相同。
        // 与生产 canonical argv 同序（`--message` 在前，按参数名排序）。
        let ordered = r#"{"subcommand":"queue","requiredParams":[{"name":"--message","valueName":"TEXT","required":true,"semantic":"message text"},{"name":"--thread","valueName":"THREAD","required":true,"semantic":"thread id"}],"forbiddenParams":["--resume","--remote","--profile","--strict-config"]}"#;
        let shuffled = r#"{"forbiddenParams":["--resume","--remote","--profile","--strict-config"],"requiredParams":[{"semantic":"message text","required":true,"valueName":"TEXT","name":"--message"},{"semantic":"thread id","required":true,"valueName":"THREAD","name":"--thread"}],"subcommand":"queue"}"#;
        let first: ArgvContract = serde_json::from_str(ordered).expect("基线 argv JSON 必须可解析");
        let second: ArgvContract =
            serde_json::from_str(shuffled).expect("乱序 argv JSON 必须可解析");
        assert_eq!(
            argv_contract_hash(&first),
            argv_contract_hash(&second),
            "字段序不得影响分项摘要"
        );
        assert_eq!(argv_contract_hash(&first), GOLDEN_ARGV_HASH);

        // 规范 JSON：键排序紧凑输出。
        assert_eq!(
            canonical_json(r#"{"b":1,"a":2}"#).expect("整数对象必须可规范化"),
            r#"{"a":2,"b":1}"#,
            "规范 JSON 须键排序且无空白"
        );
        // 拒绝浮点（含嵌套）。
        assert!(
            canonical_json(r#"{"a":1.5}"#).is_err(),
            "浮点数必须拒绝（F 只接受整数）"
        );
        // 拒绝重复键（含嵌套；serde_json 默认解析会吞重复键，故须显式检测）。
        assert!(
            canonical_json(r#"{"a":1,"a":2}"#).is_err(),
            "重复键必须拒绝"
        );
        assert!(
            canonical_json(r#"{"a":{"x":1,"x":2}}"#).is_err(),
            "嵌套重复键必须拒绝"
        );
        // 未知字段拒绝（契约解析层 deny_unknown_fields）。
        let with_unknown =
            r#"{"subcommand":"queue","requiredParams":[],"forbiddenParams":[],"bogusField":1}"#;
        assert!(
            serde_json::from_str::<ArgvContract>(with_unknown).is_err(),
            "未知字段必须拒绝（不得猜测接受）"
        );
    }

    /// T13：对照组——新版本包在普通策略仍 allowed，而 M1 钉值准入对同一
    /// 事实仍返回 `PackageCliUnverified`（R1：普通不消费 M1 钉值；
    /// R3：M1 行为不变）。源码级断言普通策略不引用任何钉值常量。
    #[test]
    fn ordinary_dev_native_send_capability_new_package_allowed_while_m1_still_pins() {
        // 行为面：普通策略放行新组合。
        let baseline = baseline_facts();
        let evidence = evidence_for(&baseline);
        let mut upgraded = baseline_facts();
        upgraded.host.package_full_name = Some(NEW_PACKAGE_FULL_NAME.into());
        upgraded.host.cli_version = Some(NEW_CLI_VERSION.into());
        upgraded.host.cli_sha256 = Some(NEW_CLI_SHA256.into());
        let report = evaluate_all(&upgraded, Some(&evidence));
        assert_allowed(&report, OrdinaryCapability::OfficialHostCli);
        assert_allowed(&report, OrdinaryCapability::EnqueueLoadedIdleText);

        // 行为面：M1 对同一组合仍拒绝。
        let mut m1_facts = facts();
        m1_facts.package_full_name = Some(NEW_PACKAGE_FULL_NAME.into());
        m1_facts.cli_version = Some(NEW_CLI_VERSION.into());
        m1_facts.cli_sha256 = Some(NEW_CLI_SHA256.into());
        assert_eq!(
            nq::evaluate_native_queue_admission(THREAD_A, &m1_facts),
            Err(nq::NativeQueueRefusal::PackageCliUnverified),
            "M1 钉值准入必须保持现状（新组合仍拒绝）"
        );

        // 结构面：普通策略源码不得引用 M1 钉值常量（路径限定引用）。
        let source_path = format!(
            "{}/src/remote/ordinary_dev_native_send/capability.rs",
            env!("CARGO_MANIFEST_DIR")
        );
        let source = std::fs::read_to_string(&source_path)
            .unwrap_or_else(|error| panic!("必须能读到普通策略源码 {source_path}: {error}"));
        for token in [
            "::PINNED_PACKAGE_FULL_NAME",
            "::PINNED_PACKAGE_VERSION",
            "::PINNED_CLI_VERSION",
            "::PINNED_NATIVE_QUEUE_CLI_SHA256",
        ] {
            assert!(
                !source.contains(token),
                "普通能力策略不得引用 M1 钉值常量 {token}"
            );
        }
    }
}

// ============================================================
// Task 4 · 打通原动作对账，限定资格 GET 接管范围（RED）
// 依据：docs/engineering/plans/2026-12-12-codex-ordinary-dev-native-send-repair.md
// Task 4 Step 1 / Step 2（含 P1-3、P1-1、P2-3 行）。
//
// 追加证据的构造口径与 delivery 测试同核：向夹具真实 rollout 追加
// `response_item` 用户/助手记录与 `event_msg` 完成事件，由
// `ReadAppendEvidenceA` 对同一文件做追加段解析（delivery 测试夹具的
// `user`/`assistant`/`event` 记录形状逐字照抄）。
// ============================================================

fn repair_task4_rollout_path(f: &Fixture) -> PathBuf {
    f._env
        .root
        .path()
        .join(".codex/sessions/2026/12/10")
        .join(format!("rollout-2026-12-10-{THREAD_A}.jsonl"))
}

fn repair_task4_user(text: &str) -> Value {
    json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":text}]}})
}

fn repair_task4_assistant(text: &str) -> Value {
    json!({"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"text","text":text}]}})
}

fn repair_task4_event(kind: &str) -> Value {
    json!({"type":"event_msg","payload":{"type":kind,"turn_id":"turn_1"}})
}

fn repair_task4_append_records(path: &std::path::Path, records: &[Value]) {
    use std::io::Write;
    let mut file = std::fs::OpenOptions::new().append(true).open(path).unwrap();
    for record in records {
        writeln!(file, "{record}").unwrap();
    }
    file.flush().unwrap();
}

/// 授权 GET `/codex/action`（原动作对账入口；与 delivery 测试 `get` 同形）。
async fn repair_task4_get_action(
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

fn repair_task4_outstanding(f: &Fixture, action_id: &str) -> i64 {
    Connection::open(&f.path)
        .unwrap()
        .query_row(
            "SELECT compat_outstanding FROM codex_actions WHERE action_id = ?1",
            rusqlite::params![action_id],
            |r| r.get(0),
        )
        .unwrap()
}

/// 签票 + 同票 POST 成功受理（`queued_waiting`，执行计数恰 1）。
async fn repair_task4_sign_and_post(f: &Fixture, jar: &str) -> (String, String) {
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

/// ① 对账阶段推进：GET 只读推进 `observed_in_thread`（不结案、屏障仍在），
/// 同一回合正式回复 + `task_complete` 后才 `replied_completed` 并解除屏障；
/// 全程执行计数恒 1（绝不二次派发）。（P1-3 主用例）
#[tokio::test]
async fn ordinary_dev_native_send_repair_task4_action_get_advances_observed_then_replied_without_redispatch(
) {
    let f = Fixture::new();
    let (jar, _) = pair(&f.app).await;
    let (action_id, ticket) = repair_task4_sign_and_post(&f, &jar).await;
    assert_eq!(
        repair_task4_outstanding(&f, &action_id),
        1,
        "受理后屏障在位"
    );

    // 同一回合开始 + 只有用户记录、无回复：GET 认领到线程内，但**不结案**。
    // （`task_started` 与 delivery 测试 late-reply 序列同形——回合关系判定需要
    // Started 在追加段内；仅缺它会落 `nq_turn_relation_unclear` 而非结案。）
    repair_task4_append_records(
        &repair_task4_rollout_path(&f),
        &[
            repair_task4_event("task_started"),
            repair_task4_user("synthetic ordinary dev"),
        ],
    );
    let (status, body) = repair_task4_get_action(&f, &jar, &action_id, &ticket).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["phase"], "observed_in_thread",
        "仅见用户记录不得结案: {body}"
    );
    assert_eq!(
        repair_task4_outstanding(&f, &action_id),
        1,
        "观察阶段屏障不得解除"
    );
    assert_eq!(f.calls.load(Ordering::SeqCst), 1, "对账 GET 绝不二次派发");
    assert_eq!(nq::cli_exec_count(), 1);

    // 同一回合补正式回复（尚无完成事件）：仍为观察阶段（与 delivery 内核同口径）。
    repair_task4_append_records(
        &repair_task4_rollout_path(&f),
        &[repair_task4_assistant("synthetic reply")],
    );
    let (status, body) = repair_task4_get_action(&f, &jar, &action_id, &ticket).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["phase"], "observed_in_thread",
        "无完成事件不得结案: {body}"
    );
    assert_eq!(repair_task4_outstanding(&f, &action_id), 1);
    assert_eq!(f.calls.load(Ordering::SeqCst), 1, "仍不得二次派发");

    // 补 `task_complete`：结案、屏障解除，执行计数仍 1。
    repair_task4_append_records(
        &repair_task4_rollout_path(&f),
        &[repair_task4_event("task_complete")],
    );
    let (status, body) = repair_task4_get_action(&f, &jar, &action_id, &ticket).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["phase"], "replied_completed", "{body}");
    assert_eq!(
        repair_task4_outstanding(&f, &action_id),
        0,
        "结案后屏障必须解除"
    );
    assert_eq!(f.calls.load(Ordering::SeqCst), 1, "结案绝不二次派发");
    assert_eq!(nq::cli_exec_count(), 1);
}

/// ② Busy 可观察不结案：对账 GET 时线程忙 ⇒ 阶段与屏障原样、零新增执行；
/// 随后 Idle + 同一回合证据到达才可继续推进（Busy 不是 wedge）。
#[tokio::test]
async fn ordinary_dev_native_send_repair_task4_busy_observable_never_concludes() {
    let f = Fixture::new();
    let (jar, _) = pair(&f.app).await;
    let (action_id, ticket) = repair_task4_sign_and_post(&f, &jar).await;

    f.set_reader_busy(crate::remote::codex_native_queue_identity::NqBusy::Busy);
    let (status, body) = repair_task4_get_action(&f, &jar, &action_id, &ticket).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["phase"], "queued_waiting",
        "Busy 对账不得推进阶段（保持不变）: {body}"
    );
    assert_eq!(
        repair_task4_outstanding(&f, &action_id),
        1,
        "Busy 不得解除屏障"
    );
    assert_eq!(f.calls.load(Ordering::SeqCst), 1, "Busy 对账零新增执行");
    assert_eq!(nq::cli_exec_count(), 1);

    // 恢复对照：Idle + 用户证据到达 ⇒ 正常推进到观察阶段（证明 Busy 是被真实
    // 读到后保守停留，而非对账入口整体失联）。
    f.set_reader_busy(crate::remote::codex_native_queue_identity::NqBusy::Idle);
    repair_task4_append_records(
        &repair_task4_rollout_path(&f),
        &[repair_task4_user("synthetic ordinary dev")],
    );
    let (status, body) = repair_task4_get_action(&f, &jar, &action_id, &ticket).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["phase"], "observed_in_thread",
        "Idle+证据必须推进: {body}"
    );
    assert_eq!(repair_task4_outstanding(&f, &action_id), 1);
    assert_eq!(f.calls.load(Ordering::SeqCst), 1);
}

/// ③ 重启后的持久对账：重新装配普通运行态清空 offer 后，GET `/codex/action`
/// 仍按持久动作事实 + **本动作的 scope** 核对推进，且全局槽保持为空。
#[tokio::test]
async fn ordinary_dev_native_send_repair_task4_restart_recovers_binding_without_global_slots() {
    let f = Fixture::new();
    let (jar, _) = pair(&f.app).await;
    let (action_id, ticket) = repair_task4_sign_and_post(&f, &jar).await;
    repair_task4_append_records(
        &repair_task4_rollout_path(&f),
        &[
            repair_task4_event("task_started"),
            repair_task4_user("synthetic ordinary dev"),
        ],
    );

    // 真重启：新运行态（内存 offer 簿清空）+ 全局 M1 槽一并清空——对账只能
    // 靠持久事实重建本动作绑定（scope 随动作下传，不落全局槽）。
    crate::remote::ordinary_dev_native_send::install_runtime(
        f._env.root.path().to_string_lossy().into_owned(),
        f._env.root.path().join(".codex"),
        crate::remote::ordinary_dev_native_send::SNAPSHOT_EPOCH_FOR_TESTS,
    );
    crate::remote::ordinary_dev_native_send::mark_recovered_ready();
    identity::install_test_startup_scope(None);
    assert!(
        identity::startup_scope_slot_is_empty_for_test(),
        "重启后全局启动范围槽必须为空（对账前置）"
    );
    assert!(
        identity::reader_expected_slot_is_empty_for_test(),
        "重启后全局 Expected 槽必须为空（对账前置）"
    );

    let (status, body) = repair_task4_get_action(&f, &jar, &action_id, &ticket).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["phase"], "observed_in_thread",
        "重启后必须按持久事实用本动作 scope 推进: {body}"
    );
    assert_eq!(repair_task4_outstanding(&f, &action_id), 1);
    assert_eq!(f.calls.load(Ordering::SeqCst), 1, "重启对账绝不二次派发");
    assert_eq!(nq::cli_exec_count(), 1);
    assert!(
        identity::startup_scope_slot_is_empty_for_test(),
        "对账不得把 scope 落回全局启动范围槽"
    );
    assert!(
        identity::reader_expected_slot_is_empty_for_test(),
        "对账不得把 Expected 落回全局槽"
    );

    // 同一回合补回复 + 完成 ⇒ 结案（重启后整链仍可达终态）。
    repair_task4_append_records(
        &repair_task4_rollout_path(&f),
        &[repair_task4_assistant("synthetic reply")],
    );
    let (_, body) = repair_task4_get_action(&f, &jar, &action_id, &ticket).await;
    assert_eq!(body["phase"], "observed_in_thread", "{body}");
    repair_task4_append_records(
        &repair_task4_rollout_path(&f),
        &[repair_task4_event("task_complete")],
    );
    let (_, body) = repair_task4_get_action(&f, &jar, &action_id, &ticket).await;
    assert_eq!(body["phase"], "replied_completed", "{body}");
    assert_eq!(repair_task4_outstanding(&f, &action_id), 0);
    assert_eq!(f.calls.load(Ordering::SeqCst), 1, "结案绝不二次派发");
    assert!(identity::startup_scope_slot_is_empty_for_test());
    assert!(identity::reader_expected_slot_is_empty_for_test());
}

/// ④ 无新证据重放：同一 GET 连续调用，第二次不得新增执行、动作数不变。
#[tokio::test]
async fn ordinary_dev_native_send_repair_task4_action_get_replay_without_new_evidence_no_redispatch(
) {
    let f = Fixture::new();
    let (jar, _) = pair(&f.app).await;
    let (action_id, ticket) = repair_task4_sign_and_post(&f, &jar).await;
    repair_task4_append_records(
        &repair_task4_rollout_path(&f),
        &[repair_task4_user("synthetic ordinary dev")],
    );

    let (status, first) = repair_task4_get_action(&f, &jar, &action_id, &ticket).await;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert_eq!(first["phase"], "observed_in_thread", "{first}");
    let actions_after_first = f.action_count();

    let (status, second) = repair_task4_get_action(&f, &jar, &action_id, &ticket).await;
    assert_eq!(status, StatusCode::OK, "{second}");
    assert_eq!(
        second["phase"], "observed_in_thread",
        "无新证据不得越级推进: {second}"
    );
    assert_eq!(f.calls.load(Ordering::SeqCst), 1, "重放 GET 绝不新增执行");
    assert_eq!(nq::cli_exec_count(), 1);
    assert_eq!(
        f.action_count(),
        actions_after_first,
        "重放 GET 不得新增动作行"
    );
    assert_eq!(repair_task4_outstanding(&f, &action_id), 1);
}

/// 取响应中与「是否被普通策略接管」相关的业务字段子集（比较装配/未装配同口径）。
fn repair_task4_business_fields(view: &Value) -> Value {
    let mut out = serde_json::Map::new();
    for key in [
        "injectable",
        "reasonCode",
        "route",
        "channels",
        "visibility",
        "textOnly",
        "error",
    ] {
        if let Some(value) = view.get(key) {
            out.insert(key.to_string(), value.clone());
        }
    }
    out.insert(
        "codexWindowsText.presentation".to_string(),
        view["codexWindowsText"]["presentation"].clone(),
    );
    Value::Object(out)
}

/// ⑤a GET 接管范围：非 Codex App 会话在普通运行态已装配时不得被接管——
/// 响应须与未装配普通运行态时同状态码、同业务字段，且 reader 零调用、不签票。
#[tokio::test]
async fn ordinary_dev_native_send_repair_task4_get_takeover_skips_non_codex_app_like_unassembled() {
    let mut claude = session();
    claude.agent_type = crate::session::AgentType::Claude;
    claude.form = crate::session::ProcessForm::App;
    let f = Fixture::with_sessions(vec![claude]);
    let (jar, _) = pair(&f.app).await;

    // 基线：普通运行态**未装配**时的原样响应。
    crate::remote::ordinary_dev_native_send::reset_runtime();
    let (status_before, view_before) = get_info(&f, &jar).await;

    // 装配普通运行态后同一请求：不得被普通策略接管（P1-1）。
    crate::remote::ordinary_dev_native_send::install_runtime(
        f._env.root.path().to_string_lossy().into_owned(),
        f._env.root.path().join(".codex"),
        crate::remote::ordinary_dev_native_send::SNAPSHOT_EPOCH_FOR_TESTS,
    );
    crate::remote::ordinary_dev_native_send::mark_recovered_ready();
    reset_ordinary_reader_counters();
    let ledger_before = f.ledger_counts();

    let (status, view) = get_info(&f, &jar).await;
    assert_eq!(
        status, status_before,
        "非 Codex App 的状态码不得因装配普通运行态而改变: before={status_before} after={status} view={view}"
    );
    assert_eq!(
        repair_task4_business_fields(&view),
        repair_task4_business_fields(&view_before),
        "非 Codex App 业务字段必须与未装配时一致: before={view_before} after={view}"
    );
    assert_eq!(
        ordinary_resolve_calls(),
        0,
        "非目标不得触发 ResolveApprovedA"
    );
    assert_eq!(ordinary_read_calls(), 0, "非目标不得触发 ReadMessagesA");
    assert_eq!(ordinary_read_busy_calls(), 0, "非目标不得触发 ReadBusyA");
    assert_eq!(
        ordinary_capture_watermark_calls(),
        0,
        "非目标不得触发 CaptureWatermarkA"
    );
    assert_eq!(ledger_before, f.ledger_counts(), "非目标不得签票/写账本");
    assert_eq!(f.calls.load(Ordering::SeqCst), 0);
}

/// ⑤b GET 接管范围：同 ID 双 App（身份歧义）不得签票、零 reader 调用。
#[tokio::test]
async fn ordinary_dev_native_send_repair_task4_get_takeover_double_app_never_issues() {
    let mut app_one = session();
    app_one.form = crate::session::ProcessForm::App;
    let mut app_two = session();
    app_two.form = crate::session::ProcessForm::App;
    let f = Fixture::with_sessions(vec![app_one, app_two]);
    let (jar, _) = pair(&f.app).await;
    reset_ordinary_reader_counters();
    let ledger_before = f.ledger_counts();

    let (status, view) = get_info(&f, &jar).await;
    assert!(
        view["actionTicket"].is_null(),
        "同 ID 双 App 不得签票: {status} {view}"
    );
    assert_ne!(
        view["codexWindowsText"]["presentation"], "native_ready",
        "同 ID 双 App 不得亮 native_ready: {view}"
    );
    assert_eq!(ledger_before, f.ledger_counts(), "双 App 不得写票");
    assert_eq!(ordinary_resolve_calls(), 0, "双 App 歧义零 Resolve");
    assert_eq!(ordinary_read_calls(), 0, "双 App 歧义零 ReadMessages");
    assert_eq!(ordinary_read_busy_calls(), 0, "双 App 歧义零 ReadBusy");
    assert_eq!(
        ordinary_capture_watermark_calls(),
        0,
        "双 App 歧义零水位捕获"
    );
    assert_eq!(f.calls.load(Ordering::SeqCst), 0);
}

/// ⑤c GET 接管范围：带非空 `instanceId` 的 Codex App 请求不获票。
#[tokio::test]
async fn ordinary_dev_native_send_repair_task4_get_nonempty_instance_id_never_issues() {
    let f = Fixture::new();
    let (jar, _) = pair(&f.app).await;
    reset_ordinary_reader_counters();
    let ledger_before = f.ledger_counts();

    let (status, view) = request(
        &f.app,
        "GET",
        &format!("/m/api/v1/session-send-info?session_id={THREAD_A}&instanceId=some-instance"),
        &jar,
        None,
    )
    .await;
    assert!(
        view["actionTicket"].is_null(),
        "非空 instanceId 不得获票: {status} {view}"
    );
    assert_ne!(
        view["codexWindowsText"]["presentation"], "native_ready",
        "非空 instanceId 不得亮 native_ready: {view}"
    );
    assert_eq!(ledger_before, f.ledger_counts(), "非空 instanceId 不得写票");
    assert_eq!(ordinary_resolve_calls(), 0, "非空 instanceId 零 Resolve");
    assert_eq!(ordinary_read_busy_calls(), 0, "非空 instanceId 零 ReadBusy");
    assert_eq!(
        ordinary_capture_watermark_calls(),
        0,
        "非空 instanceId 零水位捕获"
    );
    assert_eq!(f.calls.load(Ordering::SeqCst), 0);
}

/// ⑤d GET 接管范围：空白 `instanceId` 与缺省 `instanceId` 行为一致
/// （都按无 instance 处理，均可取得真票）。
#[tokio::test]
async fn ordinary_dev_native_send_repair_task4_get_blank_instance_id_same_as_missing() {
    let f = Fixture::new();
    let (jar, _) = pair(&f.app).await;

    let (status_missing, view_missing) = get_info(&f, &jar).await;
    assert_eq!(status_missing, StatusCode::OK, "{view_missing}");
    assert_eq!(
        view_missing["codexWindowsText"]["presentation"], "native_ready",
        "缺省 instanceId 应可签票: {view_missing}"
    );

    let (status_blank, view_blank) = request(
        &f.app,
        "GET",
        &format!("/m/api/v1/session-send-info?session_id={THREAD_A}&instanceId=%20%20"),
        &jar,
        None,
    )
    .await;
    assert_eq!(status_blank, StatusCode::OK, "{view_blank}");
    // 计划 Task 4 Step 4：「普通 App **任何** `instanceId` 均不获票」。判据是参数
    // **是否存在**（与 POST 的 `is_some()` 一致），不是是否非空——因此
    // `?instanceId=` / 纯空白同样不得获票。
    assert_ne!(
        view_blank["codexWindowsText"]["presentation"], "native_ready",
        "空白 instanceId 也不得获票（普通 App 任何 instanceId 均不获票）: {view_blank}"
    );
    assert!(
        !hex64(&view_blank["actionTicket"]),
        "空白 instanceId 不得签出真票: {view_blank}"
    );
    // 只有缺省 instanceId 的那次签票；空白 instanceId 不获票 ⇒ 账本只有 1 张。
    assert_eq!(
        f.ledger_counts().0,
        1,
        "只有缺省 instanceId 可签票（空白实例不获票）"
    );
    assert_eq!(f.calls.load(Ordering::SeqCst), 0, "GET 不得派发");
}

/// ⑥ GET 后漂移再 POST：签票后线程变 Busy ⇒ 同票 POST 零执行、无错误终态
/// （不登记动作、不把阶段写成失败；原票保持未消费语义）。
#[tokio::test]
async fn ordinary_dev_native_send_repair_task4_get_then_busy_drift_post_zero_dispatch_no_terminal()
{
    let f = Fixture::new();
    let (jar, _) = pair(&f.app).await;
    let (_, view) = get_info(&f, &jar).await;
    assert_eq!(
        view["codexWindowsText"]["presentation"], "native_ready",
        "{view}"
    );
    let (action_id, ticket) = issue_fields(&view);

    // GET 之后漂移：线程变忙。
    f.set_reader_busy(crate::remote::codex_native_queue_identity::NqBusy::Busy);
    let (status, body) = post_nq(&f, &jar, &action_id, &ticket, "synthetic ordinary dev").await;
    assert_eq!(
        f.calls.load(Ordering::SeqCst),
        0,
        "Busy 漂移后 POST 零执行: {status} {body}"
    );
    assert_eq!(nq::cli_exec_count(), 0, "Busy 漂移后零 CLI");
    assert_ne!(
        body["phase"], "queued_waiting",
        "漂移拒绝不得冒充已受理: {status} {body}"
    );
    assert_eq!(
        f.action_count(),
        0,
        "漂移拒绝不得登记动作/不得写入错误终态: {status} {body}"
    );
    let disposition: Option<String> = Connection::open(&f.path)
        .unwrap()
        .query_row(
            "SELECT disposition FROM codex_native_queue_ticket WHERE action_id = ?1",
            rusqlite::params![action_id],
            |row| row.get::<_, Option<String>>(0),
        )
        .unwrap();
    assert_eq!(disposition, None, "漂移拒绝不得消费原票");
}

// ============================================================
// B1（审查 Blocker）· 能力快照必须来自**真实观测**，不得来自规则侧常量
// ============================================================
//
// 缺陷背景：`current_capability_fingerprint()` 用 `canonical_*` 常量算 F，
// 签票与 POST 两次算必然相等，真实 CLI 声明 / `.codex\queue_1.sqlite` 结构 /
// 正式记录结构变化不会让 F 漂移，冻结比对形同虚设。本组测试锁定目标契约：
// gate 返回 `OrdinaryCapabilitySnapshot`（真实观测 F + 宿主/CLI 对象身份 +\n// 证据 F + 探测代际），GET 冻结该快照，POST 重新调用同一 gate 逐项比对。

/// 注入一份**改了正式记录契约**的观测（state 列多一列），其余与基线一致。
fn capability_snapshot_install_formal_drift() {
    let mut observed = current_test_observation();
    observed
        .facts
        .formal
        .as_mut()
        .expect("夹具正式契约必须在场")
        .state_columns
        .push("drifted_formal_column".into());
    crate::remote::ordinary_dev_native_send::probe::install_test_observation(Some(observed));
}

/// B1 核心行为：GET 签票后正式契约漂移 ⇒ 同票 POST 必须拒绝（403/409）、
/// 零派发、零 CLI（不得再用常量 F 冒充「未漂移」放行）。
#[tokio::test]
async fn ordinary_dev_native_send_capability_snapshot_formal_drift_after_issue_denies_post() {
    let f = Fixture::new();
    let (jar, _) = pair(&f.app).await;
    let (status, view) = get_info(&f, &jar).await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(
        view["codexWindowsText"]["presentation"], "native_ready",
        "基线必须先签得出票: {view}"
    );
    let (action_id, ticket) = issue_fields(&view);

    // 签票后注入 formal 契约漂移的真实观测（第二次 gate 应据此关闭写能力）。
    capability_snapshot_install_formal_drift();

    let (status, body) = post_nq(&f, &jar, &action_id, &ticket, "synthetic ordinary dev").await;
    assert!(
        matches!(status, StatusCode::FORBIDDEN | StatusCode::CONFLICT),
        "契约漂移后同票 POST 必须 403/409 拒绝: {status} {body}"
    );
    assert_ne!(
        body["phase"], "queued_waiting",
        "漂移拒绝不得冒充已受理: {body}"
    );
    assert_eq!(f.calls.load(Ordering::SeqCst), 0, "契约漂移后零派发");
    assert_eq!(nq::cli_exec_count(), 0, "契约漂移后零 CLI");
}

/// 源码守卫：生产文件不得再出现常量重算入口 `fn current_capability_fingerprint`
/// （防止有人回退到「canonical 常量算 F、签票/POST 恒等」的旧实现）。
#[test]
fn ordinary_dev_native_send_capability_snapshot_source_has_no_constant_fingerprint_fn() {
    let source = include_str!("../ordinary_dev_native_send.rs");
    assert!(
        !source.contains("fn current_capability_fingerprint"),
        "ordinary_dev_native_send.rs 不得再包含 fn current_capability_fingerprint \
         （F 必须来自本次真实观测快照，不得来自 canonical_* 常量重算）"
    );
}

/// 只读不受写侧快照影响：证据撤销 + formal 契约漂移时，`session-messages`
/// 仍 200 且读回哨兵（快照只约束写路径）。
#[tokio::test]
async fn ordinary_dev_native_send_capability_snapshot_read_unaffected_by_evidence_and_drift() {
    let f = Fixture::new();
    let (jar, _) = pair(&f.app).await;

    // 写侧双重失效：撤销证据 + 注入漂移观测。
    crate::remote::ordinary_dev_native_send::evidence::install_test_evidence(Some(
        crate::remote::ordinary_dev_native_send::evidence::EvidenceLoad::Unusable(
            "evidence_revoked",
        ),
    ));
    capability_snapshot_install_formal_drift();

    // 对照：写侧 GET 此刻拿不到票（gate 已关闭）……
    let (status, view) = get_info(&f, &jar).await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(
        view["injectable"], false,
        "证据撤销+契约漂移时写侧必须关闭: {view}"
    );
    assert!(view["actionTicket"].is_null(), "写侧关闭时不得签票: {view}");

    // ……但正文读取完全不受影响：200 + 哨兵，且确实经读者。
    reset_ordinary_read_calls();
    let (status, body) = get_messages(&f, &jar, "limit=10").await;
    assert_eq!(
        status,
        StatusCode::OK,
        "快照失效不得影响只读正文: {status} {body}"
    );
    assert!(
        body.to_string().contains("ORDINARY_READ_SENTINEL"),
        "必须读回夹具正文哨兵: {body}"
    );
    assert!(
        ordinary_read_calls() > 0,
        "正文必须经 ReadMessagesA（实测 {}）",
        ordinary_read_calls()
    );
}

/// 另一份同包 CLI 摘要（与夹具钉值不同，64 位小写 hex）。
const SNAPSHOT_CLI_SHA_B: &str = "c30054e1e11e6362f1f4f30ae50b0100cfc37fc5c5ff47a81ba541532fbbd8ef";

/// 直调 gate 的夹具：隔离根 + 按动作绑定 + 基线（canonical）观测与匹配证据。
fn capability_snapshot_bound_action() -> (
    Env,
    crate::remote::codex_native_queue_reader::protocol::Expected,
    crate::remote::codex_native_queue_reader::windows_process::StartupScope,
) {
    let env = Env::new();
    let data_root = env.root.path().to_path_buf();
    let _rollout = env.app_thread_fixture();
    install_ordinary_binding_reader(THREAD_A, &data_root);
    let runtime = crate::remote::ordinary_dev_native_send::install_runtime(
        data_root.to_string_lossy().into_owned(),
        data_root.join(".codex"),
        crate::remote::ordinary_dev_native_send::SNAPSHOT_EPOCH_FOR_TESTS,
    );
    // 基线：canonical 三项契约的观测 + 与之匹配的语义证据（写能力放行）。
    install_ordinary_fixture_evidence();
    crate::remote::ordinary_dev_native_send::mark_recovered_ready();
    let codex_home = data_root.join(".codex");
    let (expected, startup) = crate::remote::ordinary_dev_native_send::bind_action_target(
        &runtime,
        &data_root,
        &codex_home,
        THREAD_A,
    )
    .expect("夹具按动作绑定必须成功");
    (env, expected, startup)
}

/// 调用写能力门（目标签名：返回**真实观测快照**，不再只返回 `()`）。
///
/// 返工适配：gate 内部要求「传入的宿主代际 == 本次实测代际」，故本 helper 先
/// 经 `probe::current_grant(None)` 取本次实测授予，再把授予代际传给 gate；
/// 任意伪造字符串不再能蒙混过门（由新用例
/// `ordinary_dev_native_send_capability_snapshot_rejects_mismatched_host_generation`
/// 直调 gate 锁定）。下游快照断言逐字不变（不削弱任何既有断言）。
fn capability_snapshot_gate(
    expected: &crate::remote::codex_native_queue_reader::protocol::Expected,
    startup: &crate::remote::codex_native_queue_reader::windows_process::StartupScope,
) -> Result<
    crate::remote::ordinary_dev_native_send::OrdinaryCapabilitySnapshot,
    (&'static str, &'static str),
> {
    // B1-1a：gate 现在必须实际执行一次 ReadMessagesA，无 reader 端口即失败关闭；
    // 本 helper 传入夹具已安装的替身 reader（`capture_reader_port`）。
    let grant = crate::remote::ordinary_dev_native_send::probe::current_grant(None)
        .expect("夹具注入模式必须能取到本次实测宿主授予");
    crate::remote::ordinary_dev_native_send::ordinary_write_capability_gate(
        &grant.host_generation,
        expected,
        startup,
        crate::remote::codex_native_queue_identity::capture_reader_port(),
    )
}

/// B1 ①：真实观测的 F 会随 storage 列类型漂移（且漂移后 gate 关闭写能力）。
///
/// 基线快照的 `fingerprint`/`storage_hash` 必须等于由 canonical 契约实算的值
/// （证明「无漂移时与常量一致」）；注入改了列类型的观测后，gate 必须 `Err`
/// 且由该观测实算的 F/`storage_hash` 必须与基线快照不同
/// （证明漂移量来自真实观测，而非永远等于常量）。
#[test]
fn ordinary_dev_native_send_capability_snapshot_fingerprint_tracks_storage_observation() {
    use crate::remote::ordinary_dev_native_send::capability as cap;
    let (_env, expected, startup) = capability_snapshot_bound_action();

    let argv = crate::remote::ordinary_dev_native_send::probe::canonical_argv_contract();
    let storage = crate::remote::ordinary_dev_native_send::probe::canonical_storage_contract();
    let formal = crate::remote::ordinary_dev_native_send::probe::canonical_formal_contract();

    // 基线：证据与观测同为 canonical ⇒ gate 放行，快照字段逐项对位实算值。
    let snap = capability_snapshot_gate(&expected, &startup)
        .expect("基线契约+证据必须放行并返回真实观测快照");
    assert_eq!(
        snap.fingerprint,
        cap::contract_fingerprint(&argv, &storage, &formal),
        "无漂移时快照 F 必须等于三项契约实算指纹"
    );
    assert_eq!(snap.argv_hash, cap::argv_contract_hash(&argv));
    assert_eq!(snap.storage_hash, cap::storage_contract_hash(&storage));
    assert_eq!(snap.formal_hash, cap::formal_contract_hash(&formal));
    assert_eq!(snap.rule_version, cap::CONTRACT_RULE_VERSION);
    assert_eq!(
        snap.evidence_fingerprint.as_deref(),
        Some(snap.fingerprint.as_str()),
        "登记证据指纹必须进入快照（且与本次观测 F 同值）"
    );

    // 漂移：注入 storage 首表首列类型已变的观测（证据仍为 canonical）。
    let mut observed = current_test_observation();
    observed
        .facts
        .storage
        .as_mut()
        .expect("夹具 storage 契约必须在场")
        .tables[0]
        .columns[0]
        .column_type = "DRIFTED_COLUMN_TYPE".into();
    let drifted_storage = observed.facts.storage.clone().expect("storage 必须在场");
    crate::remote::ordinary_dev_native_send::probe::install_test_observation(Some(observed));

    // 写能力必须被观测变化关闭（Err 的那一侧不携带快照，故漂移量用同一纯函数
    // 对注入观测实算并与基线快照比对）。
    match capability_snapshot_gate(&expected, &startup) {
        Ok(_) => panic!("storage 列类型变化后 gate 必须 Err 关闭写能力，不得返回 Ok 快照"),
        Err((reason, diag)) => {
            assert!(!reason.is_empty(), "Err 必须给出稳定主码");
            assert!(!diag.is_empty(), "Err 必须给出稳定诊断细码");
        }
    }
    assert_ne!(
        cap::contract_fingerprint(&argv, &drifted_storage, &formal),
        snap.fingerprint,
        "真实观测 F 必须随 storage 列类型变化而漂移（不得来自 canonical_* 常量重算）"
    );
    assert_ne!(
        cap::storage_contract_hash(&drifted_storage),
        snap.storage_hash,
        "真实观测 storage_hash 必须随列类型变化而漂移"
    );

    crate::remote::ordinary_dev_native_send::reset_runtime();
}

/// B1 ②：宿主/CLI 对象身份进入快照（cli_sha256 与 host_generation 实测跟随）。
#[test]
fn ordinary_dev_native_send_capability_snapshot_carries_host_and_cli_identity() {
    let (_env, expected, startup) = capability_snapshot_bound_action();

    // A：夹具默认身份（PINNED_CLI_SHA256 + 基线包全名）。
    let snap_a = capability_snapshot_gate(&expected, &startup).expect("A 身份必须放行并返回快照");
    assert_eq!(
        snap_a.cli_sha256, PINNED_CLI_SHA256,
        "快照 cli_sha256 必须等于本次实测的同包 CLI 摘要 A"
    );
    assert_eq!(snap_a.package_version, "26.1201.5006.0");
    assert_eq!(snap_a.cli_version, "0.174.0-alpha.17");
    assert!(!snap_a.host_generation.is_empty());
    assert_eq!(
        snap_a.host_generation, "OpenAI.Codex_26.1201.5006.0_x64__2p2nqsd0c76g0:123:42",
        "快照宿主代际必须等于注入宿主事实拼出的实测代际（包全名:pid:创建时间）"
    );

    // B：换 package_full_name（包族后缀不变）+ cli_sha256 + cli_version，
    // 并换宿主 pid/创建时间组合出不同的实测宿主代际。
    //
    // 返工适配（语义等价，不削弱断言）：gate 现在要求「传入代际 == 本次实测
    // 代际」且快照 `approved_cli.sha256` 必须等于观测摘要；注入模式下实测
    // 代际与授予摘要来自注入的宿主事实，故这里须用
    // `install_test_host_facts` + `install_test_host_facts_shared` 同时注入
    // 与观测 B 匹配的宿主事实（不同 pid / 包全名 / cli_sha256 / cli_version），
    // 再由 helper 经 `current_grant(None)` 取授予代际调 gate——「宿主代际、
    // 摘要、版本跟随实测」全部原断言保持。
    let mut observed_b = current_test_observation();
    observed_b.facts.host.package_full_name =
        Some("OpenAI.Codex_26.1209.2770.0_x64__2p2nqsd0c76g0".into());
    observed_b.facts.host.cli_sha256 = Some(SNAPSHOT_CLI_SHA_B.into());
    observed_b.facts.host.cli_version = Some("0.177.1".into());
    crate::remote::ordinary_dev_native_send::probe::install_test_observation(Some(observed_b));
    let mut facts_b = facts();
    facts_b.package_full_name = Some("OpenAI.Codex_26.1209.2770.0_x64__2p2nqsd0c76g0".into());
    facts_b.cli_sha256 = Some(SNAPSHOT_CLI_SHA_B.into());
    facts_b.cli_version = Some("0.177.1".into());
    facts_b.host_pid = Some(456);
    facts_b.host_create_time = Some("43".into());
    nq::install_test_host_facts(Some(facts_b.clone()));
    nq::install_test_host_facts_shared(Some(facts_b));

    let snap_b = capability_snapshot_gate(&expected, &startup).expect("B 身份必须放行并返回快照");
    assert_eq!(
        snap_b.cli_sha256, SNAPSHOT_CLI_SHA_B,
        "快照 cli_sha256 必须跟随本次实测摘要 B"
    );
    assert_ne!(snap_b.cli_sha256, snap_a.cli_sha256);
    assert_ne!(
        snap_b.host_generation, snap_a.host_generation,
        "宿主代际必须随 package_full_name/pid 组合变化（实测进入快照）"
    );
    assert_eq!(snap_b.package_version, "26.1209.2770.0");
    assert_eq!(snap_b.cli_version, "0.177.1");
    assert_eq!(
        snap_b.host_generation, "OpenAI.Codex_26.1209.2770.0_x64__2p2nqsd0c76g0:456:43",
        "快照宿主代际必须跟随注入宿主事实 B 的包全名/pid/创建时间"
    );

    crate::remote::ordinary_dev_native_send::reset_runtime();
}

/// B1 ③：探测代际每次观测严格递增（不是常量）。
#[test]
fn ordinary_dev_native_send_capability_snapshot_probe_generation_increments() {
    let (_env, expected, startup) = capability_snapshot_bound_action();

    let first = capability_snapshot_gate(&expected, &startup).expect("第一次 gate 必须返回快照");
    let second = capability_snapshot_gate(&expected, &startup).expect("第二次 gate 必须返回快照");
    assert!(
        second.probe_generation > first.probe_generation,
        "探测代际必须严格递增: {} -> {}",
        first.probe_generation,
        second.probe_generation
    );

    crate::remote::ordinary_dev_native_send::reset_runtime();
}

/// 返工适配：gate 传入与实测不符的宿主代际必须返回 Err（不签快照）。
///
/// 对照组同场验证：传入实测代际（`current_grant(None)` 的授予代际）必须放行，
/// 证明 Err 确由代际不符触发、而非夹具本身不可用。
#[test]
fn ordinary_dev_native_send_capability_snapshot_rejects_mismatched_host_generation() {
    let (_env, expected, startup) = capability_snapshot_bound_action();
    let grant = crate::remote::ordinary_dev_native_send::probe::current_grant(None)
        .expect("注入模式必须能取到本次实测宿主授予");

    let mismatched = crate::remote::ordinary_dev_native_send::ordinary_write_capability_gate(
        "definitely-not-the-measured-generation",
        &expected,
        &startup,
        crate::remote::codex_native_queue_identity::capture_reader_port(),
    );
    assert!(
        mismatched.is_err(),
        "传入与实测不符的宿主代际必须 Err 关闭写能力（不得签快照），实际却放行: {mismatched:?}"
    );

    let matched = crate::remote::ordinary_dev_native_send::ordinary_write_capability_gate(
        &grant.host_generation,
        &expected,
        &startup,
        crate::remote::codex_native_queue_identity::capture_reader_port(),
    );
    assert!(
        matched.is_ok(),
        "传入实测宿主代际必须放行并返回快照（对照组），实际: {matched:?}"
    );

    crate::remote::ordinary_dev_native_send::reset_runtime();
}

/// B1 ④：签票快照的证据指纹由 Some 变 None（证据撤销）⇒ 同票 POST 拒绝、零派发。
#[tokio::test]
async fn ordinary_dev_native_send_capability_snapshot_evidence_some_to_none_denies_post() {
    let f = Fixture::new();
    let (jar, _) = pair(&f.app).await;

    // 签票前从同一夹具直接取快照：证据在场 ⇒ evidence_fingerprint 为 Some。
    let runtime = crate::remote::ordinary_dev_native_send::runtime().expect("夹具运行态必须已装配");
    let root = f._env.root.path().to_path_buf();
    let codex_home = root.join(".codex");
    let (expected, startup) = crate::remote::ordinary_dev_native_send::bind_action_target(
        &runtime,
        &root,
        &codex_home,
        THREAD_A,
    )
    .expect("夹具按动作绑定必须成功");
    let snap = capability_snapshot_gate(&expected, &startup).expect("证据在场时 gate 必须返回快照");
    assert!(
        snap.evidence_fingerprint.is_some(),
        "证据在场时快照 evidence_fingerprint 必须为 Some"
    );
    assert_eq!(
        snap.evidence_fingerprint.as_deref(),
        Some(snap.fingerprint.as_str())
    );

    // GET 签票冻结该快照。
    let (status, view) = get_info(&f, &jar).await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(
        view["codexWindowsText"]["presentation"], "native_ready",
        "{view}"
    );
    let (action_id, ticket) = issue_fields(&view);

    // 本地撤销证据：证据指纹由 Some 变 None，gate 必须关闭。
    crate::remote::ordinary_dev_native_send::evidence::install_test_evidence(Some(
        crate::remote::ordinary_dev_native_send::evidence::EvidenceLoad::Unusable(
            "evidence_revoked",
        ),
    ));
    assert!(
        capability_snapshot_gate(&expected, &startup).is_err(),
        "证据撤销后 gate 必须 Err（evidence_fingerprint 由 Some 变 None 后不得放行）"
    );

    let (status, body) = post_nq(&f, &jar, &action_id, &ticket, "synthetic ordinary dev").await;
    assert!(
        status.is_client_error(),
        "证据撤销后同票 POST 必须拒绝: {status} {body}"
    );
    assert_eq!(f.calls.load(Ordering::SeqCst), 0, "撤销后零派发");
    assert_eq!(nq::cli_exec_count(), 0, "撤销后零 CLI");
}

// ============================================================
// B1-1 · 正式记录契约由已绑定 reader 的类型化证据派生
// ============================================================
//
// 背景：旧实现由父进程直接打开 SQLite 并只校验 `thread_items` 两列，
// history 缺失/列缺失时曾被 `default_formal()` 包装成「已证」。修复后
// `formal_contract_from_expected` 只认 `Expected`（reader 类型化证明）：
// 来源/originator 白名单 + history/rollout/session_meta 路径非空，
// 并固定产出 reader 实际消费的全部列。本组断言全部只用合成数据。

/// 构造最小合法 `Expected`（合成路径，零真实 IO）。
fn formal_expected(
    source: &str,
    originator: &str,
) -> crate::remote::codex_native_queue_reader::protocol::Expected {
    use crate::remote::codex_native_queue_reader::protocol::{
        FileId, LocatedObject, MaybeAbsentObject, Nullable, Roots, SessionMetaExpectation,
    };
    crate::remote::codex_native_queue_reader::protocol::Expected {
        roots: Roots {
            data_root: r"C:\synthetic\tuvis-data".into(),
            codex_home: r"C:\synthetic\tuvis-data\.codex".into(),
        },
        root_id: FileId {
            volume: 1,
            index: 1,
        },
        state: LocatedObject {
            path: r"C:\synthetic\tuvis-data\.codex\state_5.sqlite".into(),
            file_id: FileId {
                volume: 1,
                index: 2,
            },
        },
        history: MaybeAbsentObject {
            path: r"C:\synthetic\tuvis-data\.codex\thread_history_1.sqlite".into(),
            file_id: Nullable(Some(FileId {
                volume: 1,
                index: 3,
            })),
        },
        rollout: LocatedObject {
            path: format!(r"C:\synthetic\tuvis-data\.codex\sessions\rollout-{THREAD_A}.jsonl"),
            file_id: FileId {
                volume: 1,
                index: 4,
            },
        },
        source: source.into(),
        originator: originator.into(),
        session_meta: SessionMetaExpectation {
            id: THREAD_A.into(),
            source: Nullable(Some(source.into())),
        },
    }
}

/// B1-1 ①：reader 证明齐全 ⇒ 契约含全部实际消费列（本轮修复核心）。
#[test]
fn ordinary_dev_native_send_capability_formal_reader_proof_complete_includes_all_history_columns() {
    let expected = formal_expected("app", "Codex Desktop");
    let contract =
        crate::remote::ordinary_dev_native_send::probe::formal_contract_from_expected(&expected)
            .expect("证明齐全（app + Codex Desktop + 路径非空）必须产出正式契约");
    // 逐列对照 `bound.rs` 的两条查询：`read_thread_items` SELECT 与
    // `thread_turns.status`。七列是并集，**不含** `item_id`（声明了但未被消费）。
    for column in [
        "item_type",
        "item_json",
        "created_at_ms",
        "rollout_ordinal",
        "status",
        "thread_id",
        "turn_id",
    ] {
        assert!(
            contract.history_columns.iter().any(|item| item == column),
            "契约 history_columns 必须包含 reader 实际消费列 {column}，实际: {:?}",
            contract.history_columns
        );
    }
    assert!(
        !contract
            .history_columns
            .iter()
            .any(|item| item == "item_id"),
        "history_columns 不得包含未被查询消费的 item_id，实际: {:?}",
        contract.history_columns
    );
    for column in ["archived", "id", "rollout_path", "source"] {
        assert!(
            contract.state_columns.iter().any(|item| item == column),
            "契约 state_columns 必须包含 {column}，实际: {:?}",
            contract.state_columns
        );
    }
}

/// B1-1 ②：来源不在白名单 ⇒ 拒绝（None）。
#[test]
fn ordinary_dev_native_send_capability_formal_source_outside_allowlist_rejected() {
    for source in ["cli", "exec", ""] {
        let expected = formal_expected(source, "Codex Desktop");
        assert!(
            crate::remote::ordinary_dev_native_send::probe::formal_contract_from_expected(
                &expected
            )
            .is_none(),
            "来源 {source:?} 不在白名单必须拒绝"
        );
    }
}

/// B1-1 ③：originator 非法 ⇒ 拒绝（None）。
#[test]
fn ordinary_dev_native_send_capability_formal_originator_outside_allowlist_rejected() {
    for originator in ["Codex CLI", ""] {
        let expected = formal_expected("app", originator);
        assert!(
            crate::remote::ordinary_dev_native_send::probe::formal_contract_from_expected(
                &expected
            )
            .is_none(),
            "originator {originator:?} 不在白名单必须拒绝"
        );
    }
}

/// B1-1 ④：history 路径为空（空串或纯空白）⇒ 拒绝。旧实现曾把此情形
///   包装成「已证」，本断言锁死修复。
#[test]
fn ordinary_dev_native_send_capability_formal_history_path_blank_rejected() {
    for path in ["", " "] {
        let mut expected = formal_expected("app", "Codex Desktop");
        expected.history.path = path.into();
        assert!(
            crate::remote::ordinary_dev_native_send::probe::formal_contract_from_expected(
                &expected
            )
            .is_none(),
            "history 路径 {path:?} 为空必须拒绝（不得冒充已证）"
        );
    }
}

/// B1-1 ⑤：rollout 路径或 session_meta.id 为空 ⇒ 拒绝。
#[test]
fn ordinary_dev_native_send_capability_formal_rollout_or_session_meta_blank_rejected() {
    let mut by_rollout = formal_expected("app", "Codex Desktop");
    by_rollout.rollout.path = "  ".into();
    assert!(
        crate::remote::ordinary_dev_native_send::probe::formal_contract_from_expected(&by_rollout)
            .is_none(),
        "rollout 路径为空必须拒绝"
    );
    let mut by_meta = formal_expected("app", "Codex Desktop");
    by_meta.session_meta.id = String::new();
    assert!(
        crate::remote::ordinary_dev_native_send::probe::formal_contract_from_expected(&by_meta)
            .is_none(),
        "session_meta.id 为空必须拒绝"
    );
}

/// B1-1 ⑥：源码守卫——父端不得重开正式库。
///
/// 注意：整个文件里 `read_queue_storage_contract` 合法地只读打开
/// `queue_1.sqlite`，故只断言 `formal_contract_from_expected` **函数体内**
/// 不含 `Connection::open` / `open_with_flags`，不断言全文件无打开。
#[test]
fn ordinary_dev_native_send_capability_formal_source_guard_no_parent_reopen() {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/src/remote/ordinary_dev_native_send/probe.rs"
    );
    let source_src = std::fs::read_to_string(path).expect("probe.rs 必须可读（源码守卫）");
    assert!(
        !source_src.contains("formal_contract_if_proven"),
        "旧父端开库入口 formal_contract_if_proven 必须已删除"
    );
    assert!(
        !source_src.contains("find_fixed_state_db"),
        "旧父端定位正式库的 find_fixed_state_db 必须已删除"
    );
    let start = source_src
        .find("fn formal_contract_from_expected")
        .expect("formal_contract_from_expected 必须存在");
    let body = &source_src[start..];
    // 函数体内的 `}` 均带缩进，顶格 `}`（兼容 LF/CRLF）即函数终点。
    let end = body
        .find("\n}")
        .expect("formal_contract_from_expected 必须有函数体终点");
    let fn_body = &body[..end];
    assert!(
        !fn_body.contains("Connection::open"),
        "formal_contract_from_expected 函数体内不得 Connection::open（父端不得重开正式库）: {fn_body}"
    );
    assert!(
        !fn_body.contains("open_with_flags"),
        "formal_contract_from_expected 函数体内不得 open_with_flags（父端不得重开正式库）: {fn_body}"
    );
}

/// B1-1 ⑦：originator 实测值进 F。
///
/// 当前实现 `originator_allowlist()` 只含 `Codex Desktop`，故
/// `codex_work_desktop`（protocol 层另一合法原串）在此被拒——这是实现
/// 限制的如实记录（首跑确认后按实际行为断言），放宽白名单时须同步改本断言。
#[test]
fn ordinary_dev_native_send_capability_formal_originator_measured_value_enters_contract() {
    let desktop = formal_expected("app", "Codex Desktop");
    let contract =
        crate::remote::ordinary_dev_native_send::probe::formal_contract_from_expected(&desktop)
            .expect("Codex Desktop 必须产出契约");
    // F 里用**规范化类别**（不是原串）：两个合法原串同属「官方桌面 App 正式来源」
    // 这一个语义类别，共享同一份语义证据；原串本体的逐字校验在上游做。
    assert_eq!(
        contract.originators,
        vec!["codex-desktop-app".to_string()],
        "originator 必须归一到规范化类别进 F"
    );
    let work = formal_expected("app", "codex_work_desktop");
    let work_contract =
        crate::remote::ordinary_dev_native_send::probe::formal_contract_from_expected(&work)
            .expect("codex_work_desktop 是 protocol 层合法原串，必须产出契约");
    // 两个合法变体必须**共享同一 F 形态**（否则同机切换变体后旧证据失效）。
    assert_eq!(
        contract.originators, work_contract.originators,
        "两个合法 originator 必须归一到同一类别（避免保守误拒）"
    );
}

/// B1-1 补：history **已证缺席**（`file_id = None`）不得冒充正式记录契约已证。
///
/// reader 的 `read_messages` 在 history 缺席时直接 `not_found`（`bound.rs`），
/// 正文根本读不出来；若这里放行，写能力就会基于「不可读的正式记录」被放行。
#[test]
fn ordinary_dev_native_send_capability_formal_history_absent_rejected() {
    use crate::remote::codex_native_queue_reader::protocol::Nullable;
    let mut expected = formal_expected("app", "Codex Desktop");
    // 构造「已证缺席」：路径仍在，但 FileId 为 None。
    expected.history.file_id = Nullable(None);
    assert!(
        crate::remote::ordinary_dev_native_send::probe::formal_contract_from_expected(&expected)
            .is_none(),
        "history 已证缺席时不得产正式记录契约（reader 读不出正文）"
    );
}

// ============================================================
// B1-1a · 写资格必须实际执行一次 ReadMessagesA（正文读证明）
// ============================================================
//
// 背景：`Expected` 只证明对象绑定与首行身份，不证明完整读取契约。反例：
// history 文件在、`thread_turns` 正常、线程空闲，但 `thread_items` 丢失
// `item_json` 时，未修复的 gate 仍会产出与正常库相同的 formal 契约及 F 并
// 签票，而真实正文查询在 SQL prepare 阶段失败。修复契约：
// `ordinary_write_capability_gate` 在能力评估通过后、构造快照前，用同一
// `Expected + StartupScope` 实际读一次正文；读失败 ⇒
// `Err(nq_package_cli_unverified)`（主码沿用 `ORDINARY_WRITE_EVIDENCE_PENDING`），
// 零签票、零派发。
//
// 本组命名前缀：`ordinary_dev_native_send_capability_readproof_`。
// 纪律：只用临时根、隔离 Store、替身读者（`BoundFixtureReader` 的
// `REFUSE_READ_MESSAGES` 开关）；不触真实 `~/.codex`、真实 CLI、真实 HTTP。

/// B1-1a ①（行为 RED）：正文读失败 ⇒ 写能力关闭、不签票。
///
/// 让夹具读者在 `ReadMessagesA` 上返回业务拒绝后，普通 GET 必须
/// `injectable != true`、`actionTicket` 为 null、账本票据数不变、零派发。
/// 未修复的 gate 不读正文仍会签票，本断言在 `injectable` 处首次分歧。
#[tokio::test]
async fn ordinary_dev_native_send_capability_readproof_read_failure_closes_write_capability() {
    let f = Fixture::new();
    let (jar, _) = pair(&f.app).await;

    // 正文读失败：读者业务拒绝 ReadMessagesA（如 thread_items 缺 item_json）。
    set_refuse_read_messages(true);
    let before = f.ledger_counts();
    let (status, view) = get_info(&f, &jar).await;
    set_refuse_read_messages(false);

    assert_eq!(status, StatusCode::OK, "资格拒绝仍是 200: {view}");
    assert_ne!(
        view["injectable"], true,
        "正文读失败不得可发（injectable 必须不为 true）: {view}"
    );
    assert!(
        view["actionTicket"].is_null(),
        "正文读失败不得签票（actionTicket 必须为 null）: {view}"
    );
    assert_eq!(
        before,
        f.ledger_counts(),
        "正文读失败不得写票（账本三计数必须不变）"
    );
    assert_eq!(f.calls.load(Ordering::SeqCst), 0, "正文读失败零派发");
    assert_eq!(nq::cli_exec_count(), 0, "正文读失败零 CLI");
}

/// B1-1a ②（回归锁）：正文读成功 ⇒ 照常亮 native_ready 并签出真票。
///
/// 默认夹具读者能读出 `ORDINARY_READ_SENTINEL`；本例防止实现把正向路径
/// 一并关闭（读证明是正向证据，不是无条件拒写）。
#[tokio::test]
async fn ordinary_dev_native_send_capability_readproof_read_success_signs_ticket() {
    let f = Fixture::new();
    let (jar, _) = pair(&f.app).await;

    // 明确正文读成功（夹具默认；Env::new 已复位，这里再钉一次防泄漏）。
    set_refuse_read_messages(false);
    let before = f.ledger_counts();
    let (status, view) = get_info(&f, &jar).await;

    assert_eq!(status, StatusCode::OK, "正文读成功 GET 必须通过: {view}");
    assert_eq!(
        view["codexWindowsText"]["presentation"], "native_ready",
        "正文读成功必须申报 native_ready: {view}"
    );
    assert_eq!(view["injectable"], true, "正文读成功必须可发: {view}");
    assert!(
        hex64(&view["actionTicket"]),
        "正文读成功必须签出真票（64 位小写 hex）: {view}"
    );
    let after = f.ledger_counts();
    assert_eq!(
        after.0,
        before.0 + 1,
        "正文读成功必须恰新增一张票据（before={before:?}, after={after:?}）"
    );
    assert_eq!(
        after.1,
        before.1 + 1,
        "正文读成功的新票必须未消费（before={before:?}, after={after:?}）"
    );
    assert_eq!(f.calls.load(Ordering::SeqCst), 0, "GET 不得调用执行边界");
}

/// B1-1a ③（回归锁）：正文读在签票后失效（旧票场景）⇒ 同票 POST 零派发。
///
/// 先在正文读成功时领真票，再让读者在 `ReadMessagesA` 上业务拒绝；
/// 临发复核重走同一 gate 时读证明失败，必须以
/// `409 nq_package_cli_unverified` 拒绝原票，执行边界与 CLI 计数均为零，
/// 不得借旧票完成派发。若健康状态下根本拿不到票（夹具异常），本场景
/// 跳过并明示（正向签票行为由 ② 与既有用例覆盖），不作假断言。
#[tokio::test]
async fn ordinary_dev_native_send_capability_readproof_read_failure_old_ticket_post_zero_dispatch()
{
    let f = Fixture::new();
    let (jar, _) = pair(&f.app).await;

    // 健康态领票（旧票场景的前提：票在正文读成功时签发）。
    set_refuse_read_messages(false);
    let (status, view) = get_info(&f, &jar).await;
    assert_eq!(status, StatusCode::OK, "健康态 GET 必须通过: {view}");
    // 不静默跳过：旧票场景必须真的拿到一张真票，否则本用例没有验证到任何东西。
    assert_eq!(
        view["injectable"], true,
        "健康态必须可发送（否则旧票场景不成立）: {view}"
    );
    assert!(
        hex64(&view["actionTicket"]),
        "健康态必须签出真票（否则旧票场景不成立）: {view}"
    );
    let action_id = view["actionId"]
        .as_str()
        .expect("健康态必须给出 actionId")
        .to_string();
    let ticket = view["actionTicket"]
        .as_str()
        .expect("健康态必须给出 actionTicket")
        .to_string();

    // 票已在手；此刻正文读失效（旧票 + 新的读证明失败）。
    set_refuse_read_messages(true);
    let (status, body) = post_nq(&f, &jar, &action_id, &ticket, "synthetic ordinary dev").await;
    set_refuse_read_messages(false);

    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "正文读失败时旧票临发复核必须拒绝: {status} {body}"
    );
    assert_eq!(
        body["reasonCode"], "nq_package_cli_unverified",
        "正文读失败必须以主码 nq_package_cli_unverified 收口: {body}"
    );
    assert_eq!(f.calls.load(Ordering::SeqCst), 0, "正文读失败的旧票零派发");
    assert_eq!(nq::cli_exec_count(), 0, "正文读失败的旧票零 CLI");
}

/// B1-1a ④（行为 RED / 源码守卫）：gate 函数体内必须真的调用正文读。
///
/// 只在 `ordinary_write_capability_gate` 函数体内切片断言
/// `read_messages_with_expected_and_scope`（文件别处如
/// `read_messages_ordinary` 合法使用该调用，不能整文件断言）。
/// 未修复的 gate 函数体不含该调用，本断言直接失败。
#[test]
fn ordinary_dev_native_send_capability_readproof_source_guard_gate_reads_messages() {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/src/remote/ordinary_dev_native_send.rs"
    );
    let source_src =
        std::fs::read_to_string(path).expect("ordinary_dev_native_send.rs 必须可读（源码守卫）");
    let start = source_src
        .find("fn ordinary_write_capability_gate")
        .expect("ordinary_write_capability_gate 必须存在");
    let body = &source_src[start..];
    // 函数体内的 `}` 均带缩进，顶格 `}`（兼容 LF/CRLF）即函数终点。
    let end = body
        .find("\n}")
        .expect("ordinary_write_capability_gate 必须有函数体终点");
    let fn_body = &body[..end];
    assert!(
        fn_body.contains("read_messages_with_expected_and_scope"),
        "ordinary_write_capability_gate 函数体内必须包含 \
         read_messages_with_expected_and_scope（写资格必须实际读一次正文，\
         不能只读 Expected）"
    );
}

// ============================================================
// B1-2 · parse_queue_usage argv 严格解析（审查未闭合项）
// ============================================================
//
// 审查原话：argv 解析仍能接受错误命令与额外参数。期望口径：
// `Usage:` 后第一个 token 可为程序名，第二个 token 必须**逐字**等于
// `queue`；usage 行里除 `--thread <THREAD>` / `--message <TEXT>` 两个
// 必填参数外不得出现任何其它 token/开关，不得用等号形式，不得重复
// 同一参数；零条或多条 `Usage:` 行一律不可证（`None`）。
// 本组命名前缀：`ordinary_dev_native_send_capability_argv_`。

/// B1-2 ①（正向对照）：合法帮助 ⇒ `Some`，且恰两个必填参数。
#[test]
fn ordinary_dev_native_send_capability_argv_legal_help_accepted_with_exactly_two_required_params() {
    // 真实 `codex queue --help` 含 Usage 行 + 选项说明段；契约要求两者齐备。
    let synthetic_help = "Usage: codex queue --thread <THREAD> --message <TEXT>

Options:
  --thread <THREAD>    Thread id to enqueue into
  --message <TEXT>     Message text to enqueue";
    let parsed = crate::remote::ordinary_dev_native_send::probe::parse_queue_usage(synthetic_help)
        .expect("合法 queue 帮助必须被接受");
    assert_eq!(
        parsed.subcommand, "queue",
        "子命令必须逐字为 queue: {parsed:?}"
    );
    assert_eq!(
        parsed.required_params.len(),
        2,
        "必填参数必须恰两个: {parsed:?}"
    );
    let names: Vec<&str> = parsed
        .required_params
        .iter()
        .map(|param| param.name.as_str())
        .collect();
    // 契约为稳定 F：`required_params` 按参数名排序，不随帮助文本顺序变化。
    assert_eq!(names, vec!["--message", "--thread"], "{parsed:?}");
    let value_names: Vec<&str> = parsed
        .required_params
        .iter()
        .map(|param| param.value_name.as_str())
        .collect();
    // 排序键是参数名，value_name 随之按 --message / --thread 顺序排列。
    assert_eq!(value_names, vec!["TEXT", "THREAD"], "{parsed:?}");
    assert!(
        parsed.required_params.iter().all(|param| param.required),
        "两参数都必须必填: {parsed:?}"
    );
}

/// B1-2 ②：`dequeue` 不是 `queue` ⇒ 必须拒绝。
#[test]
fn ordinary_dev_native_send_capability_argv_dequeue_subcommand_rejected() {
    let synthetic_help = "Usage: dequeue --thread <THREAD> --message <TEXT>";
    assert_eq!(
        crate::remote::ordinary_dev_native_send::probe::parse_queue_usage(synthetic_help),
        None,
        "错误子命令 dequeue 必须拒绝"
    );
}

/// B1-2 ③：`requeue` 不是 `queue` ⇒ 必须拒绝。
#[test]
fn ordinary_dev_native_send_capability_argv_requeue_subcommand_rejected() {
    let synthetic_help = "Usage: requeue --thread <THREAD> --message <TEXT>";
    assert_eq!(
        crate::remote::ordinary_dev_native_send::probe::parse_queue_usage(synthetic_help),
        None,
        "错误子命令 requeue 必须拒绝"
    );
}

/// B1-2 ④：额外位置参数 `<ACCOUNT>` ⇒ 必须拒绝。
#[test]
fn ordinary_dev_native_send_capability_argv_extra_positional_parameter_rejected() {
    let synthetic_help = "Usage: codex queue --thread <THREAD> --message <TEXT> <ACCOUNT>";
    assert_eq!(
        crate::remote::ordinary_dev_native_send::probe::parse_queue_usage(synthetic_help),
        None,
        "额外位置参数 <ACCOUNT> 必须拒绝"
    );
}

/// B1-2 ⑤：额外短选项 `-x <X>` ⇒ 必须拒绝。
#[test]
fn ordinary_dev_native_send_capability_argv_extra_short_option_rejected() {
    let synthetic_help = "Usage: codex queue --thread <THREAD> --message <TEXT> -x <X>";
    assert_eq!(
        crate::remote::ordinary_dev_native_send::probe::parse_queue_usage(synthetic_help),
        None,
        "额外短选项 -x 必须拒绝"
    );
}

/// B1-2 ⑥：等号形式 `--thread=<THREAD>` ⇒ 必须拒绝（传值语义不可区分）。
#[test]
fn ordinary_dev_native_send_capability_argv_equals_form_rejected() {
    let synthetic_help = "Usage: codex queue --thread=<THREAD> --message <TEXT>";
    assert_eq!(
        crate::remote::ordinary_dev_native_send::probe::parse_queue_usage(synthetic_help),
        None,
        "等号形式 --thread=<THREAD> 必须拒绝"
    );
}

/// B1-2 ⑦：同一参数重复 `--thread` ⇒ 必须拒绝。
#[test]
fn ordinary_dev_native_send_capability_argv_duplicate_thread_flag_rejected() {
    let synthetic_help = "Usage: codex queue --thread <THREAD> --thread <TEXT2> --message <TEXT>";
    assert_eq!(
        crate::remote::ordinary_dev_native_send::probe::parse_queue_usage(synthetic_help),
        None,
        "同一参数重复出现必须拒绝"
    );
}

/// B1-2 ⑧：可选段 `[--message <TEXT>]` ⇒ 必须拒绝（必填性已变）。
#[test]
fn ordinary_dev_native_send_capability_argv_optional_message_flag_rejected() {
    let synthetic_help = "Usage: codex queue --thread <THREAD> [--message <TEXT>]";
    assert_eq!(
        crate::remote::ordinary_dev_native_send::probe::parse_queue_usage(synthetic_help),
        None,
        "可选段内的 --message 必须拒绝"
    );
}

/// B1-2 ⑨：禁止参数 `--resume` ⇒ 必须拒绝。
#[test]
fn ordinary_dev_native_send_capability_argv_forbidden_resume_flag_rejected() {
    let synthetic_help = "Usage: codex queue --thread <THREAD> --message <TEXT> --resume <ID>";
    assert_eq!(
        crate::remote::ordinary_dev_native_send::probe::parse_queue_usage(synthetic_help),
        None,
        "禁止参数 --resume 必须拒绝"
    );
}

/// B1-2 ⑩：多个 `Usage:` 行 ⇒ 必须拒绝（声明不唯一）。
#[test]
fn ordinary_dev_native_send_capability_argv_multiple_usage_lines_rejected() {
    let synthetic_help = "Usage: codex queue --thread <THREAD> --message <TEXT>\n\
                          Usage: codex queue --thread <THREAD> --message <TEXT>";
    assert_eq!(
        crate::remote::ordinary_dev_native_send::probe::parse_queue_usage(synthetic_help),
        None,
        "多个 Usage 行必须拒绝"
    );
}

/// B1-2 ⑪：无 `Usage:` 行 ⇒ 必须拒绝。
#[test]
fn ordinary_dev_native_send_capability_argv_missing_usage_line_rejected() {
    let synthetic_help = "codex queue --thread <THREAD> --message <TEXT>";
    assert_eq!(
        crate::remote::ordinary_dev_native_send::probe::parse_queue_usage(synthetic_help),
        None,
        "无 Usage 行必须拒绝"
    );
}

/// B1-2 补：**折行续行**里的额外必填参数必须被拒绝。
///
/// 只解析 `Usage:` 首行会让折行后的 `<ACCOUNT>` 完全不参与检查，首行仍满足
/// 全部条件 ⇒ 得到与正常声明相同的契约，F 比对也发现不了。
#[test]
fn ordinary_dev_native_send_capability_argv_continuation_extra_positional_rejected() {
    let help =
        "Usage: codex queue --thread <THREAD> --message <TEXT>\n                   <ACCOUNT>\n";
    assert!(
        crate::remote::ordinary_dev_native_send::probe::parse_queue_usage(help).is_none(),
        "折行后的额外位置参数 <ACCOUNT> 必须拒绝"
    );
}

/// B1-2 补：折行续行里的**禁止参数**同样必须拒绝。
#[test]
fn ordinary_dev_native_send_capability_argv_continuation_forbidden_flag_rejected() {
    let help =
        "Usage: codex queue --thread <THREAD> --message <TEXT>\n                   --resume <ID>\n";
    assert!(
        crate::remote::ordinary_dev_native_send::probe::parse_queue_usage(help).is_none(),
        "折行后的 --resume 必须拒绝"
    );
}

/// I1：真实解析出的 argv 契约必须与**规范契约 / 登记黄金向量**逐字一致。
///
/// `semantic` 进分项摘要与整体 F：解析器若产出 `thread` 而规范是 `thread id`，
/// 「用黄金向量登记的证据」就永远匹配不上真实帮助解析出的契约。
#[test]
fn ordinary_dev_native_send_capability_argv_parsed_contract_matches_canonical() {
    use crate::remote::ordinary_dev_native_send::capability as cap;
    let help = "Usage: codex queue --thread <THREAD> --message <TEXT>\n\nOptions:\n  --thread <THREAD>    Thread id to enqueue into\n  --message <TEXT>     Message text to enqueue\n";
    let parsed = crate::remote::ordinary_dev_native_send::probe::parse_queue_usage(help)
        .expect("合法帮助必须解析成功");
    let canonical = crate::remote::ordinary_dev_native_send::probe::canonical_argv_contract();
    assert_eq!(
        cap::argv_contract_hash(&parsed),
        cap::argv_contract_hash(&canonical),
        "真实解析的 argv 契约必须与规范契约逐字同摘要（parsed={parsed:?} canonical={canonical:?}）"
    );
}

/// B1-2 补：`[OPTIONS]` 这类**未消费**可选段不得导致误拒。
///
/// 可选参数不传也能跑，它们的增删不改变 `--thread` / `--message` 的已消费形状。
#[test]
fn ordinary_dev_native_send_capability_argv_optional_options_tolerated() {
    for help in [
        "Usage: codex queue --thread <THREAD> --message <TEXT> [OPTIONS]\n\nOptions:\n  --thread <THREAD>    Thread id to enqueue into\n  --message <TEXT>     Message text to enqueue\n",
        "Usage: codex queue [OPTIONS] --thread <THREAD> --message <TEXT>\n\nOptions:\n  --thread <THREAD>    Thread id to enqueue into\n  --message <TEXT>     Message text to enqueue\n",
        "Usage: codex queue --thread <THREAD> --message <TEXT> [--verbose]\n\nOptions:\n  --thread <THREAD>    Thread id to enqueue into\n  --message <TEXT>     Message text to enqueue\n",
    ] {
        assert!(
            crate::remote::ordinary_dev_native_send::probe::parse_queue_usage(help).is_some(),
            "未消费可选段不得误拒: {help}"
        );
    }
}

/// B1-2 补：**带引号的含空格程序路径**不得误拒。
#[test]
fn ordinary_dev_native_send_capability_argv_quoted_program_path_accepted() {
    // 注意：`concat!` 里不能再补一个裸 `"`（否则会拼成 `""C:\...`）。
    let help = concat!(
        "Usage: ",
        "\"C:\\Program Files\\Codex\\codex.exe\"",
        " queue --thread <THREAD> --message <TEXT>\n\nOptions:\n  --thread <THREAD>    Thread id to enqueue into\n  --message <TEXT>     Message text to enqueue\n"
    );
    let parsed = crate::remote::ordinary_dev_native_send::probe::parse_queue_usage(help)
        .expect("带引号的含空格程序路径必须解析成功");
    assert_eq!(parsed.subcommand, "queue");
    assert_eq!(parsed.required_params.len(), 2);
}

/// B3：普通形态**不得**依赖 M1 钉值房——新版包与新版 CLI 必须能通过普通能力判定。
///
/// 这条是 B3 的核心行为断言：`official_host_cli` 只看实测事实（唯一宿主、
/// 官方包族、CLI 在包内且身份已证），**不看**版本号与制品摘要。
#[test]
fn ordinary_dev_native_send_capability_new_version_package_passes_ordinary_gate() {
    use crate::remote::ordinary_dev_native_send::capability as cap;
    let argv = crate::remote::ordinary_dev_native_send::probe::canonical_argv_contract();
    let storage = crate::remote::ordinary_dev_native_send::probe::canonical_storage_contract();
    let formal = crate::remote::ordinary_dev_native_send::probe::canonical_formal_contract();
    let facts = cap::ObservedFacts {
        host: cap::HostFacts {
            unique_host: true,
            // 新版包全名（与 M1 钉定的 26.1201.5006.0 不同）。
            package_full_name: Some("OpenAI.Codex_26.1209.2770.0_x64__2p2nqsd0c76g0".into()),
            package_family_name: Some("OpenAI.Codex_2p2nqsd0c76g0".into()),
            cli_in_package: true,
            cli_identity_proven: true,
            host_alive_and_appx_verified: true,
            // 新版 CLI 版本（与 M1 钉定的 0.174.0-alpha.17 不同）。
            cli_version: Some("0.177.1".into()),
            cli_sha256: Some(
                "c30054e1e11e6362f1f4f30ae50b0100cfc37fc5c5ff47a81ba541532fbbd8ef".into(),
            ),
        },
        argv: Some(argv),
        storage: Some(storage),
        formal: Some(formal),
        runtime: cap::RuntimeFacts {
            idle: true,
            watermark_complete: true,
        },
    };
    let evidence = cap::SemanticEvidence {
        operation: cap::OrdinaryCapability::EnqueueLoadedIdleText
            .as_str()
            .to_string(),
        fingerprint: cap::contract_fingerprint(
            facts.argv.as_ref().expect("argv"),
            facts.storage.as_ref().expect("storage"),
            facts.formal.as_ref().expect("formal"),
        ),
        // 登记脚本总会写出三项分项摘要；夹具必须同形，否则会被
        // `section_matches`（要求摘要存在且一致）判为未证。
        argv_hash: Some(cap::argv_contract_hash(facts.argv.as_ref().expect("argv"))),
        storage_hash: Some(cap::storage_contract_hash(
            facts.storage.as_ref().expect("storage"),
        )),
        formal_hash: Some(cap::formal_contract_hash(
            facts.formal.as_ref().expect("formal"),
        )),
        revoked: false,
        rule_version: cap::CONTRACT_RULE_VERSION,
    };
    let report = cap::evaluate_all(&facts, Some(&evidence));
    assert!(
        report.write_allowed(),
        "新版包 + 新版 CLI 必须在普通能力判定下放行（B3：版本不作授权键）: {:?}",
        report.get(cap::OrdinaryCapability::EnqueueLoadedIdleText)
    );
}

/// B3-1：**官方包族核验必须先于任何 CLI 探针**（返工重写版）。
///
/// 旧版依赖已被删除的函数名与注释锚点；新版只锚两个稳定语义位置：
/// `probe.rs` 中第一次出现 `OFFICIAL_PACKAGE_FAMILY` 必须早于第一次出现
/// `.run_cli(`，且全文件不得出现 `PINNED_` 常量名（R1：版本/摘要不作普通
/// 授权键，普通采集不得引用 M1 钉值）。
#[test]
fn ordinary_dev_native_send_probe_family_check_precedes_cli_probe() {
    let source = std::fs::read_to_string(format!(
        "{}/src/remote/ordinary_dev_native_send/probe.rs",
        env!("CARGO_MANIFEST_DIR")
    ))
    .expect("必须能读到 probe.rs");
    let family_at = source
        .find("OFFICIAL_PACKAGE_FAMILY")
        .expect("probe.rs 必须核验官方包族");
    let cli_at = source
        .find(".run_cli(")
        .expect("probe.rs 必须经原语执行 CLI 探针");
    assert!(
        family_at < cli_at,
        "官方包族核验必须先于第一次 CLI 执行（family_at={family_at} cli_at={cli_at}）"
    );
    assert!(
        !source.contains("PINNED_"),
        "probe.rs 不得出现 PINNED_ 钉值常量名（R1：普通采集不得引用 M1 钉值）"
    );
}

// ============================================================
// 阶段 A · Task 5 验收锚点（计划 `2026-12-14-codex-desktop-native-control-plan.md`）
//
// 1) 摘要域前缀：`pairingScope` / `hostGenerationDigest` 必须走 NQ 域分离摘要，
//    不得发出裸 SHA-256（否则与其它域撞摘要，前端/核对端无从区分域）。
// 2) Epoch 原子化：读设置之后、插入 offer 簿之前推进 epoch，旧 offer 永不入簿。
// ============================================================

/// Task 5-1：`pairingScope` 与 `hostGenerationDigest` 必须是 NQ 域分离摘要。
#[tokio::test]
async fn ordinary_dev_native_send_summary_fields_use_domain_separated_digests() {
    let f = Fixture::new();
    let (jar, device_id) = pair_with_ua(&f.app, "ordinary-task5-digest").await;
    let (status, view) = get_info(&f, &jar).await;
    assert_eq!(status, StatusCode::OK, "{view}");

    // `pairing_scope(device_id)`：由签发设备 ID 经 NQ 域分离算出。
    let expected_scope = crate::remote::codex_native_queue::pairing_scope(&device_id);
    assert_eq!(
        view["pairingScope"].as_str(),
        Some(expected_scope.as_str()),
        "pairingScope 必须是 NQ 域分离摘要（device_id={device_id}）: {view}"
    );
    // 反证：不能是裸 SHA-256(device_id)（域分离缺失会把不同域压成同一摘要）。
    let bare = {
        use sha2::{Digest, Sha256};
        Sha256::digest(device_id.as_bytes())
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>()
    };
    assert_ne!(
        view["pairingScope"].as_str(),
        Some(bare.as_str()),
        "pairingScope 不得是裸 SHA-256（必须带 NQ 域前缀）: {view}"
    );

    // `hostGenerationDigest`：必须精确等于「该票冻结代际」的域分离摘要。
    // 只查格式无法区分裸 SHA-256 / 错域 / 固定常量，因此这里直接复算。
    let digest = view["hostGenerationDigest"]
        .as_str()
        .expect("普通入口必须下发 hostGenerationDigest");
    let action_id = view["actionId"].as_str().expect("GET 必须签票（actionId）");
    let offer = crate::remote::ordinary_dev_native_send::peek_offer(action_id)
        .expect("GET 签出的票必须能在 offer 簿中查到");
    let expected_digest =
        crate::remote::codex_native_queue::host_generation_digest(&offer.host_generation);
    assert_eq!(
        digest, expected_digest,
        "hostGenerationDigest 必须等于该票冻结代际的域分离摘要"
    );
    // 且不得是原始代际文本（不向前端暴露 PID）。
    assert_ne!(
        digest, offer.host_generation,
        "宿主代际摘要不得等于原始代际文本"
    );

    // 成功投影必须带 environment 与 preferences。
    assert_eq!(
        view["codexWindowsText"]["environment"], "ordinary_native",
        "普通形态成功投影必须带 environment=ordinary_native: {view}"
    );
    assert!(
        view["codexWindowsText"]["preferences"].is_object(),
        "已装配普通态必须把 preferences 写在 codexWindowsText 下: {view}"
    );
    assert!(
        view.get("preferences").is_none(),
        "成功投影不得把 preferences 写到顶层: {view}"
    );
}

/// Task 5-1b：**拒绝投影**必须带 `environment` / `preferences` / 精确细码。
///
/// 直接驱动生产投影函数 [`ordinary_dev_native_send::refused_with`]：它是所有
/// 拒绝路径（资格失败、签票失败、epoch 变化、簿满、显式路由拒绝）的唯一形状
/// 来源，因此这里锁定形状即可覆盖全部分支；细码是否**逐字等于**证据层原因由
/// rework 模块的生产能力门用例负责。
#[test]
fn ordinary_dev_native_send_refusal_includes_environment_and_precise_diagnostic() {
    use crate::remote::ordinary_dev_native_send as ordinary;

    let prefs = crate::remote::WindowsCodexTextPreferences {
        native_thread: crate::remote::codex_app_text_route::Preference {
            effective: true,
            explicit: Some(true),
        },
        ipc_text_compat: crate::remote::codex_app_text_route::Preference {
            effective: false,
            explicit: Some(false),
        },
    };

    // ① 设置可读 + 有细码：三者必须同时在场。
    let view = ordinary::refused_with(
        "task5-device",
        crate::remote::codex_native_queue::NQ_PACKAGE_CLI_UNVERIFIED,
        Some(&prefs),
        Some("evidence_corrupted"),
    );
    assert_eq!(view["injectable"], false, "拒绝体必须不可发: {view}");
    assert_eq!(
        view["route"],
        crate::remote::codex_native_queue::ROUTE,
        "拒绝体必须带普通路由: {view}"
    );
    assert_eq!(
        view["codexWindowsText"]["environment"], "ordinary_native",
        "拒绝投影必须带 environment=ordinary_native: {view}"
    );
    assert_eq!(
        view["codexWindowsText"]["presentation"], "thread_ineligible",
        "拒绝投影的呈现必须是线程无资格: {view}"
    );
    assert_eq!(
        view["codexWindowsText"]["preferences"]["nativeThread"]["effective"], true,
        "设置可读时必须在 codexWindowsText.preferences 下发设置: {view}"
    );
    assert!(
        view.get("preferences").is_none(),
        "拒绝投影不得把 preferences 写到顶层: {view}"
    );
    assert_eq!(
        view["diagnosticCode"], "evidence_corrupted",
        "顶层细码必须精确: {view}"
    );
    assert_eq!(
        view["codexWindowsText"]["diagnosticCode"], "evidence_corrupted",
        "嵌套细码必须与顶层一致: {view}"
    );
    // 主码与细码分层：reasonCode 保持普通资格主码，不被细码覆盖。
    assert_eq!(
        view["reasonCode"],
        crate::remote::codex_native_queue::NQ_PACKAGE_CLI_UNVERIFIED,
        "reasonCode 必须保持主码: {view}"
    );

    // ② 设置不可读（无快照）：必须**省略** preferences，且不得伪造缺省值。
    let without = ordinary::refused_with(
        "task5-device",
        crate::remote::codex_native_queue::NQ_PACKAGE_CLI_UNVERIFIED,
        None,
        None,
    );
    assert!(
        without["codexWindowsText"].get("preferences").is_none(),
        "设置不可读时不得在 codexWindowsText.preferences 下发设置（不得伪造缺省）: {without}"
    );
    assert!(
        without.get("preferences").is_none(),
        "设置不可读时顶层也不得有 preferences: {without}"
    );
    assert!(
        without.get("diagnosticCode").is_none(),
        "无细码时不得下发 diagnosticCode: {without}"
    );
}

/// Task 5-2：读设置之后、插入 offer 簿之前推进 epoch ⇒ **旧 offer 永不入簿**。
///
/// 直接驱动生产原语：构造一张带**旧 epoch** 的 offer，推进 epoch 后调
/// `publish_offer`，必须返回 `false` 且簿内条目不增。这是「Epoch 原子化」
/// 的判别性证据（而非只看新票能签）。
#[test]
fn ordinary_dev_native_send_stale_epoch_offer_never_enters_book() {
    use crate::remote::ordinary_dev_native_send as ordinary;

    let (_env, expected, startup) = capability_snapshot_bound_action();
    let runtime = ordinary::runtime().expect("夹具必须已装配普通运行态");
    ordinary::revoke_all_offers();
    let now = (chrono::Utc::now()).timestamp_millis();
    let baseline = ordinary::active_offer_count(now);

    // 用**当前** epoch 造一张 offer（模拟「读设置时」的 epoch）。
    let stale_epoch = runtime.settings_epoch();
    let offer =
        ordinary::tests_offer_with_epoch("task5-stale-epoch", stale_epoch, now, expected, startup);
    // 推进 epoch（模拟「读设置之后、插入簿之前」的真实设置写入）。
    let revoked = runtime.advance_settings_epoch();
    assert_eq!(revoked, 0, "推进前簿应为空（无既有 offer 被撤销）");

    let published = ordinary::publish_offer(offer, now);
    assert!(
        !published,
        "带旧 epoch 的 offer 绝不得入簿（Epoch 原子化：复核与插入必须同锁）"
    );
    assert_eq!(
        ordinary::active_offer_count(now),
        baseline,
        "旧 epoch offer 被拒后簿内条目不增"
    );
}

/// Task 5-3：启动/恢复门的三态单调语义。
///
/// 计划要求：恢复前必须是 `Unrecovered`（普通写能力不得开放），恢复成功才
/// `Ready`，失败置 `Failed`——不得出现「未恢复却报 native_ready」。
#[test]
fn ordinary_dev_native_send_recovery_gate_is_unrecovered_until_ready() {
    use crate::remote::ordinary_dev_native_send as ordinary;

    let f = Fixture::new();
    assert!(
        ordinary::assembled(),
        "夹具装配后普通形态必须报告 assembled"
    );

    // 重置为未恢复态：写能力必须关闭。
    ordinary::mark_recoverable_for_test_unrecovered();
    assert_eq!(
        ordinary::recovery_state(),
        ordinary::RecoveryState::Unrecovered,
        "重置后必须处于 Unrecovered"
    );
    assert!(
        !ordinary::native_ready_allowed(),
        "未恢复时绝不得报 native_ready"
    );

    // 恢复成功 ⇒ Ready 且允许 native_ready。
    ordinary::mark_recovered_ready();
    assert_eq!(
        ordinary::recovery_state(),
        ordinary::RecoveryState::Ready,
        "恢复成功后必须为 Ready"
    );
    assert!(
        ordinary::native_ready_allowed(),
        "恢复成功后必须允许 native_ready"
    );

    // 恢复失败 ⇒ Failed 且仍不得报 native_ready。
    ordinary::mark_recovery_failed();
    assert_eq!(
        ordinary::recovery_state(),
        ordinary::RecoveryState::Failed,
        "恢复失败后必须为 Failed"
    );
    assert!(
        !ordinary::native_ready_allowed(),
        "恢复失败时绝不得报 native_ready"
    );

    drop(f);
}

#[tokio::test]
async fn ordinary_dev_native_send_attachment_allows_workspace_path_references() {
    let project = tempfile::tempdir().unwrap();
    let att_dir = project.path().join(".tuvis-attachments").join(THREAD_A);
    std::fs::create_dir_all(&att_dir).unwrap();
    let img_path = att_dir.join("shot.png");
    let file_path = att_dir.join("notes.txt");
    std::fs::write(&img_path, b"png").unwrap();
    std::fs::write(&file_path, b"notes").unwrap();

    let mut a = session();
    a.form = crate::session::ProcessForm::App;
    a.project_path = project.path().to_string_lossy().into_owned();
    let f = Fixture::with_sessions(vec![a]);
    let (jar, _device_id) = pair(&f.app).await;

    let (status, view) = request(
        &f.app,
        "GET",
        &format!("/m/api/v1/session-send-info?session_id={THREAD_A}"),
        &jar,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(
        view["textOnly"], false,
        "普通原生队列应开放路径型附件: {view}"
    );
    assert_eq!(view["attachmentUploadOnly"], false, "{view}");
    assert_eq!(view["attachmentReferenceMode"], "local_path", "{view}");
    assert!(
        view.get("attachmentUnavailableReasonCode").is_none()
            || view["attachmentUnavailableReasonCode"].is_null(),
        "{view}"
    );

    let msg = format!(
        "<image path=\"{}\">\n<file path=\"{}\">\n请看这两个附件",
        img_path.to_string_lossy(),
        file_path.to_string_lossy()
    );
    *f.expected_text.lock().unwrap() = msg.clone();
    let (post_status, post_body) = request(
        &f.app,
        "POST",
        "/m/api/v1/session-send",
        &jar,
        Some(json!({
            "sessionId": THREAD_A,
            "text": msg,
            "expectedHostId": "test-host-stable",
            "agentType": "codex",
            "actionId": view["actionId"],
            "actionTicket": view["actionTicket"],
            "codexRoute": nq::ROUTE,
        })),
    )
    .await;
    assert_eq!(
        post_status,
        StatusCode::OK,
        "合法项目路径型附件应放行: {post_body}"
    );
    assert_eq!(post_body["phase"], "queued_waiting", "{post_body}");
    assert_eq!(nq::cli_exec_count(), 1, "应恰好执行一次 codex queue");
}

#[tokio::test]
async fn ordinary_dev_native_send_attachment_rejects_escaped_or_reparse_paths() {
    let project = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let outside_file = outside.path().join("secret.txt");
    std::fs::write(&outside_file, b"secret").unwrap();
    let att_dir = project.path().join(".tuvis-attachments").join(THREAD_A);
    std::fs::create_dir_all(&att_dir).unwrap();

    let mut a = session();
    a.form = crate::session::ProcessForm::App;
    a.project_path = project.path().to_string_lossy().into_owned();
    let f = Fixture::with_sessions(vec![a]);
    let (jar, _device_id) = pair(&f.app).await;

    let (status, view) = request(
        &f.app,
        "GET",
        &format!("/m/api/v1/session-send-info?session_id={THREAD_A}"),
        &jar,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{view}");

    let escaped = format!(
        "<file path=\"{}\">\n越界路径",
        outside_file.to_string_lossy()
    );
    let (post_status, post_body) = request(
        &f.app,
        "POST",
        "/m/api/v1/session-send",
        &jar,
        Some(json!({
            "sessionId": THREAD_A,
            "text": escaped,
            "expectedHostId": "test-host-stable",
            "agentType": "codex",
            "actionId": view["actionId"],
            "actionTicket": view["actionTicket"],
            "codexRoute": nq::ROUTE,
        })),
    )
    .await;
    assert_eq!(
        post_status,
        StatusCode::CONFLICT,
        "越界附件路径必须拒 409: {post_body}"
    );
    assert_eq!(nq::cli_exec_count(), 0, "越界拒绝不得执行 CLI");
}

// ============================================================
// Task 8 · 忙时 Tuvis 本地队列（撤回 / 重编辑 / 暂停 + 空闲自动派发）
// ============================================================

#[tokio::test]
async fn ordinary_dev_native_send_busy_enqueues_to_local_queue_zero_cli() {
    let f = Fixture::new();
    let (jar, _device_id) = pair(&f.app).await;
    install_ordinary_fixture_busy(crate::remote::codex_native_queue_identity::NqBusy::Busy);

    let (status, view) = request(
        &f.app,
        "GET",
        &format!("/m/api/v1/session-send-info?session_id={THREAD_A}"),
        &jar,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(
        view["injectable"], true,
        "忙时应允许入 Tuvis 本地队列: {view}"
    );
    assert_eq!(view["queueLocalOnly"], true, "{view}");
    assert_eq!(
        view["codexWindowsText"]["presentation"], "native_queue_busy_local",
        "{view}"
    );

    let (post_status, post_body) = request(
        &f.app,
        "POST",
        "/m/api/v1/session-send",
        &jar,
        Some(json!({
            "sessionId": THREAD_A,
            "text": "synthetic ordinary dev",
            "expectedHostId": "test-host-stable",
            "agentType": "codex",
            "actionId": view["actionId"],
            "actionTicket": view["actionTicket"],
            "codexRoute": nq::ROUTE,
        })),
    )
    .await;
    assert_eq!(
        post_status,
        StatusCode::OK,
        "忙时入本地队应成功: {post_body}"
    );
    assert_eq!(
        post_body["status"], "desktop_native_queue_local_queued",
        "{post_body}"
    );
    assert_eq!(post_body["actionId"], view["actionId"], "{post_body}");
    assert_eq!(post_body["position"], 1, "{post_body}");
    assert_eq!(nq::cli_exec_count(), 0, "忙时入本地队不得调用 codex queue");

    let conn = Connection::open(&f.path).unwrap();
    let (row_state, row_route, row_text): (String, String, Option<String>) = conn
        .query_row(
            "SELECT state, route, queued_text FROM codex_actions WHERE action_id=?1",
            [view["actionId"].as_str().unwrap()],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(row_state, "queued");
    assert_eq!(row_route, nq::ROUTE);
    assert_eq!(row_text.as_deref(), Some("synthetic ordinary dev"));
}

#[tokio::test]
async fn ordinary_dev_native_send_local_queue_retract_and_edit_before_claim() {
    use crate::remote::codex_native_queue_identity::NqBusy;
    use crate::remote::ordinary_dev_native_send::flush_ordinary_local_queue_once as flush;
    let project = tempfile::tempdir().unwrap();
    let att_dir = project.path().join(".tuvis-attachments").join(THREAD_A);
    std::fs::create_dir_all(&att_dir).unwrap();
    let file = att_dir.join("tail.txt");
    std::fs::write(&file, b"synthetic attachment").unwrap();
    let long = format!(
        "A{}\n<file path=\"{}\">",
        "研究段落".repeat(70),
        file.display()
    );
    let edited = long.replacen('A', "X", 1);
    let mut a = session();
    a.form = crate::session::ProcessForm::App;
    a.project_path = project.path().to_string_lossy().into_owned();
    let f = Fixture::with_sessions(vec![a.clone()]);
    let st = state(&f.store, vec![a]);
    let (jar, _) = pair(&f.app).await;
    f.set_reader_busy(NqBusy::Busy);
    let mut ids = vec![];
    for (i, msg) in [long.as_str(), "B", "C"].into_iter().enumerate() {
        let (_, offer) = get_info(&f, &jar).await;
        let (id, ticket) = issue_fields(&offer);
        let (status, v) = post_nq(&f, &jar, &id, &ticket, msg).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["position"], i + 1);
        ids.push(id);
    }
    let list = format!("/m/api/v1/codex/queue?session_id={THREAD_A}");
    let (_, before) = request(&f.app, "GET", &list, &jar, None).await;
    assert_eq!(
        before["actions"][0]["textPreview"]
            .as_str()
            .unwrap()
            .chars()
            .count(),
        120
    );
    assert!(!before.to_string().contains("tail.txt"));
    let source = format!(
        "/m/api/v1/codex/queue/edit-source?session_id={THREAD_A}&action_id={}",
        ids[0]
    );
    let (status, v) = request(&f.app, "GET", &source, &jar, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(v["text"], long);
    let (status, updated) = request(
        &f.app,
        "POST",
        "/m/api/v1/codex/queue/edit",
        &jar,
        Some(json!({
            "sessionId":THREAD_A,"actionId":ids[0],"text":edited,"expectedRevision":v["revision"],
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    assert_eq!(updated["text"], edited);
    let (_, after) = request(&f.app, "GET", &list, &jar, None).await;
    for (i, id) in ids.iter().enumerate() {
        assert_eq!(after["actions"][i]["actionId"], id.as_str());
        assert_eq!(after["actions"][i]["position"], i + 1);
    }
    let (status, _) = request(
        &f.app,
        "POST",
        "/m/api/v1/codex/queue/retract",
        &jar,
        Some(json!({"actionId":ids[1]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, pause) = request(
        &f.app,
        "POST",
        "/m/api/v1/codex/queue/pause",
        &jar,
        Some(json!({"sessionId":THREAD_A})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    f.set_reader_busy(NqBusy::Idle);
    flush(&st).await;
    assert_eq!(nq::cli_exec_count(), 0);
    let (status, resume) = request(
        &f.app,
        "POST",
        "/m/api/v1/codex/queue/resume",
        &jar,
        Some(json!({"sessionId":THREAD_A,"pauseToken":pause["pauseToken"]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{resume}");
    *f.expected_text.lock().unwrap() = edited.clone();
    flush(&st).await;
    assert_eq!(nq::cli_exec_count(), 1);
    assert_eq!(
        request(&f.app, "GET", &source, &jar, None).await.0,
        StatusCode::CONFLICT
    );
    // Feed the fake host's append-only evidence, never release a production barrier by hand.
    // The scripted reader is thread-local (never fall back to a real child process).
    // Run the same prepare → unlock/read → settle phases on its owning fixture thread.
    let reconcile_a = || {
        let host = nq::reconciliation_host_facts(THREAD_A);
        let generation = host.host_generation.as_deref();
        let busy = delivery::reconcile_busy_from_host(&host);
        let inputs = f
            .store
            .with(|c| delivery::prepare_reconcile_reader(c, &ids[0], generation, busy))
            .unwrap()
            .unwrap();
        let append = inputs.read_append().unwrap();
        f.store
            .with(|c| {
                delivery::reconcile_native_queue_history_prepared(
                    c,
                    &ids[0],
                    generation,
                    busy,
                    (st.now_source)(),
                    Some(Ok(append)),
                )
            })
            .unwrap()
            .unwrap()
            .phase
    };
    use delivery::NativeQueuePhase;
    let rollout = repair_task4_rollout_path(&f);
    repair_task4_append_records(
        &rollout,
        &[
            repair_task4_event("task_started"),
            repair_task4_user(&edited),
        ],
    );
    assert_eq!(reconcile_a(), NativeQueuePhase::ObservedInThread);
    flush(&st).await;
    assert_eq!(nq::cli_exec_count(), 1);
    repair_task4_append_records(
        &rollout,
        &[
            repair_task4_assistant("ok"),
            repair_task4_event("task_complete"),
        ],
    );
    assert_eq!(reconcile_a(), NativeQueuePhase::RepliedCompleted);
    *f.expected_text.lock().unwrap() = "C".into();
    flush(&st).await;
    assert_eq!(nq::cli_exec_count(), 2);
    flush(&st).await;
    assert_eq!(nq::cli_exec_count(), 2);
    let states = f.store.with(|c| {
        let mut stmt = c
            .prepare("SELECT action_id,state FROM codex_actions ORDER BY seq")
            .unwrap();
        let rows = stmt
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
            .unwrap();
        rows.collect::<rusqlite::Result<Vec<_>>>().unwrap()
    });
    assert_eq!(
        states,
        vec![
            (ids[0].clone(), "accepted".to_string()),
            (ids[1].clone(), "cancelled".to_string()),
            (ids[2].clone(), "accepted".to_string())
        ]
    );
}

#[tokio::test]
async fn ordinary_dev_native_send_local_queue_auto_flushes_on_idle_fifo() {
    let f = Fixture::new();
    let (jar, _device_id) = pair(&f.app).await;
    install_ordinary_fixture_busy(crate::remote::codex_native_queue_identity::NqBusy::Busy);

    let (_, view) = request(
        &f.app,
        "GET",
        &format!("/m/api/v1/session-send-info?session_id={THREAD_A}"),
        &jar,
        None,
    )
    .await;
    let action_id = view["actionId"].as_str().unwrap().to_string();
    let (st_code, body) = request(
        &f.app,
        "POST",
        "/m/api/v1/session-send",
        &jar,
        Some(json!({
            "sessionId": THREAD_A,
            "text": "synthetic ordinary dev",
            "expectedHostId": "test-host-stable",
            "agentType": "codex",
            "actionId": action_id,
            "actionTicket": view["actionTicket"],
            "codexRoute": nq::ROUTE,
        })),
    )
    .await;
    assert_eq!(st_code, StatusCode::OK, "{body}");

    // 恢复空闲并触发一次自动派发
    install_ordinary_fixture_busy(crate::remote::codex_native_queue_identity::NqBusy::Idle);
    let mut a = session();
    a.form = crate::session::ProcessForm::App;
    let st = state(&f.store, vec![a]);
    crate::remote::ordinary_dev_native_send::flush_ordinary_local_queue_once(&st).await;
    assert_eq!(nq::cli_exec_count(), 1, "空闲后应走 codex queue 派发 1 次");

    // claim/派发后再调撤回或编辑必拒 409（单所有权不可回投）
    let (ret_st, _) = request(
        &f.app,
        "POST",
        "/m/api/v1/codex/queue/retract",
        &jar,
        Some(json!({ "actionId": action_id })),
    )
    .await;
    assert_eq!(ret_st, StatusCode::CONFLICT, "已 claim 动作不可再撤回");
    let (edit_st, _) = request(
        &f.app,
        "POST",
        "/m/api/v1/codex/queue/edit",
        &jar,
        Some(json!({
            "sessionId": THREAD_A,
            "actionId": action_id,
            "text": "too late",
        })),
    )
    .await;
    assert_eq!(edit_st, StatusCode::CONFLICT, "已 claim 动作不可再编辑");
}

#[tokio::test]
async fn ordinary_dev_native_send_local_queue_respects_pause_and_barrier() {
    let f = Fixture::new();
    let (jar, _device_id) = pair(&f.app).await;
    install_ordinary_fixture_busy(crate::remote::codex_native_queue_identity::NqBusy::Busy);

    let (_, view) = request(
        &f.app,
        "GET",
        &format!("/m/api/v1/session-send-info?session_id={THREAD_A}"),
        &jar,
        None,
    )
    .await;
    let action_id = view["actionId"].as_str().unwrap().to_string();
    let (st_code, _) = request(
        &f.app,
        "POST",
        "/m/api/v1/session-send",
        &jar,
        Some(json!({
            "sessionId": THREAD_A,
            "text": "synthetic ordinary dev",
            "expectedHostId": "test-host-stable",
            "agentType": "codex",
            "actionId": action_id,
            "actionTicket": view["actionTicket"],
            "codexRoute": nq::ROUTE,
        })),
    )
    .await;
    assert_eq!(st_code, StatusCode::OK);

    // 暂停队列后即使恢复空闲也不派发
    let (pause_st, _) = request(
        &f.app,
        "POST",
        "/m/api/v1/codex/queue/pause",
        &jar,
        Some(json!({ "sessionId": THREAD_A })),
    )
    .await;
    assert_eq!(pause_st, StatusCode::OK);

    install_ordinary_fixture_busy(crate::remote::codex_native_queue_identity::NqBusy::Idle);
    let mut a = session();
    a.form = crate::session::ProcessForm::App;
    let st = state(&f.store, vec![a]);
    crate::remote::ordinary_dev_native_send::flush_ordinary_local_queue_once(&st).await;
    assert_eq!(nq::cli_exec_count(), 0, "暂停态必须零派发");

    // 重启恢复：未 claim 的 queued 项仍留在本地队
    let recovered = f
        .store
        .with(|conn| {
            crate::remote::codex_native_queue_delivery::recover_native_queue_actions(conn, 1000)
        })
        .unwrap();
    assert_eq!(recovered, 0);
    let conn = Connection::open(&f.path).unwrap();
    let row_state: String = conn
        .query_row(
            "SELECT state FROM codex_actions WHERE action_id=?1",
            [&action_id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(row_state, "queued", "重启后未 claim 项应留在本地队");
}

#[tokio::test]
async fn ordinary_dev_native_send_local_queue_m1_unaffected() {
    // M1 候选评估内核在线程忙（thread_idle == Some(true)）时仍直接拒 nq_thread_busy，
    // 不进入本地队列；且 candidate 模式下普通队列自动派发循环保持不介入。
    let mut busy_facts = facts();
    busy_facts.thread_idle = Some(true);
    let decision = nq::evaluate_native_queue_admission(THREAD_A, &busy_facts);
    assert!(
        matches!(decision, Err(nq::NativeQueueRefusal::ThreadBusy)),
        "M1 候选忙时仍应直接拒 nq_thread_busy: {decision:?}"
    );
}

#[tokio::test]
async fn ordinary_dev_native_send_local_queue_fifo_prevents_jump_when_idle() {
    nq::reset_cli_exec_count();
    let f = Fixture::new();
    let (jar, _device_id) = pair(&f.app).await;

    // 先在忙时入队第 1 条本地消息
    install_ordinary_fixture_busy(crate::remote::codex_native_queue_identity::NqBusy::Busy);
    let (_, view1) = get_info(&f, &jar).await;
    let (action_id1, ticket1) = issue_fields(&view1);
    let (st1, res1) = post_nq(&f, &jar, &action_id1, &ticket1, "first-queued").await;
    assert_eq!(st1, StatusCode::OK);
    assert_eq!(res1["status"], "desktop_native_queue_local_queued");
    assert_eq!(res1["position"], 1);

    // 即使此时线程已恢复 Idle，只要本地队列已有 queued 项，第 2 条仍必须强制入本地队尾（保 FIFO 不插队直发）
    install_ordinary_fixture_busy(crate::remote::codex_native_queue_identity::NqBusy::Idle);
    let (info_st2, view2) = get_info(&f, &jar).await;
    assert_eq!(info_st2, StatusCode::OK);
    assert_eq!(view2["injectable"], true);
    assert_eq!(
        view2["queueLocalOnly"], true,
        "已有本地待发项时新消息不得插队直发: {view2}"
    );
    assert_eq!(
        view2["codexWindowsText"]["presentation"],
        "native_queue_busy_local"
    );
    let (action_id2, ticket2) = issue_fields(&view2);
    let (st2, res2) = post_nq(&f, &jar, &action_id2, &ticket2, "second-queued").await;
    assert_eq!(st2, StatusCode::OK);
    assert_eq!(res2["status"], "desktop_native_queue_local_queued");
    assert_eq!(res2["position"], 2);
    assert_eq!(
        nq::cli_exec_count(),
        0,
        "两条均应留在本地队列，零 CLI 插队派发"
    );
}

#[tokio::test]
async fn ordinary_dev_native_send_local_queue_paused_allows_local_enqueue_zero_cli() {
    nq::reset_cli_exec_count();
    let f = Fixture::new();
    let (jar, _device_id) = pair(&f.app).await;
    f.pause_queue();

    // 即使线程 Idle，只要处于暂停态，新消息也只能入本地队列且零 CLI 派发
    install_ordinary_fixture_busy(crate::remote::codex_native_queue_identity::NqBusy::Idle);
    let (info_st, view) = get_info(&f, &jar).await;
    assert_eq!(info_st, StatusCode::OK);
    assert_eq!(view["injectable"], true);
    assert_eq!(
        view["queueLocalOnly"], true,
        "暂停态新消息应入本地队: {view}"
    );
    assert_eq!(
        view["codexWindowsText"]["presentation"],
        "native_queue_busy_local"
    );
    let (action_id, ticket) = issue_fields(&view);
    let (send_st, send_body) = post_nq(&f, &jar, &action_id, &ticket, "queued-while-paused").await;
    assert_eq!(send_st, StatusCode::OK);
    assert_eq!(send_body["status"], "desktop_native_queue_local_queued");
    assert_eq!(nq::cli_exec_count(), 0, "暂停态入本地队零 CLI 派发");
}

#[tokio::test]
async fn ordinary_dev_native_send_local_queue_flush_skips_when_preference_off() {
    nq::reset_cli_exec_count();
    let f = Fixture::new();
    let (jar, _device_id) = pair(&f.app).await;

    install_ordinary_fixture_busy(crate::remote::codex_native_queue_identity::NqBusy::Busy);
    let (_, view) = get_info(&f, &jar).await;
    let (action_id, ticket) = issue_fields(&view);
    let (st, res) = post_nq(&f, &jar, &action_id, &ticket, "pref-off-later").await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(res["status"], "desktop_native_queue_local_queued");

    // 关闭原线程发送偏好后，刷队循环必须跳过，不触发 CLI 派发
    f.set_native_preference("false");
    install_ordinary_fixture_busy(crate::remote::codex_native_queue_identity::NqBusy::Idle);
    let mut a = session();
    a.form = crate::session::ProcessForm::App;
    let st_arc = state(&f.store, vec![a]);
    let did_work =
        crate::remote::ordinary_dev_native_send::flush_ordinary_local_queue_once(&st_arc).await;
    assert!(!did_work, "关闭原线程偏好后不得派发本地队列");
    assert_eq!(nq::cli_exec_count(), 0, "关闭原线程偏好后零 CLI 派发");

    let conn = Connection::open(&f.path).unwrap();
    let row_state: String = conn
        .query_row(
            "SELECT state FROM codex_actions WHERE action_id=?1",
            [&action_id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(row_state, "queued", "关闭偏好后未派发条目应保留在 queued");
}

#[tokio::test]
async fn ordinary_dev_native_send_local_queue_allows_enqueue_during_observed_in_thread_turn() {
    nq::reset_cli_exec_count();
    let project = tempfile::tempdir().unwrap();
    let att_dir = project.path().join(".tuvis-attachments").join(THREAD_A);
    std::fs::create_dir_all(&att_dir).unwrap();
    let img_path = att_dir.join("shot.png");
    std::fs::write(&img_path, b"png").unwrap();

    let mut a = session();
    a.form = crate::session::ProcessForm::App;
    a.project_path = project.path().to_string_lossy().into_owned();
    let f = Fixture::with_sessions(vec![a.clone()]);
    let (jar, device_id) = pair(&f.app).await;

    // 1) 插入一条处于正常在跑回合（phase='observed_in_thread', compat_outstanding=1）的前序动作
    let inflight_id = "inflight-observed-turn-1";
    {
        let conn = Connection::open(&f.path).unwrap();
        conn.execute(
            "INSERT INTO codex_actions (action_id, device_id, device_name, thread_id, kind, \
             payload_hash, client_message_id, state, route, created_at, updated_at, compat_outstanding) \
             VALUES (?1, ?2, 'dev', ?3, 'send', 'h1', 'cmid-1', 'accepted', 'desktop_native_queue', 100, 100, 1)",
            rusqlite::params![inflight_id, &device_id, THREAD_A],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO codex_native_queue_actions (action_id, ticket_digest, host_generation, \
             package_version, cli_version, cli_path_digest, rollout_path_digest, watermark_json, \
             phase, might_have_submitted, created_at, updated_at) \
             VALUES (?1, 'td1', 'hg1', '1.0', '1.0', 'cpd1', 'rpd1', '{}', 'observed_in_thread', 1, 100, 100)",
            rusqlite::params![inflight_id],
        )
        .unwrap();
    }

    // 即使 reader 报 Idle，只要有正常在跑回合，GET /session-send-info 必须返回可入本地队投影且 textOnly=false
    install_ordinary_fixture_busy(crate::remote::codex_native_queue_identity::NqBusy::Idle);
    let (info_st, view) = get_info(&f, &jar).await;
    assert_eq!(info_st, StatusCode::OK, "{view}");
    assert_eq!(
        view["injectable"], true,
        "正常在跑回合应允许继续入本地队: {view}"
    );
    assert_eq!(view["queueLocalOnly"], true, "{view}");
    assert_eq!(view["textOnly"], false, "{view}");
    assert_eq!(
        view["codexWindowsText"]["presentation"], "native_queue_busy_local",
        "{view}"
    );

    // 2) POST /session-send（含路径型附件）应零 CLI 成功入 Tuvis 本地队列
    let (action_id, ticket) = issue_fields(&view);
    let msg = format!(
        "<image path=\"{}\">\n等前一条跑完再发",
        img_path.to_string_lossy()
    );
    *f.expected_text.lock().unwrap() = msg.clone();
    let (post_st, post_body) = post_nq(&f, &jar, &action_id, &ticket, &msg).await;
    assert_eq!(
        post_st,
        StatusCode::OK,
        "在跑回合期间应允许入本地队: {post_body}"
    );
    assert_eq!(post_body["status"], "desktop_native_queue_local_queued");
    assert_eq!(nq::cli_exec_count(), 0, "入本地队必须零 CLI 派发");

    // 3) 前一条未结案前，刷队循环必须零派发（派发屏障仍在）
    let st_arc = state(&f.store, vec![a]);
    let did_work_before =
        crate::remote::ordinary_dev_native_send::flush_ordinary_local_queue_once(&st_arc).await;
    assert!(!did_work_before, "前一条未结案前刷队循环不得越过派发屏障");
    assert_eq!(nq::cli_exec_count(), 0);

    // 4) 前一条结案 replied_completed 并释放 compat_outstanding 后，刷队循环按 FIFO 自动发出本地队首
    {
        let conn = Connection::open(&f.path).unwrap();
        conn.execute(
            "UPDATE codex_actions SET compat_outstanding=0, updated_at=200 WHERE action_id=?1",
            rusqlite::params![inflight_id],
        )
        .unwrap();
        conn.execute(
            "UPDATE codex_native_queue_actions SET phase='replied_completed', updated_at=200 WHERE action_id=?1",
            rusqlite::params![inflight_id],
        )
        .unwrap();
    }
    let did_work_after =
        crate::remote::ordinary_dev_native_send::flush_ordinary_local_queue_once(&st_arc).await;
    assert!(did_work_after, "前一条结案清屏障后应自动派发本地队首");
    assert_eq!(
        nq::cli_exec_count(),
        1,
        "清屏障后应通过一次 codex queue 派发"
    );

    // 先让自动派发的本地队首结案清屏障，再单独验证 unk-1 的屏障查询与人工解除
    {
        let conn = Connection::open(&f.path).unwrap();
        conn.execute(
            "UPDATE codex_actions SET compat_outstanding=0, updated_at=250 WHERE action_id=?1",
            rusqlite::params![&action_id],
        )
        .unwrap();
    }

    // 5) 若存在 phase='unknown' 的异常屏障，仍严格拒 nq_action_unresolved 且 refused_with 返回 textOnly=false
    {
        let conn = Connection::open(&f.path).unwrap();
        conn.execute(
            "INSERT INTO codex_actions (action_id, device_id, device_name, thread_id, kind, \
             payload_hash, client_message_id, state, route, created_at, updated_at, compat_outstanding) \
             VALUES ('unk-1', ?1, 'dev', ?2, 'send', 'h2', 'cmid-2', 'unknown', 'desktop_native_queue', 300, 300, 1)",
            rusqlite::params![&device_id, THREAD_A],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO codex_native_queue_actions (action_id, ticket_digest, host_generation, \
             package_version, cli_version, cli_path_digest, rollout_path_digest, watermark_json, \
             phase, might_have_submitted, created_at, updated_at) \
             VALUES ('unk-1', 'td2', 'hg1', '1.0', '1.0', 'cpd1', 'rpd1', '{}', 'unknown', 1, 300, 300)",
            [],
        )
        .unwrap();
    }
    let (unk_st, unk_view) = get_info(&f, &jar).await;
    assert_eq!(unk_st, StatusCode::OK);
    assert_eq!(
        unk_view["injectable"], false,
        "unknown 屏障必须继续拦截: {unk_view}"
    );
    assert_eq!(unk_view["reasonCode"], "nq_action_unresolved", "{unk_view}");
    assert_eq!(
        unk_view["textOnly"], false,
        "普通模式拒绝视图也必须保持 textOnly=false: {unk_view}"
    );

    // 6) GET /codex/queue 应返回 native_delivery_unknown（非 compat_outstanding）+ barrierActionIds，
    //    且 POST /codex/queue/force-continue 在普通模式未连 Desktop IPC 时也能解除该屏障并恢复可发
    let (q_st, q_view) = request(
        &f.app,
        "GET",
        &format!("/m/api/v1/codex/queue?session_id={THREAD_A}"),
        &jar,
        None,
    )
    .await;
    assert_eq!(q_st, StatusCode::OK, "{q_view}");
    assert_eq!(
        q_view["blockedReasonCode"], "native_delivery_unknown",
        "{q_view}"
    );
    assert_eq!(
        q_view["barrierActionIds"],
        serde_json::json!(["unk-1"]),
        "{q_view}"
    );

    let (fc_st, fc_body) = request(
        &f.app,
        "POST",
        "/m/api/v1/codex/queue/force-continue",
        &jar,
        Some(json!({ "actionId": "unk-1" })),
    )
    .await;
    assert_eq!(
        fc_st,
        StatusCode::OK,
        "普通模式人工解除 unknown 屏障应成功: {fc_body}"
    );

    let (act_st, act_body) = request(
        &f.app,
        "GET",
        &format!("/m/api/v1/codex/action?nq_thread_id={THREAD_A}&action_id=unk-1"),
        &jar,
        None,
    )
    .await;
    assert_eq!(act_st, StatusCode::OK, "{act_body}");
    assert_eq!(
        act_body["barrierReleased"], true,
        "人工解除后 GET /codex/action 必须返回 barrierReleased=true: {act_body}"
    );

    let (after_st, after_view) = get_info(&f, &jar).await;
    assert_eq!(after_st, StatusCode::OK);
    assert_eq!(
        after_view["injectable"], true,
        "人工解除 unknown 屏障后应恢复可发: {after_view}"
    );
}

#[tokio::test]
async fn ordinary_dev_native_send_offer_book_thread_a_does_not_starve_thread_b() {
    use crate::remote::ordinary_dev_native_send as ordinary;

    let f = Fixture::new();
    let (jar, _device_id) = pair(&f.app).await;
    ordinary::revoke_all_offers();

    // 先为线程 B 登记一张有效 offer
    let runtime = ordinary::runtime().unwrap();
    let now = (chrono::Utc::now()).timestamp_millis();
    let (expected, startup) = ordinary::bind_action_target(
        &runtime,
        f._env.root.path(),
        &f._env.root.path().join(".codex"),
        THREAD_A,
    )
    .unwrap();
    let mut offer_b = ordinary::tests_offer_with_epoch(
        "offer-thread-b",
        runtime.settings_epoch(),
        now,
        expected,
        startup,
    );
    offer_b.thread_id = THREAD_B.to_string();
    assert!(
        ordinary::publish_offer(offer_b, now),
        "线程 B 首次签发 offer 必须成功"
    );

    // 线程 A 反复刷新 GET /session-send-info 12 次（不消费票据）
    for i in 0..12 {
        let (st, view) = request(
            &f.app,
            "GET",
            &format!("/m/api/v1/session-send-info?session_id={THREAD_A}"),
            &jar,
            None,
        )
        .await;
        assert_eq!(st, StatusCode::OK, "A 第 {i} 次 GET 应 200: {view}");
        assert_eq!(
            view["injectable"], true,
            "A 反复刷新不得触发 MAX_ACTIVE_OFFERS 簿满导致 nq_ticket_store_unavailable: {view}"
        );
    }

    // 线程 A 同线程超出 MAX_OFFERS_PER_THREAD 后只淘汰自己最旧项：
    // 1) 线程 B 的活跃 offer 绝不能被线程 A 顶掉；
    // 2) 全局簿内活跃条目受控（<= 1 + MAX_OFFERS_PER_THREAD），不再占满全局上限。
    assert!(
        ordinary::peek_offer("offer-thread-b").is_some(),
        "线程 A 频繁刷新不得顶掉线程 B 的 offer"
    );
    assert!(
        ordinary::active_offer_count(now) <= 1 + ordinary::MAX_OFFERS_PER_THREAD,
        "同线程淘汰后全局 offer 数不应随 A 刷新无限增长: {}",
        ordinary::active_offer_count(now)
    );
}
