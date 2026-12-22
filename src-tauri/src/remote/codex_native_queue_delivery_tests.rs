#![cfg(windows)]
use super::codex_native_queue as nq;
use super::codex_native_queue_admission_tests::install_test_runtime;
use super::codex_native_queue_delivery as delivery;
use crate::remote::codex_ipc::CodexControlHub;
use crate::remote::codex_native_queue_identity as identity;
use crate::remote::pairing::DeviceStore;
use crate::remote::server::{CreateTaskHub, RemoteState, SseRegistry};
use axum::{
    body::Body,
    extract::ConnectInfo,
    http::{header, Request, StatusCode},
    Router,
};
use http_body_util::BodyExt;
use rusqlite::{Connection, OptionalExtension};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use tower::ServiceExt;
const PINNED_CLI_SHA256: &str = "c1ef067ded4f73a84d01bef762949b2003e0d69a12d08397b362b343c199d20a";
const THREAD_A: &str = "01a17628-1111-7def-8123-000000000001";
const THREAD_B: &str = "01a17628-1111-7def-8123-000000000002";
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
        pending_object_id: None,
        status_uncertain: None,
        status_reason: None,
        turn_termination: crate::session::TurnTermination::Unknown,
    }
}

/// 与生产 `RemoteState` 同形，仅替换 store/hub/会话源；其余源全部为空桩，
/// 保证贯穿链不会意外读取真实主目录或发起其它桌面操作。
fn state(
    store: &DeviceStore,
    sessions: Vec<crate::session::Session>,
    clock: Arc<AtomicI64>,
) -> Arc<RemoteState> {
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
        host_source: Box::new(|| serde_json::json!({"host": {"hostId": "test-host-stable"}})),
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
        now_source: std::sync::Arc::new(move || clock.load(Ordering::SeqCst)),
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
        delivery::reset_delivery_test_state();
        nq::install_test_host_facts(Some(facts()));
        install_test_runtime(root.path().to_path_buf(), root.path(), THREAD_A);
        Self {
            _lock: lock,
            root,
            old,
        }
    }
    fn approve(&self, id: &str) {
        std::fs::write(self.root.path().join(nq::APPROVED_DEVICE_FILE), id).unwrap();
    }
}
impl Drop for Env {
    fn drop(&mut self) {
        delivery::reset_delivery_test_state();
        identity::install_test_native_queue_runtime(None);
        identity::install_test_reader_expected(None);
        super::codex_native_queue_reader::reader_client::install_test_reader_client(None);
        super::codex_ipc::install_test_native_queue_ipc_key(None);
        for (k, v) in &self.old {
            match v {
                Some(v) => std::env::set_var(k, v),
                None => std::env::remove_var(k),
            }
        }
    }
}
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
struct Fixture {
    env: Env,
    path: PathBuf,
    app: Router,
    clock: Arc<AtomicI64>,
    calls: Arc<AtomicUsize>,
    rollout: PathBuf,
    #[allow(dead_code)]
    snapshot: std::cell::RefCell<Vec<Vec<Vec<rusqlite::types::Value>>>>,
}
impl Fixture {
    fn new(form: crate::session::ProcessForm) -> Self {
        let env = Env::new();
        let rollout = env.root.path().join("thread-a.jsonl");
        write_records(
            &rollout,
            &[meta(THREAD_A), user("old"), assistant("old reply")],
        );
        delivery::install_test_formal_rollout(Some(rollout.clone()));
        let path = env.root.path().join(".tuvis").join("tuvis.db");
        let conn = Connection::open(&path).unwrap();
        crate::database::schema::init(&conn).unwrap();
        crate::database::migration::migrate(&conn).unwrap();
        let store = DeviceStore::Owned(Arc::new(Mutex::new(conn)));
        let mut a = session();
        a.form = form;
        let mut b = session();
        b.id = THREAD_B.into();
        let clock = Arc::new(AtomicI64::new(chrono::Utc::now().timestamp_millis()));
        let calls = Arc::new(AtomicUsize::new(0));
        let app = crate::remote::server::router(state(&store, vec![a, b], clock.clone()));
        delivery::install_test_cli_executor(Some(Arc::new(Scripted {
            calls: calls.clone(),
            outcome: nq::NativeQueueCliOutcome::Exited {
                code: 0,
                queue_id: Some("qmsg_1".into()),
            },
        })));
        // Task 2：注入脚本读者端口 + 读者 `Expected`（写前门与对账的唯一入参来源）。
        // 脚本读者对**真实夹具 rollout** 做同核计算（同样的 SHA-256、同样的
        // 追加段解析），因此等长原地改写必被门 1 / 门 2 拒绝。
        install_script_reader(&rollout);
        Self {
            env,
            path,
            app,
            clock,
            calls,
            rollout,
            snapshot: std::cell::RefCell::new(Vec::new()),
        }
    }
    #[allow(dead_code)]
    fn counts(&self) -> (i64, i64) {
        let c = Connection::open(&self.path).unwrap();
        *self.snapshot.borrow_mut() = self.business_snapshot();
        (
            c.query_row("SELECT count(*) FROM codex_native_queue_ticket", [], |r| {
                r.get(0)
            })
            .unwrap(),
            c.query_row("SELECT count(*) FROM codex_actions", [], |r| r.get(0))
                .unwrap(),
        )
    }
    fn business_snapshot(&self) -> Vec<Vec<Vec<rusqlite::types::Value>>> {
        let c = Connection::open(&self.path).unwrap();
        [
            "codex_actions",
            "codex_native_queue_actions",
            "codex_native_queue_ticket",
            "codex_write_revoke",
        ]
        .iter()
        .map(|table| {
            let mut statement = c
                .prepare(&format!("SELECT * FROM {table} ORDER BY rowid"))
                .unwrap();
            let columns = statement.column_count();
            statement
                .query_map([], |row| (0..columns).map(|i| row.get(i)).collect())
                .unwrap()
                .collect::<Result<Vec<Vec<rusqlite::types::Value>>, _>>()
                .unwrap()
        })
        .collect()
    }
    #[allow(dead_code)]
    fn unchanged(&self, n: (i64, i64)) {
        let before = self.snapshot.borrow().clone();
        assert_eq!(self.business_snapshot(), before, "业务表内容发生变化");
        assert_eq!(self.counts(), n);
        assert_eq!(nq::cli_exec_count(), 0);
    }
}

async fn pair(app: &Router) -> (String, String) {
    let req = Request::builder()
        .method("POST")
        .uri("http://127.0.0.1:9431/m/api/v1/pair/pin")
        .header(header::USER_AGENT, "nq-test")
        .header(header::CONTENT_TYPE, "application/json")
        .extension(ConnectInfo(
            "127.0.0.1:43210".parse::<std::net::SocketAddr>().unwrap(),
        ))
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
    assert_eq!(name, "mam_nq_candidate_device");
    (jar.clone(), id.to_string())
}
async fn approved(f: &Fixture) -> (String, String) {
    let (j, id) = pair(&f.app).await;
    f.env.approve(&id);
    (j, id)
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
        .extension(ConnectInfo(
            "127.0.0.1:43210".parse::<std::net::SocketAddr>().unwrap(),
        ));
    let data = if let Some(v) = body {
        b = b.header(header::CONTENT_TYPE, "application/json");
        Body::from(v.to_string())
    } else {
        Body::empty()
    };
    let res = app.clone().oneshot(b.body(data).unwrap()).await.unwrap();
    let s = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (s, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}
async fn info(f: &Fixture, jar: &str, thread: &str) -> (StatusCode, Value) {
    request(
        &f.app,
        "GET",
        &format!("/m/api/v1/session-send-info?session_id={thread}"),
        jar,
        None,
    )
    .await
}
fn hex64(v: &Value) -> bool {
    v.as_str().is_some_and(|s| {
        s.len() == 64
            && s.bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    })
}
async fn issue(f: &Fixture, jar: &str) -> Value {
    let (s, v) = info(f, jar, THREAD_A).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["injectable"], true, "{v}");
    assert_eq!(v["route"], nq::ROUTE);
    assert!(v["actionId"]
        .as_str()
        .and_then(|x| nq::scope_from_value(Some(x)).ok())
        .is_some());
    assert!(hex64(&v["actionTicket"]));
    v
}
async fn post(f: &Fixture, jar: &str, v: &Value, thread: &str) -> (StatusCode, Value) {
    request(&f.app,"POST","/m/api/v1/session-send",jar,Some(json!({"sessionId":thread,"text":"synthetic","expectedHostId":"test-host-stable","agentType":"codex","actionId":v["actionId"],"actionTicket":v["actionTicket"],"codexRoute":nq::ROUTE}))).await
}

struct Scripted {
    calls: Arc<AtomicUsize>,
    outcome: nq::NativeQueueCliOutcome,
}
impl nq::NativeQueueCliExecutor for Scripted {
    fn exec_queue(
        &self,
        _: &std::path::Path,
        thread: &str,
        text: &str,
        timeout: u64,
    ) -> nq::NativeQueueCliOutcome {
        self.calls.fetch_add(1, Ordering::SeqCst);
        nq::record_cli_exec();
        assert_eq!(thread, THREAD_A);
        assert_eq!(text, "synthetic");
        assert_eq!(timeout, 10_000);
        self.outcome.clone()
    }
}
impl Fixture {
    fn outcome(&self, outcome: nq::NativeQueueCliOutcome) {
        delivery::install_test_cli_executor(Some(Arc::new(Scripted {
            calls: self.calls.clone(),
            outcome,
        })));
    }
    fn calls(&self, n: usize) {
        assert_eq!(
            self.calls.load(Ordering::SeqCst),
            n,
            "executor boundary calls"
        );
        assert_eq!(nq::cli_exec_count(), n);
    }
    fn action_count(&self) -> i64 {
        Connection::open(&self.path)
            .unwrap()
            .query_row("SELECT count(*) FROM codex_actions", [], |r| r.get(0))
            .unwrap()
    }
    fn actions_count(&self) -> i64 {
        Connection::open(&self.path)
            .unwrap()
            .query_row("SELECT count(*) FROM codex_native_queue_actions", [], |r| {
                r.get(0)
            })
            .unwrap()
    }
    /// 与生产同一份持久库的 `DeviceStore`（结算 guard 直测用）。
    fn env_store(&self) -> DeviceStore {
        DeviceStore::Owned(Arc::new(Mutex::new(Connection::open(&self.path).unwrap())))
    }
    fn reopen(&mut self) {
        let conn = Connection::open(&self.path).unwrap();
        delivery::recover_native_queue_actions(&conn, self.clock.load(Ordering::SeqCst)).unwrap();
        let store = DeviceStore::Owned(Arc::new(Mutex::new(conn)));
        let mut b = session();
        b.id = THREAD_B.into();
        self.app =
            crate::remote::server::router(state(&store, vec![session(), b], self.clock.clone()));
    }
}
async fn get(f: &Fixture, jar: &str, v: &Value, thread: &str) -> (StatusCode, Value) {
    request(
        &f.app,
        "GET",
        &format!(
            "/m/api/v1/codex/action?action_id={}&nq_thread_id={}&action_ticket={}",
            v["actionId"].as_str().unwrap(),
            thread,
            v["actionTicket"].as_str().unwrap()
        ),
        jar,
        None,
    )
    .await
}
fn assert_queued(v: &Value) {
    assert_eq!(v["status"], "desktop_native_queue_queued", "{v}");
    assert_eq!(v["phase"], "queued_waiting");
    assert_eq!(v["receipt"]["delivery"], "accepted");
    assert_ne!(v["phase"], "replied_completed");
    assert_ne!(v["receipt"]["delivery"], "delivered");
}
fn ledger(f: &Fixture) {
    let c = Connection::open(&f.path).unwrap();
    let (route, state, outstanding, text): (String, String, i64, Option<String>) = c
        .query_row(
            "SELECT route,state,compat_outstanding,queued_text FROM codex_actions",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .unwrap();
    assert_eq!(
        (route.as_str(), state.as_str(), outstanding, text),
        (nq::ROUTE, "accepted", 1, None)
    );
    let (watermark, qid, phase, submitted): (String, String, String, i64) = c.query_row("SELECT watermark_json,cli_queue_id,phase,might_have_submitted FROM codex_native_queue_actions", [], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).unwrap();
    assert!(serde_json::from_str::<Value>(&watermark)
        .unwrap()
        .is_object());
    assert_eq!(
        (qid.as_str(), phase.as_str(), submitted),
        ("qmsg_1", "queued_waiting", 1)
    );
}
#[tokio::test]
async fn codex_native_queue_delivery_first_post_freezes_and_queues_once() {
    let f = Fixture::new(crate::session::ProcessForm::App);
    let (j, _) = approved(&f).await;
    let v = issue(&f, &j).await;
    let before = std::fs::read(&f.rollout).unwrap();
    let watermark = crate::services::codex_formal_history::read_exact_formal_fixture(
        &f.rollout, THREAD_A, None,
    )
    .unwrap()
    .watermark;
    let (_, body) = post(&f, &j, &v, THREAD_A).await;
    f.calls(1);
    assert_queued(&body);
    ledger(&f);
    assert_eq!(std::fs::read(&f.rollout).unwrap(), before);
    let c = Connection::open(&f.path).unwrap();
    let stored: String = c
        .query_row(
            "SELECT watermark_json FROM codex_native_queue_actions",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let frozen: crate::services::codex_formal_history::FormalWatermark =
        serde_json::from_str(&stored).unwrap();
    assert_eq!(frozen, watermark);
}
#[tokio::test]
async fn codex_native_queue_delivery_concurrent_same_id_and_payload_conflict() {
    let f = Fixture::new(crate::session::ProcessForm::App);
    let (j, _) = approved(&f).await;
    let v = issue(&f, &j).await;
    let (a, b) = tokio::join!(post(&f, &j, &v, THREAD_A), post(&f, &j, &v, THREAD_A));
    assert!(f.calls.load(Ordering::SeqCst) <= 1);
    assert_eq!(f.action_count(), 1);
    assert_eq!(a.1, b.1);
    let (status, c) = request(&f.app,"POST","/m/api/v1/session-send",&j,Some(json!({"sessionId":THREAD_A,"text":"changed","expectedHostId":"test-host-stable","agentType":"codex","actionId":v["actionId"],"actionTicket":v["actionTicket"],"codexRoute":nq::ROUTE}))).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(c["error"], "action_payload_conflict");
    f.calls(1);
}
#[tokio::test]
async fn codex_native_queue_delivery_lost_response_replay_preserves_ledger() {
    let f = Fixture::new(crate::session::ProcessForm::App);
    let (j, _) = approved(&f).await;
    let v = issue(&f, &j).await;
    let first = post(&f, &j, &v, THREAD_A).await;
    f.calls(1);
    let before = f.business_snapshot();
    let replay = post(&f, &j, &v, THREAD_A).await;
    assert_eq!(first.1, replay.1);
    assert_eq!(before, f.business_snapshot());
    f.calls(1);
}
#[tokio::test]
async fn codex_native_queue_delivery_reopen_get_preserves_queued() {
    let mut f = Fixture::new(crate::session::ProcessForm::App);
    let (j, _) = approved(&f).await;
    let v = issue(&f, &j).await;
    post(&f, &j, &v, THREAD_A).await;
    f.calls(1);
    f.reopen();
    let (_, body) = get(&f, &j, &v, THREAD_A).await;
    assert_queued(&body);
    f.calls(1);
}
#[tokio::test]
async fn codex_native_queue_delivery_interrupted_recovers_unknown_without_spawn() {
    let mut f = Fixture::new(crate::session::ProcessForm::App);
    let (j, _) = approved(&f).await;
    let v = issue(&f, &j).await;
    delivery::fail_next_settle();
    post(&f, &j, &v, THREAD_A).await;
    f.calls(1);
    f.reopen();
    let (_, body) = get(&f, &j, &v, THREAD_A).await;
    assert_eq!(body["phase"], "unknown");
    f.calls(1);
    let c = Connection::open(&f.path).unwrap();
    let phase: String = c
        .query_row("SELECT phase FROM codex_native_queue_actions", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(phase, "unknown");
}

async fn outcome_case(outcome: nq::NativeQueueCliOutcome, phase: &str, reason: Option<&str>) {
    let f = Fixture::new(crate::session::ProcessForm::App);
    f.outcome(outcome);
    let (j, _) = approved(&f).await;
    let v = issue(&f, &j).await;
    let (_, body) = post(&f, &j, &v, THREAD_A).await;
    f.calls(1);
    assert_eq!(body["phase"], phase, "{body}");
    if let Some(reason) = reason {
        assert_eq!(body["reasonCode"], reason);
    }
    if phase == "unknown" {
        assert_eq!(body["receipt"]["delivery"], "unknown_delivery");
    } else {
        assert_eq!(body["mightHaveSubmitted"], false);
    }
    let (_, again) = get(&f, &j, &v, THREAD_A).await;
    assert_eq!(again["phase"], phase);
    f.calls(1);
}
#[tokio::test]
async fn codex_native_queue_delivery_timeout_unknown() {
    outcome_case(
        nq::NativeQueueCliOutcome::Timeout,
        "unknown",
        Some("nq_cli_timeout"),
    )
    .await;
}
#[tokio::test]
async fn codex_native_queue_delivery_nonzero_unknown() {
    outcome_case(
        nq::NativeQueueCliOutcome::Exited {
            code: 1,
            queue_id: None,
        },
        "unknown",
        None,
    )
    .await;
}
#[tokio::test]
async fn codex_native_queue_delivery_missing_queue_id_unknown() {
    outcome_case(
        nq::NativeQueueCliOutcome::Exited {
            code: 0,
            queue_id: None,
        },
        "unknown",
        None,
    )
    .await;
}
#[tokio::test]
async fn codex_native_queue_delivery_spawn_not_started_is_not_sent() {
    outcome_case(
        nq::NativeQueueCliOutcome::SpawnNotStarted { code: 5 },
        "not_sent",
        None,
    )
    .await;
}
#[tokio::test]
async fn codex_native_queue_delivery_settle_failure_projects_unknown() {
    let f = Fixture::new(crate::session::ProcessForm::App);
    let (j, _) = approved(&f).await;
    let v = issue(&f, &j).await;
    delivery::fail_next_settle();
    let (_, body) = post(&f, &j, &v, THREAD_A).await;
    f.calls(1);
    assert_eq!(body["phase"], "unknown");
    assert_eq!(body["reasonCode"], "nq_ledger_commit_failed");
    let c = Connection::open(&f.path).unwrap();
    let phase: String = c
        .query_row("SELECT phase FROM codex_native_queue_actions", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(phase, "about_to_spawn");
    let (_, body) = get(&f, &j, &v, THREAD_A).await;
    assert_eq!(body["phase"], "unknown");
    f.calls(1);
}
#[tokio::test]
async fn codex_native_queue_delivery_three_entries_have_identical_projection() {
    let f = Fixture::new(crate::session::ProcessForm::App);
    let (j, _) = approved(&f).await;
    let v = issue(&f, &j).await;
    let (_, a) = post(&f, &j, &v, THREAD_A).await;
    f.calls(1);
    let (_, b) = post(&f, &j, &v, THREAD_A).await;
    let (_, c) = get(&f, &j, &v, THREAD_A).await;
    assert_queued(&a);
    assert_eq!(a, b);
    assert_eq!(a, c);
    f.calls(1);
}
#[tokio::test]
async fn codex_native_queue_delivery_wrong_thread_or_device_cannot_write_or_read() {
    let f = Fixture::new(crate::session::ProcessForm::App);
    let (j, _) = approved(&f).await;
    let v = issue(&f, &j).await;
    let (other, _) = pair(&f.app).await;
    let before = f.business_snapshot();
    for (jar, thread) in [(&j, THREAD_B), (&other, THREAD_A)] {
        let (s, _) = post(&f, jar, &v, thread).await;
        assert!(s == StatusCode::FORBIDDEN || s == StatusCode::NOT_FOUND);
        let (s, _) = get(&f, jar, &v, thread).await;
        assert!(s == StatusCode::FORBIDDEN || s == StatusCode::NOT_FOUND);
    }
    assert_eq!(before, f.business_snapshot());
    assert_eq!(f.action_count(), 0);
    f.calls(0);
}
#[tokio::test]
async fn codex_native_queue_delivery_missing_and_wrong_ticket_do_not_write() {
    let f = Fixture::new(crate::session::ProcessForm::App);
    let (j, _) = approved(&f).await;
    let v = issue(&f, &j).await;
    let before = f.business_snapshot();
    for ticket in [Value::Null, json!("wrong")] {
        let mut x = v.clone();
        x["actionTicket"] = ticket;
        let (s, _) = post(&f, &j, &x, THREAD_A).await;
        assert!(s.is_client_error());
    }
    assert_eq!(before, f.business_snapshot());
    assert_eq!(f.action_count(), 0);
    f.calls(0);
}
#[tokio::test]
async fn codex_native_queue_delivery_revoked_approval_does_not_write() {
    let f = Fixture::new(crate::session::ProcessForm::App);
    let (j, _) = approved(&f).await;
    let v = issue(&f, &j).await;
    std::fs::remove_file(f.env.root.path().join(nq::APPROVED_DEVICE_FILE)).unwrap();
    let before = f.business_snapshot();
    let (s, _) = post(&f, &j, &v, THREAD_A).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    assert_eq!(before, f.business_snapshot());
    f.calls(0);
}

#[tokio::test]
async fn codex_native_queue_delivery_expired_ticket_never_spawns() {
    let f = Fixture::new(crate::session::ProcessForm::App);
    let (j, _) = approved(&f).await;
    let v = issue(&f, &j).await;
    f.clock.fetch_add(120_001, Ordering::SeqCst);
    let (_, body) = post(&f, &j, &v, THREAD_A).await;
    f.calls(0);
    assert_eq!(f.action_count(), 0);
    assert_eq!(body["phase"], "not_sent");
    assert_eq!(body["reasonCode"], "nq_ticket_expired");
}
#[tokio::test]
async fn codex_native_queue_delivery_pause_before_post_never_spawns() {
    let f = Fixture::new(crate::session::ProcessForm::App);
    let (j, _) = approved(&f).await;
    let v = issue(&f, &j).await;
    Connection::open(&f.path).unwrap().execute("INSERT INTO codex_queue_pause(thread_id,paused_at,pause_reason,pause_token) VALUES (?1,?2,'test','pause')",rusqlite::params![THREAD_A,f.clock.load(Ordering::SeqCst)]).unwrap();
    let before = f.business_snapshot();
    let (status, body) = post(&f, &j, &v, THREAD_A).await;
    assert!(
        status.is_client_error() || (status == StatusCode::OK && body["phase"] == "not_sent"),
        "{status} {body}"
    );
    assert_eq!(before, f.business_snapshot());
    assert_eq!(f.action_count(), 0);
    f.calls(0);
}

fn meta(id: &str) -> Value {
    json!({"type":"session_meta","payload":{"id":id,"cwd":"/synthetic"}})
}
fn user(text: &str) -> Value {
    json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":text}]}})
}
fn assistant(text: &str) -> Value {
    json!({"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"text","text":text}]}})
}
fn event(kind: &str) -> Value {
    json!({"type":"event_msg","payload":{"type":kind,"turn_id":"turn_1"}})
}
fn write_records(path: &std::path::Path, records: &[Value]) {
    let mut bytes = String::new();
    for record in records {
        bytes.push_str(&record.to_string());
        bytes.push('\n');
    }
    std::fs::write(path, bytes).unwrap();
}
fn append_records(path: &std::path::Path, records: &[Value]) {
    use std::io::Write;
    let mut file = std::fs::OpenOptions::new().append(true).open(path).unwrap();
    for record in records {
        writeln!(file, "{record}").unwrap();
    }
    file.flush().unwrap();
}
fn controlled_refusal(status: StatusCode, body: &Value) {
    assert!(
        status.is_client_error() || (status == StatusCode::OK && body["phase"] == "not_sent"),
        "{status} {body}"
    );
}
#[tokio::test]
async fn codex_native_queue_delivery_revoke_before_freeze_prevents_cli() {
    let f = Fixture::new(crate::session::ProcessForm::App);
    let (j, _) = approved(&f).await;
    let v = issue(&f, &j).await;
    Connection::open(&f.path)
        .unwrap()
        .execute(
            "INSERT INTO codex_write_revoke(action_id,revoked_at,reason) VALUES (?1,?2,'test')",
            rusqlite::params![
                v["actionId"].as_str().unwrap(),
                f.clock.load(Ordering::SeqCst)
            ],
        )
        .unwrap();
    let before = f.business_snapshot();
    let (status, body) = post(&f, &j, &v, THREAD_A).await;
    f.calls(0);
    assert_eq!(f.action_count(), 0);
    assert_eq!(before, f.business_snapshot());
    controlled_refusal(status, &body);
}
struct RevokeAtSpawn {
    calls: Arc<AtomicUsize>,
    path: PathBuf,
    action_id: String,
}
impl nq::NativeQueueCliExecutor for RevokeAtSpawn {
    fn exec_queue(
        &self,
        _: &std::path::Path,
        thread: &str,
        text: &str,
        _: u64,
    ) -> nq::NativeQueueCliOutcome {
        self.calls.fetch_add(1, Ordering::SeqCst);
        nq::record_cli_exec();
        assert_eq!(thread, THREAD_A);
        assert_eq!(text, "synthetic");
        let c = Connection::open(&self.path).unwrap();
        let phase: String = c
            .query_row(
                "SELECT phase FROM codex_native_queue_actions WHERE action_id=?1",
                [&self.action_id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(phase, "about_to_spawn");
        c.execute(
            "UPDATE codex_write_revoke SET revoked_at=123, reason='late' WHERE action_id=?1",
            [&self.action_id],
        )
        .unwrap();
        nq::NativeQueueCliOutcome::Exited {
            code: 0,
            queue_id: Some("qmsg_1".into()),
        }
    }
}
#[tokio::test]
async fn codex_native_queue_delivery_revoke_after_freeze_only_reads_original_action() {
    let f = Fixture::new(crate::session::ProcessForm::App);
    let (j, _) = approved(&f).await;
    let v = issue(&f, &j).await;
    delivery::install_test_cli_executor(Some(Arc::new(RevokeAtSpawn {
        calls: f.calls.clone(),
        path: f.path.clone(),
        action_id: v["actionId"].as_str().unwrap().to_owned(),
    })));
    let (_, first) = post(&f, &j, &v, THREAD_A).await;
    f.calls(1);
    assert_queued(&first);
    let (_, replay) = post(&f, &j, &v, THREAD_A).await;
    let (_, read) = get(&f, &j, &v, THREAD_A).await;
    assert_eq!(first, replay);
    assert_eq!(first, read);
    assert_eq!(f.action_count(), 1);
    f.calls(1);
}
async fn queued_fixture() -> (Fixture, String, Value) {
    let f = Fixture::new(crate::session::ProcessForm::App);
    let (j, _) = approved(&f).await;
    let v = issue(&f, &j).await;
    let (_, body) = post(&f, &j, &v, THREAD_A).await;
    f.calls(1);
    assert_queued(&body);
    (f, j, v)
}
async fn expect_phase(f: &Fixture, j: &str, v: &Value, expected: &str) -> Value {
    let (status, body) = get(f, j, v, THREAD_A).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["phase"], expected, "{body}");
    let (status, replay) = post(f, j, v, THREAD_A).await;
    assert_eq!(status, StatusCode::OK, "{replay}");
    assert_eq!(body, replay);
    f.calls(1);
    body
}
fn outstanding(f: &Fixture) -> i64 {
    Connection::open(&f.path)
        .unwrap()
        .query_row("SELECT compat_outstanding FROM codex_actions", [], |r| {
            r.get(0)
        })
        .unwrap()
}
#[tokio::test]
async fn codex_native_queue_delivery_history_user_observed_by_get_and_replay() {
    let (f, j, v) = queued_fixture().await;
    append_records(&f.rollout, &[user("synthetic")]);
    let body = expect_phase(&f, &j, &v, "observed_in_thread").await;
    assert_eq!(body["status"], "desktop_native_queue_observed");
    assert_ne!(body["receipt"]["delivery"], "delivered");
    assert_eq!(outstanding(&f), 1);
}
#[tokio::test]
async fn codex_native_queue_delivery_history_same_batch_reply_completed() {
    let (f, j, v) = queued_fixture().await;
    append_records(
        &f.rollout,
        &[
            event("task_started"),
            user("synthetic"),
            assistant("reply"),
            event("task_complete"),
        ],
    );
    // 首次只读核对只允许从 queued_waiting 落到 observed_in_thread；
    // 同批次的完整回合在第二次核对才升级为 replied_completed。
    let (_, observed) = get(&f, &j, &v, THREAD_A).await;
    assert_eq!(observed["phase"], "observed_in_thread", "{observed}");
    let (_, body) = post(&f, &j, &v, THREAD_A).await;
    f.calls(1);
    assert_eq!(body["phase"], "replied_completed", "{body}");
    assert_eq!(body["status"], "desktop_native_queue_replied", "{body}");
    let (_, again) = get(&f, &j, &v, THREAD_A).await;
    assert_eq!(again, body);
    let (_, replay) = post(&f, &j, &v, THREAD_A).await;
    assert_eq!(replay, body);
    f.calls(1);
    assert_eq!(outstanding(&f), 0);
}
#[tokio::test]
async fn codex_native_queue_delivery_history_late_reply_requires_completion() {
    let (f, j, v) = queued_fixture().await;
    append_records(&f.rollout, &[event("task_started"), user("synthetic")]);
    expect_phase(&f, &j, &v, "observed_in_thread").await;
    append_records(&f.rollout, &[assistant("late reply")]);
    expect_phase(&f, &j, &v, "observed_in_thread").await;
    append_records(&f.rollout, &[event("task_complete")]);
    expect_phase(&f, &j, &v, "replied_completed").await;
    assert_eq!(outstanding(&f), 0);
}

#[tokio::test]
async fn codex_native_queue_delivery_history_old_matching_text_stays_queued() {
    let f = Fixture::new(crate::session::ProcessForm::App);
    write_records(
        &f.rollout,
        &[meta(THREAD_A), user("synthetic"), assistant("old reply")],
    );
    let (j, _) = approved(&f).await;
    let v = issue(&f, &j).await;
    let (_, body) = post(&f, &j, &v, THREAD_A).await;
    f.calls(1);
    assert_queued(&body);
    expect_phase(&f, &j, &v, "queued_waiting").await;
}
#[tokio::test]
async fn codex_native_queue_delivery_history_other_thread_matching_text_stays_queued() {
    let (f, j, v) = queued_fixture().await;
    let other = f.env.root.path().join("thread-b.jsonl");
    write_records(
        &other,
        &[
            meta(THREAD_B),
            user("synthetic"),
            assistant("other reply"),
            event("task_complete"),
        ],
    );
    expect_phase(&f, &j, &v, "queued_waiting").await;
}
#[tokio::test]
async fn codex_native_queue_delivery_history_assistant_matching_text_stays_queued() {
    let (f, j, v) = queued_fixture().await;
    append_records(&f.rollout, &[assistant("synthetic")]);
    expect_phase(&f, &j, &v, "queued_waiting").await;
}
async fn ambiguous_history(records: Vec<Value>) {
    let (f, j, v) = queued_fixture().await;
    append_records(&f.rollout, &records);
    let body = expect_phase(&f, &j, &v, "unknown").await;
    assert_eq!(body["draftMayBeKept"], true);
    assert_eq!(outstanding(&f), 1);
}
#[tokio::test]
async fn codex_native_queue_delivery_history_multiple_matching_users_unknown() {
    ambiguous_history(vec![user("synthetic"), user("synthetic")]).await;
}
#[tokio::test]
async fn codex_native_queue_delivery_history_extra_user_unknown() {
    ambiguous_history(vec![user("synthetic"), user("other")]).await;
}
#[tokio::test]
async fn codex_native_queue_delivery_history_turn_aborted_unknown() {
    ambiguous_history(vec![user("synthetic"), event("turn_aborted")]).await;
}
#[tokio::test]
async fn codex_native_queue_delivery_history_task_failed_unknown() {
    ambiguous_history(vec![user("synthetic"), event("task_failed")]).await;
}
#[tokio::test]
async fn codex_native_queue_delivery_history_duplicate_meta_unknown() {
    ambiguous_history(vec![meta(THREAD_A)]).await;
}
#[tokio::test]
async fn codex_native_queue_delivery_history_generation_changed_unknown() {
    let (f, j, v) = queued_fixture().await;
    let old = f.env.root.path().join("old.jsonl");
    std::fs::rename(&f.rollout, &old).unwrap();
    std::fs::write(&f.rollout, std::fs::read(&old).unwrap()).unwrap();
    let body = expect_phase(&f, &j, &v, "unknown").await;
    assert_eq!(body["draftMayBeKept"], true);
}
#[tokio::test]
async fn codex_native_queue_delivery_history_truncated_unknown() {
    let (f, j, v) = queued_fixture().await;
    write_records(&f.rollout, &[meta(THREAD_A)]);
    let body = expect_phase(&f, &j, &v, "unknown").await;
    assert_eq!(body["draftMayBeKept"], true);
}
#[tokio::test]
async fn codex_native_queue_delivery_history_rewritten_prefix_unknown() {
    let (f, j, v) = queued_fixture().await;
    write_records(
        &f.rollout,
        &[meta(THREAD_A), user("xxx"), assistant("old reply")],
    );
    let body = expect_phase(&f, &j, &v, "unknown").await;
    assert_eq!(body["draftMayBeKept"], true);
}
#[tokio::test]
async fn codex_native_queue_delivery_find_latest_outstanding_action() {
    let (f, j, v) = queued_fixture().await;
    let (status, body) = request(
        &f.app,
        "GET",
        &format!("/m/api/v1/codex/action?nq_thread_id={THREAD_A}"),
        &j,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["actionId"], v["actionId"]);
    assert_queued(&body);
    f.calls(1);
}
#[tokio::test]
async fn codex_native_queue_delivery_get_wrong_thread_or_approved_other_device_is_404() {
    let (f, j, v) = queued_fixture().await;
    let (other, id) = pair(&f.app).await;
    let before = f.business_snapshot();
    let (status, _) = get(&f, &j, &v, THREAD_B).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    f.env.approve(&id);
    let (status, _) = get(&f, &other, &v, THREAD_A).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(before, f.business_snapshot());
    f.calls(1);
}

#[tokio::test]
async fn codex_native_queue_delivery_history_nonmatching_user_unknown() {
    ambiguous_history(vec![user("different")]).await;
}
#[tokio::test]
async fn codex_native_queue_delivery_history_task_interrupted_unknown() {
    ambiguous_history(vec![user("synthetic"), event("task_interrupted")]).await;
}
#[tokio::test]
async fn codex_native_queue_delivery_history_mismatched_turn_ids_unknown() {
    ambiguous_history(vec![
        event("task_started"),
        user("synthetic"),
        assistant("reply"),
        json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":"other_turn"}}),
    ])
    .await;
}
#[tokio::test]
async fn codex_native_queue_delivery_after_freeze_watermark_drift_keeps_barrier() {
    let f = Fixture::new(crate::session::ProcessForm::App);
    let (j, _) = approved(&f).await;
    let v = issue(&f, &j).await;
    let rollout = f.rollout.clone();
    delivery::install_test_after_freeze_hook(Some(Box::new(move || {
        append_records(&rollout, &[user("synthetic")]);
    })));
    let (_, body) = post(&f, &j, &v, THREAD_A).await;
    f.calls(0);
    assert_eq!(body["phase"], "unknown", "{body}");
    assert_eq!(body["status"], "desktop_native_queue_unknown", "{body}");
    assert_eq!(body["reasonCode"], "nq_rollout_changed_after_freeze");
}
#[tokio::test]
async fn codex_native_queue_delivery_ticket_expires_during_freeze_rolls_back() {
    let f = Fixture::new(crate::session::ProcessForm::App);
    let (j, _) = approved(&f).await;
    let v = issue(&f, &j).await;
    let action_id = v["actionId"].as_str().unwrap().to_string();
    let clock = f.clock.clone();
    crate::database::dao::codex_native_queue::install_test_slow_rollout_hook(Some(Box::new(
        move || {
            clock.fetch_add(120_001, Ordering::SeqCst);
        },
    )));
    let before = f.business_snapshot();
    let (status, body) = post(&f, &j, &v, THREAD_A).await;
    f.calls(0);
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["phase"], "not_sent", "{body}");
    assert_eq!(body["reasonCode"], "nq_ticket_expired");
    assert_eq!(f.action_count(), 0);
    assert_eq!(
        ticket_disposition(&f, &action_id).as_deref(),
        Some("expired")
    );
    let after = f.business_snapshot();
    assert_eq!(after[3], before[3], "写撤销表不得变化");
}
#[tokio::test]
async fn codex_native_queue_delivery_unapproved_thread_is_forbidden_without_writes() {
    let f = Fixture::new(crate::session::ProcessForm::App);
    let (j, _) = approved(&f).await;
    let v = issue(&f, &j).await;
    let before = f.business_snapshot();
    // 非批准线程先于会话查找被拒绝：403，零写、零墓碑。
    let (status, body) = request(
        &f.app,
        "POST",
        "/m/api/v1/session-send",
        &j,
        Some(json!({
            "sessionId": "01a17628-1111-7def-8123-00000000dead",
            "text": "synthetic",
            "actionId": v["actionId"],
            "actionTicket": v["actionTicket"],
            "codexRoute": nq::ROUTE,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["error"], "forbidden");
    assert_eq!(before, f.business_snapshot());
    assert_eq!(f.action_count(), 0);
    f.calls(0);
}
#[tokio::test]
async fn codex_native_queue_delivery_same_ticket_waits_for_in_flight_action() {
    struct SharedFactsReset;
    impl Drop for SharedFactsReset {
        fn drop(&mut self) {
            nq::install_test_host_facts(None);
        }
    }
    let f = Fixture::new(crate::session::ProcessForm::App);
    let _reset = SharedFactsReset;
    let (j, _) = approved(&f).await;
    let v = issue(&f, &j).await;
    let (first, second) = tokio::join!(
        tokio::time::timeout(
            std::time::Duration::from_millis(50),
            post(&f, &j, &v, THREAD_A)
        ),
        tokio::time::timeout(
            std::time::Duration::from_millis(50),
            post(&f, &j, &v, THREAD_A)
        )
    );
    // 两条并发同 ID：最多一次 CLI，其余按幂等投影。
    assert!(f.calls.load(Ordering::SeqCst) <= 1);
    assert_eq!(f.action_count(), 1);
    let _ = (first, second);
    f.calls(1);
}
#[tokio::test]
async fn codex_native_queue_delivery_history_incomplete_tail_keeps_queued() {
    let (f, j, v) = queued_fixture().await;
    use std::io::Write;
    write!(
        std::fs::OpenOptions::new()
            .append(true)
            .open(&f.rollout)
            .unwrap(),
        "{{\"type\":\"response_item\""
    )
    .unwrap();
    let body = expect_phase(&f, &j, &v, "queued_waiting").await;
    assert_eq!(body["status"], "desktop_native_queue_queued", "{body}");
    assert_eq!(outstanding(&f), 1);
    f.calls(1);
}

/// 观察锚（用户记录末尾 + 回合 ID）。
fn observed_anchor(f: &Fixture) -> (Option<i64>, Option<String>) {
    let c = Connection::open(&f.path).unwrap();
    c.query_row(
        "SELECT observed_user_record_end, observed_turn_id \
         FROM codex_native_queue_actions",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
    .unwrap()
}
fn ticket_disposition(f: &Fixture, action_id: &str) -> Option<String> {
    Connection::open(&f.path)
        .unwrap()
        .query_row(
            "SELECT disposition FROM codex_native_queue_ticket WHERE action_id=?1",
            [action_id],
            |r| r.get(0),
        )
        .unwrap()
}
fn audit_count(f: &Fixture) -> i64 {
    Connection::open(&f.path)
        .unwrap()
        .query_row("SELECT count(*) FROM write_audit", [], |r| r.get(0))
        .unwrap()
}
/// 一个完整新回合：开始 → 用户 → 回复 → 完成（同一 turn_id）。
fn full_new_turn() -> Vec<Value> {
    vec![
        event("task_started"),
        user("synthetic"),
        assistant("reply"),
        event("task_complete"),
    ]
}
#[tokio::test]
async fn codex_native_queue_delivery_first_claim_rejects_changed_host_generation() {
    let f = Fixture::new(crate::session::ProcessForm::App);
    let (j, _) = approved(&f).await;
    let v = issue(&f, &j).await;
    // 领票后换代：宿主代际与票据冻结值不一致 → 零写零投递。
    let mut changed = facts();
    changed.host_create_time = Some("43".into());
    nq::install_test_host_facts(Some(changed));
    let before = f.business_snapshot();
    let (status, body) = post(&f, &j, &v, THREAD_A).await;
    f.calls(0);
    assert_eq!(before, f.business_snapshot());
    assert_eq!(f.action_count(), 0);
    controlled_refusal(status, &body);
}
#[tokio::test]
async fn codex_native_queue_delivery_first_claim_rejects_unprovable_host_generation() {
    let f = Fixture::new(crate::session::ProcessForm::App);
    let (j, _) = approved(&f).await;
    let v = issue(&f, &j).await;
    // 宿主代际不可证：缺 pid 或包全名 → 零写零投递。
    let mut unknown = facts();
    unknown.host_pid = None;
    nq::install_test_host_facts(Some(unknown));
    let before = f.business_snapshot();
    let (status, body) = post(&f, &j, &v, THREAD_A).await;
    f.calls(0);
    assert_eq!(before, f.business_snapshot());
    assert_eq!(f.action_count(), 0);
    controlled_refusal(status, &body);
}
#[tokio::test]
async fn codex_native_queue_delivery_original_host_long_observation_completes() {
    let (f, j, v) = queued_fixture().await;
    append_records(
        &f.rollout,
        &[
            event("task_started"),
            user("synthetic"),
            assistant("reply"),
            event("task_complete"),
        ],
    );
    // 首次核对只落 observed；同批次的完整回合在第二次核对才结案。
    let (_, first) = get(&f, &j, &v, THREAD_A).await;
    assert_eq!(first["phase"], "observed_in_thread", "{first}");
    let anchor = observed_anchor(&f);
    assert_eq!(anchor.1.as_deref(), Some("turn_1"));
    let body = expect_phase(&f, &j, &v, "replied_completed").await;
    assert_eq!(body["receipt"]["turnId"], "turn_1");
    assert_eq!(body["reasonCode"], "nq_replied_completed");
    assert_eq!(outstanding(&f), 0);
    assert_eq!(observed_anchor(&f), anchor, "完成不得覆盖首次观察锚");
    f.calls(1);
}

#[tokio::test]
async fn codex_native_queue_delivery_observed_completion_turn_id_loss_blocks_completion() {
    let (f, j, v) = queued_fixture().await;
    append_records(&f.rollout, &[event("task_started"), user("synthetic")]);
    expect_phase(&f, &j, &v, "observed_in_thread").await;
    let anchor = observed_anchor(&f);
    // 完成记录的 turn_id 消失（同文回复仍在）：不得凭此结案/释放屏障。
    append_records(
        &f.rollout,
        &[
            assistant("reply"),
            json!({"type":"event_msg","payload":{"type":"task_complete"}}),
        ],
    );
    let (_, body) = get(&f, &j, &v, THREAD_A).await;
    assert_eq!(body["phase"], "unknown", "{body}");
    assert_eq!(outstanding(&f), 1);
    assert_eq!(observed_anchor(&f), anchor, "回退不得改写首次观察锚");
    f.calls(1);
}

#[tokio::test]
async fn codex_native_queue_delivery_observed_truncated_user_record_blocks_completion() {
    let (f, j, v) = queued_fixture().await;
    append_records(
        &f.rollout,
        &[
            event("task_started"),
            user("synthetic"),
            assistant("reply"),
            event("task_complete"),
        ],
    );
    // 首次核对只允许落 observed（同批完整回合留到第二次核对）。
    let (_, first) = get(&f, &j, &v, THREAD_A).await;
    assert_eq!(first["phase"], "observed_in_thread", "{first}");
    let anchor = observed_anchor(&f);
    // 截短到冻结水位：已观察用户记录消失，不得完成、不得放屏障、锚不回退。
    write_records(
        &f.rollout,
        &[meta(THREAD_A), user("old"), assistant("old reply")],
    );
    let (_, body) = get(&f, &j, &v, THREAD_A).await;
    assert_eq!(body["phase"], "unknown", "{body}");
    assert_eq!(outstanding(&f), 1);
    assert_eq!(observed_anchor(&f), anchor);
    f.calls(1);
}

#[tokio::test]
async fn codex_native_queue_delivery_observed_turn_id_change_blocks_completion() {
    let (f, j, v) = queued_fixture().await;
    append_records(&f.rollout, &[event("task_started"), user("synthetic")]);
    expect_phase(&f, &j, &v, "observed_in_thread").await;
    let anchor = observed_anchor(&f);
    append_records(
        &f.rollout,
        &[
            assistant("reply"),
            json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":"turn_2"}}),
        ],
    );
    let (_, body) = get(&f, &j, &v, THREAD_A).await;
    assert_eq!(body["phase"], "unknown", "{body}");
    assert_eq!(outstanding(&f), 1);
    assert_eq!(observed_anchor(&f), anchor);
    f.calls(1);
}

#[tokio::test]
async fn codex_native_queue_delivery_slow_read_revoke_expiry_zero_writes_zero_cli() {
    let f = Fixture::new(crate::session::ProcessForm::App);
    let (j, _) = approved(&f).await;
    let v = issue(&f, &j).await;
    let action_id = v["actionId"].as_str().unwrap().to_string();
    // 预先登记未撤销的 claim 行；慢读期间由钩子模拟撤权（不另开写连接，避免自锁）。
    Connection::open(&f.path)
        .unwrap()
        .execute(
            "INSERT INTO codex_write_revoke(action_id, revoked_at, reason) VALUES (?1, NULL, 'pre-claim')",
            [&action_id],
        )
        .unwrap();
    let before = f.business_snapshot();
    let audit_before = audit_count(&f);
    let clock = f.clock.clone();
    crate::database::dao::codex_native_queue::install_test_slow_rollout_hook(Some(Box::new(
        move || {
            crate::database::dao::codex_actions::install_test_write_revoke_override(true);
            clock.fetch_add(120_001, Ordering::SeqCst);
        },
    )));
    let (status, body) = post(&f, &j, &v, THREAD_A).await;
    assert!(status.is_client_error(), "{status} {body}");
    assert_ne!(body["phase"], "not_sent", "{body}");
    f.calls(0);
    assert_eq!(f.action_count(), 0);
    assert_eq!(ticket_disposition(&f, &action_id), None, "失权不得封印票据");
    let after = f.business_snapshot();
    for index in [0, 1, 2] {
        assert_eq!(before[index], after[index], "业务表 {index} 发生变化");
    }
    assert_eq!(audit_count(&f), audit_before);
}

#[tokio::test]
async fn codex_native_queue_delivery_slow_read_expiry_seals_exactly_one_row_zero_cli() {
    let f = Fixture::new(crate::session::ProcessForm::App);
    let (j, _) = approved(&f).await;
    let v = issue(&f, &j).await;
    let action_id = v["actionId"].as_str().unwrap().to_string();
    let before = f.business_snapshot();
    let audit_before = audit_count(&f);
    let clock = f.clock.clone();
    crate::database::dao::codex_native_queue::install_test_slow_rollout_hook(Some(Box::new(
        move || {
            clock.fetch_add(120_001, Ordering::SeqCst);
        },
    )));
    let (status, body) = post(&f, &j, &v, THREAD_A).await;
    f.calls(0);
    assert_eq!(status, StatusCode::OK, "{status} {body}");
    assert_eq!(body["phase"], "not_sent", "{body}");
    assert_eq!(body["reasonCode"], "nq_ticket_expired", "{body}");
    assert_eq!(f.action_count(), 0);
    assert_eq!(
        ticket_disposition(&f, &action_id).as_deref(),
        Some("expired"),
        "慢读期间到期必须恰封印一行"
    );
    let after = f.business_snapshot();
    for index in [0, 1] {
        assert_eq!(before[index], after[index], "业务表 {index} 发生变化");
    }
    assert_eq!(audit_count(&f), audit_before);
}
#[tokio::test]
async fn codex_native_queue_delivery_seal_failure_never_reports_not_sent() {
    let f = Fixture::new(crate::session::ProcessForm::App);
    let (j, _) = approved(&f).await;
    let v = issue(&f, &j).await;
    let action_id = v["actionId"].as_str().unwrap().to_string();
    // 拦截票据 UPDATE：封印失败必须上抛存储错误，绝不伪报 not_sent。
    Connection::open(&f.path)
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER block_nq_seal BEFORE UPDATE OF disposition ON codex_native_queue_ticket \
             BEGIN SELECT RAISE(FAIL, 'seal blocked'); END;",
        )
        .unwrap();
    let clock = f.clock.clone();
    crate::database::dao::codex_native_queue::install_test_slow_rollout_hook(Some(Box::new(
        move || {
            clock.fetch_add(120_001, Ordering::SeqCst);
        },
    )));
    let (status, body) = post(&f, &j, &v, THREAD_A).await;
    f.calls(0);
    assert!(
        status == StatusCode::SERVICE_UNAVAILABLE || status == StatusCode::INTERNAL_SERVER_ERROR,
        "封印失败必须报存储不可用，不得 not_sent: {status} {body}"
    );
    assert_ne!(body["phase"], "not_sent", "{body}");
    assert_eq!(f.action_count(), 0);
    assert_eq!(ticket_disposition(&f, &action_id), None);
}

/// 首次观察锚的「未被改写」判据：冻结水位之后、用户记录之前的追加记录被同长
/// 改写时，用户消息正文/末尾与回合 ID 都不变，只有首次观察一次性持久化的前缀
/// 摘要能发现——不得凭「同文 + 同回合 ID」结案放屏障。
#[tokio::test]
async fn codex_native_queue_delivery_observed_rewritten_before_user_blocks_completion() {
    let (f, j, v) = queued_fixture().await;
    append_records(&f.rollout, &[event("task_started"), user("synthetic")]);
    expect_phase(&f, &j, &v, "observed_in_thread").await;
    let anchor = observed_anchor(&f);
    let digest: Option<String> = Connection::open(&f.path)
        .unwrap()
        .query_row(
            "SELECT prefix_sha256 FROM codex_native_queue_observed_anchor",
            [],
            |r| r.get(0),
        )
        .optional()
        .unwrap();
    assert!(digest.is_some(), "首次观察须一次性持久化前缀摘要");

    // 同长改写 task_started 的 type（event_msg → event_msa）：记录边界、用户
    // 消息摘要、task_complete 的 turn_id 全部不变，仅前缀字节摘要变化。
    let bytes = std::fs::read(&f.rollout).unwrap();
    let needle = b"\"type\":\"event_msg\"";
    let pos = bytes
        .windows(needle.len())
        .position(|w| w == needle)
        .unwrap();
    let mut changed = bytes.clone();
    changed[pos..pos + needle.len()].copy_from_slice(b"\"type\":\"event_msa\"");
    std::fs::write(&f.rollout, changed).unwrap();
    append_records(&f.rollout, &[assistant("reply"), event("task_complete")]);

    let (_, body) = get(&f, &j, &v, THREAD_A).await;
    assert_eq!(body["phase"], "unknown", "{body}");
    assert_eq!(body["reasonCode"], "nq_observed_anchor_changed", "{body}");
    assert_eq!(outstanding(&f), 1);
    assert_eq!(observed_anchor(&f), anchor, "锚不因回退被覆盖");
    f.calls(1);
}

/// 首次观察一次性落库的前缀字节摘要（`codex_native_queue_observed_anchor`）。
fn observed_prefix_digest(f: &Fixture) -> Option<String> {
    Connection::open(&f.path)
        .unwrap()
        .query_row(
            "SELECT prefix_sha256 FROM codex_native_queue_observed_anchor \
             WHERE action_id=(SELECT action_id FROM codex_native_queue_actions)",
            [],
            |r| r.get(0),
        )
        .optional()
        .unwrap()
}

/// 验收 1/3：先复核既有字节锚，再处理半行。
///
/// 首次观察后把文件截短到已观察用户记录中途（末尾无换行 = 半行，但长度仍在
/// 冻结水位之上）。`IncompleteTail` 不得短路字节锚校验，否则「锚已失效 + 半行」
/// 会被当成正常写入而维持 observed。
#[tokio::test]
async fn codex_native_queue_delivery_observed_truncated_anchor_with_half_line_blocks() {
    let (f, j, v) = queued_fixture().await;
    append_records(&f.rollout, &[event("task_started"), user("synthetic")]);
    expect_phase(&f, &j, &v, "observed_in_thread").await;
    let anchor = observed_anchor(&f);
    let digest = observed_prefix_digest(&f);
    assert!(digest.is_some(), "首次观察须持久化前缀摘要");

    let bytes = std::fs::read(&f.rollout).unwrap();
    // 最后一个换行是文件结尾；再往前一个换行之后是已观察的用户记录。
    let eof_newline = bytes.iter().rposition(|&b| b == b'\n').unwrap();
    let user_line_start = bytes[..eof_newline]
        .iter()
        .rposition(|&b| b == b'\n')
        .map(|pos| pos + 1)
        .unwrap();
    let cut = user_line_start + 8;
    assert!(cut < eof_newline, "夹具须保留用户记录部分字节");
    std::fs::write(&f.rollout, &bytes[..cut]).unwrap();

    let (status, body) = get(&f, &j, &v, THREAD_A).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["phase"], "unknown",
        "原锚被截短后又出现半行，不得维持 observed: {body}"
    );
    assert_eq!(body["reasonCode"], "nq_observed_anchor_changed", "{body}");
    assert_eq!(outstanding(&f), 1);
    assert_eq!(observed_anchor(&f), anchor, "回退不得覆盖首次锚");
    assert_eq!(observed_prefix_digest(&f), digest, "回退不得覆盖原字节锚");
    f.calls(1);
}

/// 验收 1/3：锚区间内同长改写 + 尾部半行。
///
/// 改写 `task_started` 的 `type`（同长、记录边界与 turn_id 不变）后再追加半行：
/// 半行处理之前必须先用原前缀摘要发现锚已改写。
#[tokio::test]
async fn codex_native_queue_delivery_observed_rewritten_anchor_with_half_line_blocks() {
    let (f, j, v) = queued_fixture().await;
    append_records(&f.rollout, &[event("task_started"), user("synthetic")]);
    expect_phase(&f, &j, &v, "observed_in_thread").await;
    let anchor = observed_anchor(&f);
    let digest = observed_prefix_digest(&f);
    assert!(digest.is_some());

    let bytes = std::fs::read(&f.rollout).unwrap();
    let needle = b"\"type\":\"event_msg\"";
    let pos = bytes
        .windows(needle.len())
        .position(|window| window == needle)
        .expect("追加段须含 task_started 记录");
    let mut changed = bytes.clone();
    changed[pos..pos + needle.len()].copy_from_slice(b"\"type\":\"event_msa\"");
    std::fs::write(&f.rollout, changed).unwrap();
    use std::io::Write;
    write!(
        std::fs::OpenOptions::new()
            .append(true)
            .open(&f.rollout)
            .unwrap(),
        "{{\"type\":\"response_item\""
    )
    .unwrap();

    let (status, body) = get(&f, &j, &v, THREAD_A).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["phase"], "unknown",
        "字节锚被同长改写后又出现半行，不得维持 observed: {body}"
    );
    assert_eq!(body["reasonCode"], "nq_observed_anchor_changed", "{body}");
    assert_eq!(outstanding(&f), 1);
    assert_eq!(observed_anchor(&f), anchor, "回退不得覆盖首次锚");
    assert_eq!(observed_prefix_digest(&f), digest, "回退不得覆盖原字节锚");
    f.calls(1);
}

/// 验收 2/4：首次只有用户记录（无可靠回合 ID）先落观察态；后来同一字节锚上
/// 唯一可证的回合（task_started / 回复 / task_complete 同 turn_id）到达时，
/// 原子绑定一次并结案；原字节锚不变，CLI 总计恰好 1。
#[tokio::test]
async fn codex_native_queue_delivery_observed_later_single_turn_binding_completes() {
    let (f, j, v) = queued_fixture().await;
    append_records(&f.rollout, &[user("synthetic")]);
    let first = expect_phase(&f, &j, &v, "observed_in_thread").await;
    assert_eq!(first["receipt"]["turnId"], Value::Null, "{first}");
    let anchor = observed_anchor(&f);
    assert!(anchor.0.is_some(), "首次观察须落用户记录末尾");
    assert_eq!(anchor.1, None, "首次只有用户记录，没有可靠回合 ID");
    let digest = observed_prefix_digest(&f);
    assert!(digest.is_some(), "首次观察须持久化前缀摘要");

    // 后补齐唯一可证回合：started / 回复 / complete 同 turn_id。
    append_records(
        &f.rollout,
        &[
            event("task_started"),
            assistant("reply"),
            event("task_complete"),
        ],
    );
    let body = expect_phase(&f, &j, &v, "replied_completed").await;
    assert_eq!(body["receipt"]["turnId"], "turn_1", "{body}");
    assert_eq!(body["reasonCode"], "nq_replied_completed", "{body}");
    assert_eq!(
        observed_anchor(&f),
        (anchor.0, Some("turn_1".to_string())),
        "只允许原子绑定一次回合锚，用户字节锚不得移动"
    );
    assert_eq!(
        observed_prefix_digest(&f),
        digest,
        "后续绑定/结案不得覆盖首次字节锚"
    );
    assert_eq!(outstanding(&f), 0);
    f.calls(1);

    // 终态稳定：再核对仍是同一投影。
    let (_, again) = get(&f, &j, &v, THREAD_A).await;
    assert_eq!(again["phase"], "replied_completed", "{again}");
    assert_eq!(observed_anchor(&f), (anchor.0, Some("turn_1".to_string())));
}

/// 验收 4（守护用例）：有效原锚后仅出现半行 → 维持当前阶段；锚与摘要不得改写。
#[tokio::test]
async fn codex_native_queue_delivery_observed_valid_anchor_half_line_keeps_phase() {
    let (f, j, v) = queued_fixture().await;
    append_records(&f.rollout, &[event("task_started"), user("synthetic")]);
    expect_phase(&f, &j, &v, "observed_in_thread").await;
    let anchor = observed_anchor(&f);
    let digest = observed_prefix_digest(&f);

    use std::io::Write;
    write!(
        std::fs::OpenOptions::new()
            .append(true)
            .open(&f.rollout)
            .unwrap(),
        "{{\"type\":\"response_item\""
    )
    .unwrap();

    let body = expect_phase(&f, &j, &v, "observed_in_thread").await;
    assert_eq!(body["status"], "desktop_native_queue_observed", "{body}");
    assert_eq!(observed_anchor(&f), anchor, "半行不得移动首次锚");
    assert_eq!(observed_prefix_digest(&f), digest, "半行不得改写字节锚");
    assert_eq!(outstanding(&f), 1);
    f.calls(1);
}

/// 验收 1（守护用例）：首次锚与阶段必须同事务落盘。
///
/// 用触发器拦截附属锚表 `INSERT`：整事务回滚，阶段不得单独前进到 observed。
#[tokio::test]
async fn codex_native_queue_delivery_first_anchor_and_phase_are_atomic() {
    let (f, j, v) = queued_fixture().await;
    let c = Connection::open(&f.path).unwrap();
    c.execute_batch(
        "CREATE TABLE IF NOT EXISTS codex_native_queue_observed_anchor (\
             action_id     TEXT PRIMARY KEY REFERENCES codex_native_queue_actions(action_id) ON DELETE CASCADE,\
             prefix_sha256 TEXT NOT NULL\
         );\
         CREATE TRIGGER block_nq_anchor_insert BEFORE INSERT ON codex_native_queue_observed_anchor \
         BEGIN SELECT RAISE(FAIL, 'anchor blocked'); END;",
    )
    .unwrap();
    append_records(&f.rollout, &[event("task_started"), user("synthetic")]);

    let (status, body) = get(&f, &j, &v, THREAD_A).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{status} {body}");
    // 锚写入失败必须连带回滚阶段，绝不留下「observed 但无字节锚」。
    let phase: String = Connection::open(&f.path)
        .unwrap()
        .query_row("SELECT phase FROM codex_native_queue_actions", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(phase, "queued_waiting", "锚失败后阶段不得前进");
    let anchors: i64 = Connection::open(&f.path)
        .unwrap()
        .query_row(
            "SELECT count(*) FROM codex_native_queue_observed_anchor",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(anchors, 0, "事务回滚后不得遗留锚行");
    assert_eq!(outstanding(&f), 1);
    f.calls(1);

    // 去掉拦截后同一证据可正常落锚。
    Connection::open(&f.path)
        .unwrap()
        .execute_batch("DROP TRIGGER block_nq_anchor_insert")
        .unwrap();
    expect_phase(&f, &j, &v, "observed_in_thread").await;
    assert!(observed_prefix_digest(&f).is_some(), "锚与阶段须同事务落盘");
}

/// 验收 6（Task 2 剩余）：索引指针改动但旧 rollout 仍可读。
///
/// 交付后把索引 `threads.rollout_path` 改到替代对象，旧绑定对象保留原位并可读；
/// 旧对象与替代对象都含完整同回合。追加检查必须先复核索引指针：不得按旧对象
/// 认领/结案，更不得读取替代对象；替代对象的回合 ID 绝不出现在投影里。
#[tokio::test]
async fn codex_native_queue_delivery_pointer_drift_old_rollout_readable_no_claim() {
    let f = Fixture::new(crate::session::ProcessForm::App);
    // 走定位器绑定路径（不使用测试夹具覆盖），索引指针才有真实语义。
    delivery::install_test_formal_rollout(None);
    let (j, _) = approved(&f).await;
    let v = issue(&f, &j).await;
    let (_, body) = post(&f, &j, &v, THREAD_A).await;
    f.calls(1);
    assert_queued(&body);

    let bound = f
        .env
        .root
        .path()
        .join(".codex/sessions/2026/12/06")
        .join(format!("rollout-2026-12-06-{THREAD_A}.jsonl"));
    assert!(bound.exists(), "定位器绑定 rollout 须存在");
    let bound_before = std::fs::read(&bound).unwrap();
    // 旧对象仍可读且含完整同回合：若实现仍按旧对象推进就会 observed。
    append_records(&bound, &full_new_turn());

    // 替代对象：同冻结前缀 + 仅另一个回合 ID 的完整回合。按索引重解析并读取
    // 替代对象会得到 turn_replacement 的观察锚，与本用例期望的「零认领」可区分。
    let alternate = bound.with_file_name("rollout-alternate.jsonl");
    let mut alternate_bytes = bound_before;
    alternate_bytes.extend_from_slice(
        format!(
            "{}\n{}\n{}\n{}\n",
            json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"turn_replacement"}}),
            json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"synthetic"}]}}),
            json!({"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"text","text":"reply"}]}}),
            json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":"turn_replacement"}}),
        )
        .as_bytes(),
    );
    std::fs::write(&alternate, alternate_bytes).unwrap();
    let state_db = f.env.root.path().join(".codex/state_5.sqlite");
    let c = Connection::open(&state_db).unwrap();
    c.execute(
        "UPDATE threads SET rollout_path=?1 WHERE id=?2",
        rusqlite::params![alternate.to_string_lossy().to_string(), THREAD_A],
    )
    .unwrap();
    drop(c);

    let (_, body) = get(&f, &j, &v, THREAD_A).await;
    assert_ne!(body["phase"], "observed_in_thread", "{body}");
    assert_ne!(body["phase"], "replied_completed", "{body}");
    assert_eq!(observed_anchor(&f), (None, None));
    assert_ne!(body["receipt"]["turnId"], "turn_replacement", "{body}");
    assert_eq!(outstanding(&f), 1);
    f.calls(1);
}

#[tokio::test]
async fn codex_native_queue_delivery_slow_read_approval_revoked_expiry_zero_writes_zero_cli() {
    let f = Fixture::new(crate::session::ProcessForm::App);
    let (j, _) = approved(&f).await;
    let v = issue(&f, &j).await;
    let action_id = v["actionId"].as_str().unwrap().to_string();
    let before = f.business_snapshot();
    let audit_before = audit_count(&f);
    let clock = f.clock.clone();
    // 慢读期间撤销本机批准 + 推进时钟：既不得封印票据，也不得登记业务写。
    crate::database::dao::codex_native_queue::install_test_slow_rollout_hook(Some(Box::new(
        move || {
            std::fs::remove_file(
                std::path::Path::new(&std::env::var("TUVIS_HOME").unwrap())
                    .join(nq::APPROVED_DEVICE_FILE),
            )
            .ok();
            clock.fetch_add(120_001, Ordering::SeqCst);
        },
    )));
    let (status, body) = post(&f, &j, &v, THREAD_A).await;
    f.calls(0);
    assert!(
        status.is_client_error() || (status == StatusCode::OK && body["phase"] == "not_sent"),
        "{status} {body}"
    );
    assert_eq!(f.action_count(), 0);
    assert_eq!(ticket_disposition(&f, &action_id), None, "失权不得封印票据");
    let after = f.business_snapshot();
    for index in [0, 1, 2] {
        assert_eq!(before[index], after[index], "业务表 {index} 发生变化");
    }
    assert_eq!(audit_count(&f), audit_before);
}

// ============================================================
// R3：回合关系与位置约束（追加段事件归类后的保守判定）
//
// 用户消息正文/末尾与回合 ID 全部来自同一次已验证读取，不得靠重新哈希用户
// 前缀自动通过或自动修好。
//
// task_started 无 ID、完成后又出现回复、完成但 0 回复、或首次即乱序，
// 都必须保守落 unknown（nq_turn_relation_unclear）：不晚绑定 turn_id、
// 不放闸（compat_outstanding == 1）、不追加 CLI。
// ============================================================

/// 无 `turn_id` 的回合事件（R3-3：`TurnStarted` 缺 ID）。
fn event_without_turn(kind: &str) -> Value {
    json!({"type":"event_msg","payload":{"type":kind}})
}

/// 追加与载荷同文的用户记录并确认首次观察（无回合锚），返回观察锚。
async fn observed_late_anchor(f: &Fixture, j: &str, v: &Value) -> (Option<i64>, Option<String>) {
    append_records(&f.rollout, &[user("synthetic")]);
    let body = expect_phase(f, j, v, "observed_in_thread").await;
    assert_eq!(body["receipt"]["turnId"], Value::Null, "{body}");
    let anchor = observed_anchor(f);
    assert!(anchor.0.is_some(), "首次观察须落用户记录末尾");
    assert_eq!(anchor.1, None, "首次只有用户记录，没有可靠回合 ID");
    anchor
}

/// 回合关系不清的统一判据：unknown + 原因码 + 无 turnId + 屏障保持 + 单次 CLI。
fn assert_turn_relation_unclear(f: &Fixture, body: &Value) {
    assert_eq!(body["phase"], "unknown", "{body}");
    assert_eq!(body["reasonCode"], "nq_turn_relation_unclear", "{body}");
    assert_eq!(body["receipt"]["turnId"], Value::Null, "{body}");
    assert_eq!(outstanding(f), 1, "回合关系不清不得释放跨通道屏障");
    f.calls(1);
}

/// R3-1（核心反例）：User → Reply → TurnStarted(T) → TurnComplete(T)。
///
/// 回复的字节位置早于回合开始：无法证明它是回合 T 的回复，不得晚绑定 T、
/// 不得结案放闸。
#[tokio::test]
async fn codex_native_queue_delivery_r3_1_reply_before_turn_started_is_unknown() {
    let (f, j, v) = queued_fixture().await;
    let anchor = observed_late_anchor(&f, &j, &v).await;
    append_records(
        &f.rollout,
        &[
            assistant("reply"),
            event("task_started"),
            event("task_complete"),
        ],
    );
    let body = expect_phase(&f, &j, &v, "unknown").await;
    assert_turn_relation_unclear(&f, &body);
    assert_eq!(
        observed_anchor(&f),
        (anchor.0, None),
        "回复早于回合开始：不得把 T 晚绑定进观察锚"
    );
}

/// R3-2：User → Reply → TurnComplete(T)（缺 task_started，不得猜同回合）。
#[tokio::test]
async fn codex_native_queue_delivery_r3_2_missing_turn_started_is_unknown() {
    let (f, j, v) = queued_fixture().await;
    let anchor = observed_late_anchor(&f, &j, &v).await;
    append_records(&f.rollout, &[assistant("reply"), event("task_complete")]);
    let body = expect_phase(&f, &j, &v, "unknown").await;
    assert_turn_relation_unclear(&f, &body);
    assert_eq!(
        observed_anchor(&f),
        (anchor.0, None),
        "缺 TurnStarted 不得把 T 绑定进观察锚"
    );
}

/// R3-3：TurnStarted(无 ID) → Reply → TurnComplete(T)（开始事件不可配对）。
#[tokio::test]
async fn codex_native_queue_delivery_r3_3_turn_started_without_id_is_unknown() {
    let (f, j, v) = queued_fixture().await;
    let anchor = observed_late_anchor(&f, &j, &v).await;
    append_records(
        &f.rollout,
        &[
            event_without_turn("task_started"),
            assistant("reply"),
            event("task_complete"),
        ],
    );
    let body = expect_phase(&f, &j, &v, "unknown").await;
    assert_turn_relation_unclear(&f, &body);
    assert_eq!(
        observed_anchor(&f),
        (anchor.0, None),
        "无 ID 的 TurnStarted 不得与 T 绑定"
    );
}

/// R3-4：Reply(early) → TurnStarted(T) → Reply(late) → TurnComplete(T)。
///
/// 存在界外回复（早于回合开始）即整体关系不清，不得因界内回复存在而结案。
#[tokio::test]
async fn codex_native_queue_delivery_r3_4_mixed_out_of_range_reply_is_unknown() {
    let (f, j, v) = queued_fixture().await;
    let anchor = observed_late_anchor(&f, &j, &v).await;
    append_records(
        &f.rollout,
        &[
            assistant("early"),
            event("task_started"),
            assistant("late"),
            event("task_complete"),
        ],
    );
    let body = expect_phase(&f, &j, &v, "unknown").await;
    assert_turn_relation_unclear(&f, &body);
    assert_eq!(
        observed_anchor(&f),
        (anchor.0, None),
        "界外回复：不得把 T 晚绑定进观察锚"
    );
}

/// R3-5：首次观察即乱序（先见回复，再见用户）→ 不得一步跳终态。
#[tokio::test]
async fn codex_native_queue_delivery_r3_5_first_batch_out_of_order_unknown() {
    let (f, j, v) = queued_fixture().await;
    append_records(
        &f.rollout,
        &[
            user("synthetic"),
            assistant("reply"),
            event("task_started"),
            event("task_complete"),
        ],
    );
    let body = expect_phase(&f, &j, &v, "unknown").await;
    assert_turn_relation_unclear(&f, &body);
    assert_eq!(
        observed_anchor(&f),
        (None, None),
        "首次即乱序不得先落 observed_in_thread(T)"
    );
}

/// R3-6：二次 User → Reply → TurnStarted(T)（尚无 complete，位置冲突既成事实）。
#[tokio::test]
async fn codex_native_queue_delivery_r3_6_early_reply_before_pending_completion_is_unknown() {
    let (f, j, v) = queued_fixture().await;
    observed_late_anchor(&f, &j, &v).await;
    append_records(&f.rollout, &[assistant("reply"), event("task_started")]);
    let body = expect_phase(&f, &j, &v, "unknown").await;
    assert_turn_relation_unclear(&f, &body);
}

/// R3-7a：TurnStarted(T) → User → Reply1 → TurnComplete(T) → Reply2。
///
/// 完成之后又出现回复：无法归因，不得按正常结案放闸。
#[tokio::test]
async fn codex_native_queue_delivery_r3_7a_reply_after_turn_complete_is_unknown() {
    let (f, j, v) = queued_fixture().await;
    append_records(&f.rollout, &[event("task_started"), user("synthetic")]);
    expect_phase(&f, &j, &v, "observed_in_thread").await;
    append_records(
        &f.rollout,
        &[
            assistant("reply one"),
            event("task_complete"),
            assistant("late reply"),
        ],
    );
    let body = expect_phase(&f, &j, &v, "unknown").await;
    assert_turn_relation_unclear(&f, &body);
}

/// R3-7b：TurnStarted(T) → User → TurnComplete(T)（完成但 0 回复）。
#[tokio::test]
async fn codex_native_queue_delivery_r3_7b_turn_complete_without_reply_is_unknown() {
    let (f, j, v) = queued_fixture().await;
    append_records(&f.rollout, &[event("task_started"), user("synthetic")]);
    expect_phase(&f, &j, &v, "observed_in_thread").await;
    append_records(&f.rollout, &[event("task_complete")]);
    let body = expect_phase(&f, &j, &v, "unknown").await;
    assert_turn_relation_unclear(&f, &body);
}

// ============================================================
// R4-5（P1-4）：三条入口的过期回执逐字段一致
//
// (a) POST /session-send 预检过期、(b) GET /codex/action 过期、
// (c) POST 冻结入口慢读期间过期。三条都必须返回完整非空 `receipt` 对象：
// `{actionId, delivery:"not_sent", route:"desktop_native_queue",
//   turnId:null, envelopeId:null, reasonCode:"nq_ticket_expired"}`，
// 绝不出现 `receipt: null`。
// ============================================================

/// 过期原票的统一回执对象（唯一期望形状）。
fn expired_receipt(action_id: &str) -> Value {
    json!({
        "actionId": action_id,
        "delivery": "not_sent",
        "route": nq::ROUTE,
        "turnId": null,
        "envelopeId": null,
        "reasonCode": nq::NQ_TICKET_EXPIRED,
    })
}

/// 把动作身份替换为占位符：三入口分属不同动作，actionId 必然不同，
/// 逐字段一致性比对只归一动作身份这两处。
fn normalized_action_identity(mut projection: Value) -> Value {
    if let Some(object) = projection.as_object_mut() {
        object.insert("actionId".to_string(), json!("<nq_action>"));
        if let Some(receipt) = object.get_mut("receipt").and_then(Value::as_object_mut) {
            receipt.insert("actionId".to_string(), json!("<nq_action>"));
        }
    }
    projection
}

#[tokio::test]
async fn codex_native_queue_delivery_r4_5_expired_receipt_identical_across_three_entries() {
    // (a) POST 预检过期 + (b) GET /codex/action 过期共用同一张原票：预检封印后
    // GET 走 AlreadyExpired 只读回放，actionId 相同，可逐字比对全部字段。
    let (precheck, get_expired) = {
        let f = Fixture::new(crate::session::ProcessForm::App);
        let (j, _) = approved(&f).await;
        let v = issue(&f, &j).await;
        f.clock.fetch_add(120_001, Ordering::SeqCst);
        let (precheck_status, precheck) = post(&f, &j, &v, THREAD_A).await;
        let (get_status, get_expired) = get(&f, &j, &v, THREAD_A).await;
        f.calls(0);
        assert_eq!(precheck_status, StatusCode::OK, "{precheck}");
        assert_eq!(get_status, StatusCode::OK, "{get_expired}");
        (precheck, get_expired)
    };
    // (c) POST 冻结入口在慢读期间跨过 expires_at：事务内重采时钟并封印过期。
    let slow_read = {
        let f = Fixture::new(crate::session::ProcessForm::App);
        let (j, _) = approved(&f).await;
        let v = issue(&f, &j).await;
        let clock = f.clock.clone();
        crate::database::dao::codex_native_queue::install_test_slow_rollout_hook(Some(Box::new(
            move || {
                clock.fetch_add(120_001, Ordering::SeqCst);
            },
        )));
        let (status, body) = post(&f, &j, &v, THREAD_A).await;
        f.calls(0);
        assert_eq!(status, StatusCode::OK, "{body}");
        body
    };

    // 逐入口核对「not_sent + 非空 receipt + 完整字段」，累积全部违例后一次断言：
    // 任一入口异常都必须让本用例失败，同时失败信息带上三份实际响应。
    let mut violations: Vec<String> = Vec::new();
    for (label, body) in [
        ("post-precheck", &precheck),
        ("get-action", &get_expired),
        ("post-freeze-slow-read", &slow_read),
    ] {
        let action_id = body["actionId"].as_str().unwrap_or("<missing>");
        if body["phase"] != "not_sent" {
            violations.push(format!("{label}: phase={}", body["phase"]));
        }
        if body["status"] != "desktop_native_queue_not_sent" {
            violations.push(format!("{label}: status={}", body["status"]));
        }
        if body["reasonCode"] != nq::NQ_TICKET_EXPIRED {
            violations.push(format!("{label}: reasonCode={}", body["reasonCode"]));
        }
        if !body["receipt"].is_object() {
            violations.push(format!(
                "{label}: receipt 必须是非空对象，实际={}",
                body["receipt"]
            ));
        } else if body["receipt"] != expired_receipt(action_id) {
            violations.push(format!(
                "{label}: receipt 字段与统一形状不一致，实际={}",
                body["receipt"]
            ));
        }
    }
    // 同票 POST 预检与 GET 必须逐字段全等（含 actionId）。
    if precheck != get_expired {
        violations.push("post-precheck != get-action".to_string());
    }
    // 冻结慢读入口持有另一张原票，除动作身份外逐字段全等。
    if normalized_action_identity(precheck.clone()) != normalized_action_identity(slow_read.clone())
    {
        violations.push("post-precheck != post-freeze-slow-read（归一 actionId 后）".to_string());
    }
    assert!(
        violations.is_empty(),
        "三入口过期回执不一致: {violations:#?}\n实际响应:\n  post-precheck={precheck}\n  get-action={get_expired}\n  post-freeze-slow-read={slow_read}"
    );
}
// ============================================================
// R6：隔离读者接入后的门禁用例（设计 §7）
// ============================================================

/// 清空注入的脚本读者客户端（RAII 守卫）。
struct R6ReaderReset;
impl Drop for R6ReaderReset {
    fn drop(&mut self) {
        super::codex_native_queue_reader::reader_client::install_test_reader_client(None);
        identity::install_test_reader_expected(None);
    }
}

/// 全拒绝读者：任何 op 都超时（传输不可证）。
struct R6RejectReader {
    calls: Arc<AtomicUsize>,
}
impl super::codex_native_queue_reader::reader_client::ReaderClient for R6RejectReader {
    fn run_once(
        &self,
        _: &super::codex_native_queue_reader::reader_client::ReaderCall,
    ) -> Result<
        super::codex_native_queue_reader::reader_client::ReaderOutcome,
        super::codex_native_queue_reader::reader_client::ReaderClientError,
    > {
        use super::codex_native_queue_reader::reader_client::{
            CleanupObservation, ReaderClientError,
        };
        self.calls.fetch_add(1, Ordering::SeqCst);
        Err(ReaderClientError::TimedOut {
            cleanup: CleanupObservation::ReapedWithin { elapsed_ms: 0 },
            elapsed_ms: 1500,
        })
    }
}
#[tokio::test]
async fn codex_native_queue_r6_p09_reader_timeout_before_freeze_does_not_send() {
    let f = Fixture::new(crate::session::ProcessForm::App);
    let _reset = R6ReaderReset;
    let (j, _) = approved(&f).await;
    let v = issue(&f, &j).await;
    let before = f.business_snapshot();
    let calls = Arc::new(AtomicUsize::new(0));
    super::codex_native_queue_reader::reader_client::install_test_reader_client(Some(Arc::new(
        R6RejectReader {
            calls: calls.clone(),
        },
    )));
    let (status, body) = post(&f, &j, &v, THREAD_A).await;
    assert!(
        status.is_client_error(),
        "timeout must reject: {status} {body}"
    );
    assert!(calls.load(Ordering::SeqCst) > 0, "reader must be called");
    assert_eq!(f.business_snapshot(), before);
    assert_eq!(f.action_count(), 0);
    f.calls(0);
}

// R6：等长原地改写并恢复 mtime，证明旧文件戳不能替代摘要。
fn r6_rewrite_same_stamp(path: &std::path::Path) {
    use sha2::Digest;
    let before = std::fs::read(path).unwrap();
    let metadata = std::fs::metadata(path).unwrap();
    let modified = filetime::FileTime::from_last_modification_time(&metadata);
    let created = metadata.created().unwrap();
    let first_line = before.iter().position(|&b| b == b'\n').unwrap() + 1;
    let pos = before.windows(3).position(|w| w == b"old").unwrap();
    assert!(pos >= first_line);
    let mut after = before.clone();
    after[pos..pos + 3].copy_from_slice(b"new");
    std::fs::write(path, &after).unwrap();
    filetime::set_file_mtime(path, modified).unwrap();
    let current = std::fs::metadata(path).unwrap();
    assert_eq!(current.len(), metadata.len());
    assert_eq!(current.created().unwrap(), created);
    assert_eq!(
        filetime::FileTime::from_last_modification_time(&current),
        modified
    );
    assert_eq!(&before[..first_line], &after[..first_line]);
    assert_ne!(sha2::Sha256::digest(&before), sha2::Sha256::digest(&after));
}

#[tokio::test]
async fn codex_native_queue_r6_p07_same_stamp_rewrite_before_freeze_rejects_without_writes() {
    let f = Fixture::new(crate::session::ProcessForm::App);
    let _reset = R6ReaderReset;
    let (j, _) = approved(&f).await;
    let v = issue(&f, &j).await;
    let before = f.business_snapshot();
    let audit = audit_count(&f);
    let rollout = f.rollout.clone();
    delivery::install_test_before_freeze_hook(Some(Box::new(move || {
        r6_rewrite_same_stamp(&rollout)
    })));
    let (status, body) = post(&f, &j, &v, THREAD_A).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["reasonCode"], "nq_formal_history_unavailable");
    assert_eq!(before, f.business_snapshot());
    assert_eq!(audit_count(&f), audit);
    assert_eq!(f.action_count(), 0);
    f.calls(0);
}

#[tokio::test]
async fn codex_native_queue_r6_p08_same_stamp_rewrite_after_freeze_keeps_unknown_barrier() {
    let f = Fixture::new(crate::session::ProcessForm::App);
    let _reset = R6ReaderReset;
    let (j, _) = approved(&f).await;
    let v = issue(&f, &j).await;
    let rollout = f.rollout.clone();
    delivery::install_test_after_freeze_hook(Some(Box::new(move || {
        r6_rewrite_same_stamp(&rollout)
    })));
    let (_, body) = post(&f, &j, &v, THREAD_A).await;
    assert_eq!(body["phase"], "unknown", "{body}");
    assert_eq!(body["reasonCode"], "nq_rollout_changed_after_freeze");
    assert_eq!(f.action_count(), 1);
    assert_eq!(
        ticket_disposition(&f, v["actionId"].as_str().unwrap()).as_deref(),
        Some("registered")
    );
    assert_eq!(outstanding(&f), 1);
    let c = Connection::open(&f.path).unwrap();
    let queue_id: Option<String> = c
        .query_row(
            "SELECT cli_queue_id FROM codex_native_queue_actions",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(queue_id, None);
    assert_eq!(observed_anchor(&f), (None, None));
    f.calls(0);
    let _ = get(&f, &j, &v, THREAD_A).await;
    let _ = post(&f, &j, &v, THREAD_A).await;
    f.calls(0);
}

/// P10 共享体：已持久化 `Started(turn_1)` 后，只改写用户记录**之后**的
/// `Started` 记录（删除 / 清空 ID / 换成别的 ID）。
///
/// `[0,user_end)` 的**原锚可仍正确**，因此不得靠重新哈希用户前缀自动通过或
/// 自动修好；已绑 T 的身份丢失必须落 `nq_observed_anchor_changed`。
async fn r6_started_rewritten(mode: &str) {
    let _reset = R6ReaderReset;
    let (f, j, v) = queued_fixture().await;
    append_records(&f.rollout, &[user("synthetic"), event("task_started")]);
    expect_phase(&f, &j, &v, "observed_in_thread").await;
    let anchor = observed_anchor(&f);
    assert_eq!(anchor.1.as_deref(), Some("turn_1"));
    let digest = observed_prefix_digest(&f);
    let bytes = std::fs::read(&f.rollout).unwrap();
    let line_start = bytes[..bytes.len() - 1]
        .iter()
        .rposition(|b| *b == b'\n')
        .unwrap()
        + 1;
    let replacement = match mode {
        "removed" => json!({"type":"event_msg","payload":{"type":"other"}}),
        "empty" => json!({"type":"event_msg","payload":{"type":"task_started","turn_id":""}}),
        "changed" => {
            json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"turn_2"}})
        }
        _ => unreachable!(),
    };
    let mut updated = bytes[..line_start].to_vec();
    updated.extend_from_slice(format!("{replacement}\n").as_bytes());
    std::fs::write(&f.rollout, updated).unwrap();
    append_records(&f.rollout, &[assistant("reply"), event("task_complete")]);
    let (_, body) = get(&f, &j, &v, THREAD_A).await;
    assert_eq!(body["phase"], "unknown", "{mode}: {body}");
    assert_eq!(
        body["reasonCode"], "nq_observed_anchor_changed",
        "{mode}: {body}"
    );
    assert_eq!(outstanding(&f), 1);
    assert_eq!(observed_anchor(&f), anchor);
    assert_eq!(observed_prefix_digest(&f), digest);
    f.calls(1);
}
#[tokio::test]
async fn codex_native_queue_r6_p10_bound_started_removed_keeps_barrier() {
    r6_started_rewritten("removed").await;
}
#[tokio::test]
async fn codex_native_queue_r6_p10_bound_started_empty_keeps_barrier() {
    r6_started_rewritten("empty").await;
}
#[tokio::test]
async fn codex_native_queue_r6_p10_bound_started_changed_keeps_barrier() {
    r6_started_rewritten("changed").await;
}

#[tokio::test]
async fn codex_native_queue_r6_p11_too_many_events_cannot_claim() {
    let _reset = R6ReaderReset;
    let (f, j, v) = queued_fixture().await;
    let mut records = vec![event("task_started"), user("synthetic")];
    records.extend((0..4096).map(|_| assistant("x")));
    records.push(event("task_complete"));
    records.push(user("other"));
    append_records(&f.rollout, &records);
    let (_, body) = get(&f, &j, &v, THREAD_A).await;
    assert_ne!(body["phase"], "observed_in_thread", "{body}");
    assert_ne!(body["phase"], "replied_completed", "{body}");
    assert_eq!(observed_anchor(&f), (None, None));
    assert_eq!(outstanding(&f), 1);
    f.calls(1);
}
// ============================================================
// Task 2 · 脚本化读者客户端（lib 单测的 typed 端口替身）
//
// 契约（R6 §8「窄 `ReaderClient` 操作端口」）：
// * `cfg(test)` 的 lib 单测以**每夹具显式注入**脚本请求/响应；无脚本即拒绝，
//   绝不从路径补数据给当次生产调用；
// * 脚本可以断言**调用顺序**（门 1 / 门 2 / 追加证据）；
// * 脚本**只替换宿主事实/CLI 或显式注入脚本 reader 结果**，不代签来源、忙闲、
//   两道门或同样本。
//
// 本脚本客户端对**真实夹具 rollout 文件**做同核计算（同样的字节摘要、同样的
// 追加段解析），因此：
// * 门 1 / 门 2 的 `VerifyWatermarkA` 真按 SHA-256 判定（等长原地改写必被拒）；
// * `ReadAppendEvidenceA` 产出**同样本**的事件与两锚（父端不再重算摘要）。
// ============================================================

use super::codex_native_queue_reader::protocol::{
    AppendEvent, AppendEvidence, BusyBasis, BusyResult, BusyState, FileId, LocatedObject,
    MaybeAbsentObject, Nullable, ReaderOp, ReaderSuccess, Roots, SessionMetaExpectation,
    UserAnchor, Watermark,
};
use super::codex_native_queue_reader::reader_client::{
    ReaderCall, ReaderClient, ReaderClientError, ReaderOperation,
};
use crate::services::codex_formal_history::{
    read_formal_turn_append_at, FormalTurnEvent, FormalWatermark,
};
/// 脚本读者的可观测轨迹：按 op 记录调用次数与顺序。
#[derive(Debug, Default)]
pub(super) struct ReaderTrace {
    pub ops: Mutex<Vec<ReaderOp>>,
    pub capture: AtomicUsize,
    pub verify: AtomicUsize,
    pub append: AtomicUsize,
    pub busy: AtomicUsize,
}

impl ReaderTrace {
    fn record(&self, op: ReaderOp) {
        match op {
            ReaderOp::CaptureWatermarkA => {
                self.capture.fetch_add(1, Ordering::SeqCst);
            }
            ReaderOp::VerifyWatermarkA => {
                self.verify.fetch_add(1, Ordering::SeqCst);
            }
            ReaderOp::ReadAppendEvidenceA => {
                self.append.fetch_add(1, Ordering::SeqCst);
            }
            ReaderOp::ReadBusyA => {
                self.busy.fetch_add(1, Ordering::SeqCst);
            }
            _ => {}
        }
        if let Ok(mut ops) = self.ops.lock() {
            ops.push(op);
        }
    }
}

/// 脚本读者的故障注入：定点拒绝某个 op（其余 op 正常通过）。
#[derive(Debug, Default, Clone, Copy)]
pub(super) enum ReaderFault {
    #[default]
    None,
    /// 定点拒绝 `VerifyWatermarkA{FreezeGate1}`（门 1）。
    RejectGate1,
    /// 定点拒绝 `VerifyWatermarkA{CliGate2}`（门 2）。
    #[allow(dead_code)]
    RejectGate2,
    /// 全部 op 超时（传输不可证）。
    #[allow(dead_code)]
    Timeout,
}

/// 脚本读者：按 op 在**真实夹具 rollout** 上做同核计算。
pub(super) struct ScriptReader {
    /// 本次投递使用的 rollout 文件（夹具里的真实 A 对象）。
    rollout: std::path::PathBuf,
    /// 脚本故障注入。
    fault: ReaderFault,
    /// 调用轨迹。
    trace: Arc<ReaderTrace>,
    /// 忙闲三态（脚本显式给出；默认空闲）。
    busy: BusyState,
}

impl ScriptReader {
    fn new(rollout: std::path::PathBuf) -> (Arc<Self>, Arc<ReaderTrace>) {
        let trace = Arc::new(ReaderTrace::default());
        (
            Arc::new(Self {
                rollout,
                fault: ReaderFault::None,
                trace: trace.clone(),
                busy: BusyState::Idle,
            }),
            trace,
        )
    }

    fn with_fault(
        rollout: std::path::PathBuf,
        fault: ReaderFault,
    ) -> (Arc<Self>, Arc<ReaderTrace>) {
        let (reader, trace) = Self::new(rollout);
        (
            Arc::new(Self {
                rollout: reader.rollout.clone(),
                fault,
                trace: reader.trace.clone(),
                busy: reader.busy,
            }),
            trace,
        )
    }

    /// 当前 rollout 的完整正式水位（同 `CaptureWatermarkA` 语义）。
    fn capture_watermark(&self, thread_id: &str) -> Option<Watermark> {
        let snapshot = crate::services::codex_formal_history::read_exact_formal_snapshot_at(
            &self.rollout,
            thread_id,
        )
        .ok()?;
        Some(formal_to_protocol(&snapshot.watermark))
    }

    /// 门 1 / 门 2：按**冻结 SHA-256** 复核（等长原地改写必拒）。
    fn verify_watermark(
        &self,
        thread_id: &str,
        watermark: &Watermark,
        gate: super::codex_native_queue_reader::reader_client::WatermarkGate,
    ) -> bool {
        use super::codex_native_queue_reader::reader_client::WatermarkGate;
        let rejected = matches!(
            (self.fault, gate),
            (ReaderFault::Timeout, _)
                | (ReaderFault::RejectGate1, WatermarkGate::FreezeGate1)
                | (ReaderFault::RejectGate2, WatermarkGate::CliGate2)
        );
        if rejected {
            return false;
        }
        let Some(current) = self.capture_watermark(thread_id) else {
            return false;
        };
        // 逐字对照：FileId / 创建代际 / 精确长度 / 记录数 / 前缀 SHA-256。
        current.file_id == watermark.file_id
            && current.file_created == watermark.file_created
            && current.file_len == watermark.file_len
            && current.record_count == watermark.record_count
            && current.session_meta_id == watermark.session_meta_id
            && current.prefix_sha256 == watermark.prefix_sha256
    }

    /// 追加证据：同一样本的事件 + 两锚（父端不再重算摘要）。
    fn read_append_evidence(
        &self,
        thread_id: &str,
        watermark: &Watermark,
        stored_user_end: Option<u64>,
    ) -> Result<AppendEvidence, ReaderClientError> {
        use super::codex_native_queue_reader::protocol::{
            ReaderError, ReaderErrorCode, ReaderStage,
        };
        use crate::services::codex_formal_history::FormalAppendError;
        let baseline = protocol_to_formal(watermark).ok_or_else(|| {
            ReaderClientError::InvalidCall(ReaderError::new(
                ReaderErrorCode::SnapshotIncomplete,
                ReaderStage::Rollout,
            ))
        })?;
        let append = read_formal_turn_append_at(&self.rollout, &baseline).map_err(|error| {
            let code = match error {
                FormalAppendError::GenerationChanged => ReaderErrorCode::WatermarkGenerationChanged,
                FormalAppendError::PrefixMismatch => ReaderErrorCode::AppendPrefixMismatch,
            };
            ReaderClientError::ReaderRejected(ReaderError::new(code, ReaderStage::Rollout))
        })?;
        let mut events = Vec::with_capacity(append.events.len());
        for event in &append.events {
            events.push(match event {
                FormalTurnEvent::UserMessage { record_end, digest } => AppendEvent::UserMessage {
                    record_end: *record_end,
                    digest: Nullable(digest.as_ref().map(hex32)),
                },
                FormalTurnEvent::AbortedMarker { record_end } => AppendEvent::AbortedMarker {
                    record_end: *record_end,
                },
                FormalTurnEvent::FormalAssistantReply { record_end } => {
                    AppendEvent::FormalAssistantReply {
                        record_end: *record_end,
                    }
                }
                FormalTurnEvent::TurnStarted {
                    record_end,
                    turn_id,
                } => {
                    AppendEvent::TurnStarted {
                        record_end: *record_end,
                        // wire 空 ID 按**无可证 ID**编为 `Nullable(None)`。
                        turn_id: Nullable(
                            turn_id
                                .as_deref()
                                .filter(|value| !value.is_empty())
                                .map(str::to_string),
                        ),
                    }
                }
                FormalTurnEvent::TurnComplete {
                    record_end,
                    turn_id,
                } => AppendEvent::TurnComplete {
                    record_end: *record_end,
                    turn_id: Nullable(
                        turn_id
                            .as_deref()
                            .filter(|value| !value.is_empty())
                            .map(str::to_string),
                    ),
                },
                FormalTurnEvent::MalformedRecord { record_end } => AppendEvent::MalformedRecord {
                    record_end: *record_end,
                },
            });
        }
        // 原锚：请求有锚位 ⇒ 回传原位置 + 本次样本前缀摘要（越界时 `digest:null`）。
        let stored_user_anchor = match stored_user_end {
            None => Nullable(None),
            Some(end) => Nullable(Some(UserAnchor {
                record_end: end,
                digest: Nullable(append.prefix_digest_through(end)),
            })),
        };
        // 唯一候选：整段恰有一条 `UserMessage` 时才存在。
        let user_ends: Vec<u64> = append
            .events
            .iter()
            .filter_map(|event| match event {
                FormalTurnEvent::UserMessage { record_end, .. } => Some(*record_end),
                _ => None,
            })
            .collect();
        let unique_user_candidate = match user_ends.as_slice() {
            [end] => Nullable(Some(UserAnchor {
                record_end: *end,
                digest: Nullable(append.prefix_digest_through(*end)),
            })),
            _ => Nullable(None),
        };
        let _ = thread_id;
        Ok(AppendEvidence {
            events,
            tail_incomplete: append.tail_incomplete(),
            sample_len: append.sample_len(),
            last_complete_end: append.last_complete_end(),
            stored_user_anchor,
            unique_user_candidate,
        })
    }
}

impl ReaderClient for ScriptReader {
    fn run_once(
        &self,
        call: &ReaderCall,
    ) -> Result<super::codex_native_queue_reader::reader_client::ReaderOutcome, ReaderClientError>
    {
        use super::codex_native_queue_reader::reader_client::ReaderOutcome;
        self.trace.record(call.operation.op());
        if let ReaderFault::Timeout = self.fault {
            return Err(ReaderClientError::TimedOut {
                cleanup: super::codex_native_queue_reader::reader_client::CleanupObservation::ReapedWithin {
                    elapsed_ms: 0,
                },
                elapsed_ms: 1500,
            });
        }
        let result = match &call.operation {
            ReaderOperation::VerifyBoundA(_) => {
                let valid = identity::established().is_some_and(|runtime| {
                    runtime.locator.thread_id == call.thread_id
                        && runtime.locator.verify_unchanged().is_ok()
                });
                if !valid {
                    return Err(ReaderClientError::ReaderRejected(
                        super::codex_native_queue_reader::protocol::ReaderError::new(
                            super::codex_native_queue_reader::protocol::ReaderErrorCode::BindingMismatch,
                            super::codex_native_queue_reader::protocol::ReaderStage::Request,
                        ),
                    ));
                }
                ReaderSuccess::VerifyBoundA
            }
            ReaderOperation::CaptureWatermarkA(_) => {
                ReaderSuccess::CaptureWatermarkA(
                    self.capture_watermark(&call.thread_id)
                        .ok_or(ReaderClientError::InvalidCall(
                            super::codex_native_queue_reader::protocol::ReaderError::new(
                                super::codex_native_queue_reader::protocol::ReaderErrorCode::SnapshotIncomplete,
                                super::codex_native_queue_reader::protocol::ReaderStage::Rollout,
                            ),
                        ))?,
                )
            }
            ReaderOperation::VerifyWatermarkA {
                watermark, gate, ..
            } => {
                if self.verify_watermark(&call.thread_id, watermark, *gate) {
                    ReaderSuccess::VerifyWatermarkA
                } else {
                    return Err(ReaderClientError::ReaderRejected(
                        super::codex_native_queue_reader::protocol::ReaderError::new(
                            super::codex_native_queue_reader::protocol::ReaderErrorCode::WatermarkPrefixMismatch,
                            super::codex_native_queue_reader::protocol::ReaderStage::Rollout,
                        ),
                    ));
                }
            }
            ReaderOperation::ReadAppendEvidenceA {
                watermark,
                stored_user_end,
                ..
            } => ReaderSuccess::ReadAppendEvidenceA(
                self.read_append_evidence(&call.thread_id, watermark, *stored_user_end)?,
            ),
            ReaderOperation::ReadBusyA(_) => ReaderSuccess::ReadBusyA(BusyResult {
                state: self.busy,
                basis: match self.busy {
                    BusyState::NoEvidence => BusyBasis::None,
                    _ => BusyBasis::History,
                },
            }),
            _ => {
                return Err(ReaderClientError::InvalidCall(
                    super::codex_native_queue_reader::protocol::ReaderError::new(
                        super::codex_native_queue_reader::protocol::ReaderErrorCode::InvalidRequest,
                        super::codex_native_queue_reader::protocol::ReaderStage::Request,
                    ),
                ))
            }
        };
        Ok(ReaderOutcome {
            id: "script".to_string(),
            result,
        })
    }
}

/// 父端 `FormalWatermark` → 协议 `Watermark`（与生产转换同口径）。
fn formal_to_protocol(watermark: &FormalWatermark) -> Watermark {
    Watermark {
        file_id: FileId {
            volume: watermark.file_identity.0,
            index: watermark.file_identity.1,
        },
        file_created: watermark.file_created,
        session_meta_id: watermark.session_meta_id.clone(),
        file_len: watermark.file_len,
        record_count: watermark.record_count,
        prefix_sha256: hex32(&watermark.prefix_sha256),
    }
}

/// 协议 `Watermark` → 父端 `FormalWatermark`。
fn protocol_to_formal(watermark: &Watermark) -> Option<FormalWatermark> {
    let mut prefix = [0u8; 32];
    for (index, pair) in watermark
        .prefix_sha256
        .as_bytes()
        .as_chunks::<2>()
        .0
        .iter()
        .enumerate()
    {
        let text = std::str::from_utf8(pair).ok()?;
        prefix[index] = u8::from_str_radix(text, 16).ok()?;
    }
    Some(FormalWatermark {
        file_identity: (watermark.file_id.volume, watermark.file_id.index),
        file_created: watermark.file_created,
        session_meta_id: watermark.session_meta_id.clone(),
        file_len: watermark.file_len,
        record_count: watermark.record_count,
        prefix_sha256: prefix,
    })
}

fn hex32(bytes: &[u8; 32]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// 路径的 Win32 文件身份（卷序列号 + 文件索引）。
fn file_id_of(path: &std::path::Path) -> Option<FileId> {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::{
        GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, FILE_FLAG_BACKUP_SEMANTICS,
    };
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0)
        .open(path)
        .ok()?;
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info) }.ok()?;
    let index = ((info.nFileIndexHigh as u64) << 32) | info.nFileIndexLow as u64;
    let id = FileId {
        volume: info.dwVolumeSerialNumber,
        index,
    };
    id.is_nonzero().then_some(id)
}

/// 安装脚本读者：注入读者 `Expected`（写前门与对账的唯一入参来源）+ 脚本客户端。
///
/// `Expected.rollout` 指向**本次夹具真正操作的那个 rollout 文件**（父端生产
/// 路径不再按 `thread_id` 重选 rollout）。
fn install_script_reader(rollout: &std::path::Path) {
    let rollout_id = file_id_of(rollout).expect("夹具 rollout 须可取文件身份");
    let root = rollout.parent().unwrap_or(rollout);
    let codex_home = root.join(".codex");
    let state_db = codex_home.join("state_5.sqlite");
    let history_db = codex_home.join("thread_history_1.sqlite");
    let state_id = file_id_of(&state_db).unwrap_or(rollout_id);
    let history_id = file_id_of(&history_db);
    let root_id = file_id_of(&codex_home).unwrap_or(rollout_id);
    let expected = super::codex_native_queue_reader::protocol::Expected {
        roots: Roots {
            data_root: root.to_string_lossy().into_owned(),
            codex_home: codex_home.to_string_lossy().into_owned(),
        },
        root_id,
        state: LocatedObject {
            path: state_db.to_string_lossy().into_owned(),
            file_id: state_id,
        },
        history: MaybeAbsentObject {
            path: history_db.to_string_lossy().into_owned(),
            file_id: Nullable(history_id),
        },
        rollout: LocatedObject {
            path: rollout.to_string_lossy().into_owned(),
            file_id: rollout_id,
        },
        source: "app".into(),
        originator: "Codex Desktop".into(),
        session_meta: SessionMetaExpectation {
            id: THREAD_A.into(),
            source: Nullable(Some("app".into())),
        },
    };
    identity::install_test_reader_expected(Some(expected));
    let (reader, _trace) = ScriptReader::new(rollout.to_path_buf());
    super::codex_native_queue_reader::reader_client::install_test_reader_client(Some(reader));
}

// ============================================================
// P09 · 定点到门 1 的脚本读者用例（设计 §7）
//
// 设计要求：Task 1 接上 POST 静态 `VerifyBoundA` 或动态 `ReadBusyA` 后，原
// 「全拒绝脚本」可能在更早层返回 client error，让原断言**偶然变绿**而不证明
// IMMEDIATE 内门 1。本用例：
// * 让脚本按 op **正常通过**静态、动态及独立 `CaptureWatermarkA`；
// * **只**拒绝 `VerifyWatermarkA{FreezeGate1}`；
// * 强断真命中门 1（轨迹里确有 `VerifyWatermarkA`）、门 2 为 0（轨迹里没有
//   第二个 `VerifyWatermarkA`）、409 `nq_formal_history_unavailable`、业务快照
//   零变化。
// ============================================================

#[tokio::test]
async fn codex_native_queue_r6_p09_gate1_targeted_rejection_hits_freeze_gate_only() {
    let f = Fixture::new(crate::session::ProcessForm::App);
    let _reset = R6ReaderReset;
    let (j, _) = approved(&f).await;
    let v = issue(&f, &j).await;
    let before = f.business_snapshot();
    let audit = audit_count(&f);
    // 脚本：静态/动态/捕获都正常通过，只定点拒绝门 1。
    let (reader, trace) = ScriptReader::with_fault(f.rollout.clone(), ReaderFault::RejectGate1);
    super::codex_native_queue_reader::reader_client::install_test_reader_client(Some(reader));

    let (status, body) = post(&f, &j, &v, THREAD_A).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(
        body["reasonCode"], "nq_formal_history_unavailable",
        "定点拒绝门 1 必须映射 409 nq_formal_history_unavailable: {body}"
    );
    // 真命中门 1：轨迹里恰有一次 `VerifyWatermarkA`（门 1）。
    let ops = trace.ops.lock().unwrap().clone();
    let verifies = ops
        .iter()
        .filter(|op| **op == ReaderOp::VerifyWatermarkA)
        .count();
    assert_eq!(verifies, 1, "必须真命中门 1 一次，实际轨迹={ops:?}");
    // 门 2 为 0：门 1 拒绝后不得进入 CLI 边界。
    assert_eq!(
        ops.iter()
            .filter(|op| **op == ReaderOp::ReadAppendEvidenceA)
            .count(),
        0,
        "门 1 拒绝后不得进入对账"
    );
    // 捕获确实发生（证明基线来自独立 `CaptureWatermarkA`，不是旧路径戳）。
    assert_eq!(
        trace.capture.load(Ordering::SeqCst),
        1,
        "必须先有一次独立 CaptureWatermarkA"
    );
    // 业务快照零变化 + 零审计 + 零动作行 + 零 CLI。
    assert_eq!(before, f.business_snapshot());
    assert_eq!(audit_count(&f), audit);
    assert_eq!(f.action_count(), 0);
    f.calls(0);
}

// ============================================================
// Task 2 · 取消仲裁、结算所有权与有界门（设计 §2、计划 Task 2 缺口 1–3）
//
// 这些用例只用**本模块**的显式端口（取消令牌 / 结算 guard / 门 2 同步核心），
// 不依赖真实读者进程；reader 子进程的有界监督由 reader 模块的专项用例覆盖。
// ============================================================

/// 结算所有权令牌：`Open → Executing` 的唯一 CLI 边界与取消互斥。
#[test]
fn codex_native_queue_t2_control_cancel_and_execute_are_mutually_exclusive() {
    // 取消先赢：begin_cli 必须失败。
    let cancelled = delivery::DeliveryControl::new();
    assert!(cancelled.cancel(), "首次取消必须成功");
    assert!(cancelled.is_cancelled());
    assert!(!cancelled.begin_cli(), "取消后不得再取得唯一 CLI 边界");
    assert!(
        !cancelled.cancel(),
        "重复取消返回 false（幂等，不重复生效）"
    );

    // CLI 先赢：已 `Executing` 后取消不得回撤已开始的 CLI。
    let executing = delivery::DeliveryControl::new();
    assert!(executing.begin_cli(), "Open 状态必须允许一次性进入 CLI");
    assert!(
        !executing.cancel(),
        "已进入 CLI 后取消不得回撤（结果只能按实际/unknown 收敛）"
    );
    assert!(!executing.is_cancelled());
    assert!(
        !executing.begin_cli(),
        "CLI 边界是单次仲裁（第二次必须失败）"
    );
}

/// 冻结前取消：直接对在飞派发置取消，门 1 闭包立即拒绝 ⇒ 409 保守拒绝、
/// 零写零 CLI（不得消费票据、不得登记动作）。
#[tokio::test]
async fn codex_native_queue_t2_cancel_before_freeze_rejects_without_writes() {
    let f = Fixture::new(crate::session::ProcessForm::App);
    let (j, _) = approved(&f).await;
    let v = issue(&f, &j).await;
    let before = f.business_snapshot();
    let audit = audit_count(&f);
    // 冻结前的停点：模拟客户端断流（future 被丢弃）——置取消。
    delivery::install_test_before_freeze_hook(Some(Box::new(|| {
        assert!(
            delivery::cancel_pending_delivery_for_test(),
            "在飞派发必须持有可取消令牌"
        );
    })));

    let (status, body) = post(&f, &j, &v, THREAD_A).await;
    assert!(
        status == StatusCode::CONFLICT || status == StatusCode::SERVICE_UNAVAILABLE,
        "取消先赢必须保守拒绝：{status} {body}"
    );
    assert_eq!(before, f.business_snapshot(), "取消不得产生任何持久事实");
    assert_eq!(audit_count(&f), audit);
    assert_eq!(f.action_count(), 0);
    f.calls(0);
    assert!(f.actions_count() == 0, "不得登记原生队列行");
}

/// 冻结已提交后取消（门 2 之前）：不启动 CLI，原动作/票据/屏障保留，
/// 落 `unknown + nq_rollout_changed_after_freeze`（绝不 not_sent）。
#[tokio::test]
async fn codex_native_queue_t2_cancel_after_freeze_settles_unknown_without_cli() {
    let f = Fixture::new(crate::session::ProcessForm::App);
    let (j, _) = approved(&f).await;
    let v = issue(&f, &j).await;
    // 冻结提交后的停点：模拟 future 被丢弃（断流/超时）——置取消。
    delivery::install_test_after_freeze_hook(Some(Box::new(|| {
        assert!(
            delivery::cancel_pending_delivery_for_test(),
            "冻结后必须仍持有结算令牌"
        );
    })));

    let (_, body) = post(&f, &j, &v, THREAD_A).await;
    assert_eq!(body["phase"], "unknown", "{body}");
    assert_eq!(
        body["reasonCode"], "nq_rollout_changed_after_freeze",
        "冻结后取消只能按结果未知收敛：{body}"
    );
    assert_eq!(f.action_count(), 1, "唯一原动作必须保留");
    assert_eq!(
        ticket_disposition(&f, v["actionId"].as_str().unwrap()).as_deref(),
        Some("registered"),
        "票据保持已登记（不因取消回滚已提交事实）"
    );
    assert_eq!(outstanding(&f), 1, "屏障必须保持");
    assert_eq!(observed_anchor(&f), (None, None), "不得写观察锚");
    // CLI 计数为 0：取消先赢，门 2 之前就返回。
    f.calls(0);
    // 后续 GET/POST 只读投影同一 unknown，绝不重投。
    let (_, read) = get(&f, &j, &v, THREAD_A).await;
    assert_eq!(read["phase"], "unknown");
    assert_eq!(read["reasonCode"], "nq_rollout_changed_after_freeze");
    let (_, replay) = post(&f, &j, &v, THREAD_A).await;
    assert_eq!(replay["phase"], "unknown");
    f.calls(0);
}

/// 结算 guard 的 `Drop`：未 `disarm` 时把 `about_to_spawn` 收敛为 unknown，
/// 且不覆盖已产生的持久事实（CAS 只命中 about_to_spawn）。
#[test]
fn codex_native_queue_t2_settlement_guard_drop_settles_unknown_once() {
    let f = Fixture::new(crate::session::ProcessForm::App);
    // 手工插入一对 about_to_spawn 行（守卫只关心持久事实，不需要 HTTP 票据）。
    let conn = Connection::open(&f.path).unwrap();
    let now = f.clock.load(Ordering::SeqCst);
    conn.execute(
        "INSERT INTO codex_actions (action_id, device_id, device_name, thread_id, kind, \
         payload_hash, client_message_id, state, route, queued_text, signature_applied, \
         created_at, updated_at, compat_outstanding) \
         VALUES ('t2-guard-action', 'dev', 'iPhone', ?1, 'send', 'h', 'cmid', 'reserved', \
         'desktop_native_queue', NULL, 0, ?2, ?2, 1)",
        rusqlite::params![THREAD_A, now],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO codex_native_queue_actions (action_id, ticket_digest, host_generation, \
         package_version, cli_version, cli_path_digest, rollout_path_digest, watermark_json, \
         phase, might_have_submitted, cli_queue_id, cli_exit_code, observed_user_record_end, \
         observed_turn_id, replied_record_end, reason_code, created_at, updated_at) \
         VALUES ('t2-guard-action', 'd', 'g', 'p', 'c', 'cp', 'rp', ?1, 'about_to_spawn', 1, \
         NULL, NULL, NULL, NULL, NULL, NULL, ?2, ?2)",
        rusqlite::params![
            serde_json::to_string(&crate::services::codex_formal_history::FormalWatermark {
                file_identity: (7, 11),
                file_created: 13,
                session_meta_id: THREAD_A.to_string(),
                file_len: 0,
                record_count: 0,
                prefix_sha256: [0u8; 32],
            })
            .unwrap(),
            now
        ],
    )
    .unwrap();
    drop(conn);

    // 模拟 future 在 await 处被丢弃：guard 未 disarm 即析构。
    {
        let control = delivery::DeliveryControl::new();
        let _guard = delivery::DeliverySettlementGuard::new(
            control.clone(),
            f.env_store(),
            "t2-guard-action",
            now,
        );
    }
    let conn = Connection::open(&f.path).unwrap();
    let (phase, reason): (String, Option<String>) = conn
        .query_row(
            "SELECT phase, reason_code FROM codex_native_queue_actions \
             WHERE action_id='t2-guard-action'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(phase, "unknown", "守卫 Drop 必须按结果未知收敛");
    assert_eq!(
        reason.as_deref(),
        Some("nq_rollout_changed_after_freeze"),
        "取消/丢弃先赢只能落冻结后未知"
    );
    let (state, outstanding): (String, i64) = conn
        .query_row(
            "SELECT state, compat_outstanding FROM codex_actions \
             WHERE action_id='t2-guard-action'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(state, "unknown");
    assert_eq!(outstanding, 1, "屏障保持");
    assert_eq!(nq::cli_exec_count(), 0, "守卫绝不开 CLI");
}

/// 已 `disarm` 的结算 guard 不再写兜底事实（正常路径的结案结果不被覆盖）。
#[test]
fn codex_native_queue_t2_disarmed_settlement_guard_does_not_write() {
    let f = Fixture::new(crate::session::ProcessForm::App);
    let conn = Connection::open(&f.path).unwrap();
    let now = f.clock.load(Ordering::SeqCst);
    conn.execute(
        "INSERT INTO codex_actions (action_id, device_id, device_name, thread_id, kind, \
         payload_hash, client_message_id, state, route, queued_text, signature_applied, \
         created_at, updated_at, compat_outstanding) \
         VALUES ('t2-disarm-action', 'dev', 'iPhone', ?1, 'send', 'h', 'cmid', 'accepted', \
         'desktop_native_queue', NULL, 0, ?2, ?2, 1)",
        rusqlite::params![THREAD_A, now],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO codex_native_queue_actions (action_id, ticket_digest, host_generation, \
         package_version, cli_version, cli_path_digest, rollout_path_digest, watermark_json, \
         phase, might_have_submitted, cli_queue_id, cli_exit_code, observed_user_record_end, \
         observed_turn_id, replied_record_end, reason_code, created_at, updated_at) \
         VALUES ('t2-disarm-action', 'd', 'g', 'p', 'c', 'cp', 'rp', ?1, 'queued_waiting', 1, \
         'qmsg_1', 0, NULL, NULL, NULL, 'nq_queued_waiting', ?2, ?2)",
        rusqlite::params![
            serde_json::to_string(&crate::services::codex_formal_history::FormalWatermark {
                file_identity: (7, 11),
                file_created: 13,
                session_meta_id: THREAD_A.to_string(),
                file_len: 0,
                record_count: 0,
                prefix_sha256: [0u8; 32],
            })
            .unwrap(),
            now
        ],
    )
    .unwrap();
    drop(conn);

    {
        let control = delivery::DeliveryControl::new();
        let mut guard = delivery::DeliverySettlementGuard::new(
            control.clone(),
            f.env_store(),
            "t2-disarm-action",
            now,
        );
        guard.disarm();
    }
    let conn = Connection::open(&f.path).unwrap();
    let (phase, queue_id): (String, Option<String>) = conn
        .query_row(
            "SELECT phase, cli_queue_id FROM codex_native_queue_actions \
             WHERE action_id='t2-disarm-action'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(phase, "queued_waiting", "已 disarm 不得改写结案事实");
    assert_eq!(queue_id.as_deref(), Some("qmsg_1"));
}

/// 门 2 同步核心：取消先赢 ⇒ 不启动 CLI（0 次 executor 边界）。
#[test]
fn codex_native_queue_t2_gate2_cancel_wins_before_cli_boundary() {
    let f = Fixture::new(crate::session::ProcessForm::App);
    let _ = &f;
    let control = delivery::DeliveryControl::new();
    control.cancel();
    let executor = Arc::new(Scripted {
        calls: Arc::new(AtomicUsize::new(0)),
        outcome: nq::NativeQueueCliOutcome::Exited {
            code: 0,
            queue_id: Some("qmsg_1".into()),
        },
    });
    let outcome = delivery::run_queue_once_sync(
        executor.clone(),
        &identity::established().expect("M1 运行态").locator,
        None,
        None,
        std::path::Path::new("C:/synthetic/codex.exe"),
        THREAD_A,
        "synthetic",
        &crate::services::codex_formal_history::FormalWatermark {
            file_identity: (7, 11),
            file_created: 13,
            session_meta_id: THREAD_A.to_string(),
            file_len: 0,
            record_count: 0,
            prefix_sha256: [0u8; 32],
        },
        &control,
    );
    assert!(outcome.is_none(), "取消先赢必须返回 None（不进入 CLI）");
    assert_eq!(
        executor.calls.load(Ordering::SeqCst),
        0,
        "取消后不得触达 executor"
    );
    assert_eq!(nq::cli_exec_count(), 0);
}

/// 门 1 / 门 2 有界：reader 端口卡死（pin/CreateProcess/传输不返回）⇒ 父端在
/// 总预算内返回 `false`（不可证 ⇒ 拒绝），绝不无限等待、绝不当作通过。
///
/// 用真实门 1 预算（1500 ms + 250 ms 清退）断言调用返回用时不超过预算 + 余量。
#[test]
fn codex_native_queue_t2_gate1_wait_is_bounded_and_rejects_on_timeout() {
    /// 永久阻塞的读者端口（模拟映像 pin / 子进程创建 / 传输卡死）。
    struct BlockingReader;
    impl super::codex_native_queue_reader::reader_client::ReaderClient for BlockingReader {
        fn run_once(
            &self,
            _: &ReaderCall,
        ) -> Result<super::codex_native_queue_reader::reader_client::ReaderOutcome, ReaderClientError>
        {
            // 明显超过门 1 + 门 2 的总预算，但不过度拖住测试进程退出。
            std::thread::sleep(std::time::Duration::from_secs(3));
            Err(ReaderClientError::CloseFailed)
        }
    }

    let f = Fixture::new(crate::session::ProcessForm::App);
    let _reset = R6ReaderReset;
    super::codex_native_queue_reader::reader_client::install_test_reader_client(Some(Arc::new(
        BlockingReader,
    )));
    let control = delivery::DeliveryControl::new();
    let watermark = crate::services::codex_formal_history::FormalWatermark {
        file_identity: (7, 11),
        file_created: 13,
        session_meta_id: THREAD_A.to_string(),
        file_len: 0,
        record_count: 0,
        prefix_sha256: [0u8; 32],
    };
    let budget = delivery::gate_total_budget_for_test(
        super::codex_native_queue_reader::reader_client::WatermarkGate::FreezeGate1,
    );
    let started = std::time::Instant::now();
    let passed = delivery::verify_watermark_bounded_for_test(
        THREAD_A,
        &watermark,
        super::codex_native_queue_reader::reader_client::WatermarkGate::FreezeGate1,
        &control,
    );
    let elapsed = started.elapsed();
    assert!(!passed, "卡死的 reader 不可证 ⇒ 必须拒绝，绝不当通过");
    assert!(
        elapsed <= budget + std::time::Duration::from_millis(600),
        "门 1 等待必须有硬上界：实际 {elapsed:?}，预算 {budget:?}"
    );
    // 门 2 预算同样有上界（2000 + 250 ms）。
    assert!(
        delivery::gate_total_budget_for_test(
            super::codex_native_queue_reader::reader_client::WatermarkGate::CliGate2
        ) <= std::time::Duration::from_millis(2_250),
        "门 2 总预算必须有硬上界"
    );
    drop(f);
}

/// **未来被丢弃但 worker 已进入门 2** 的具体时序：
///
/// 门 2 的 `VerifyWatermarkA` 已在飞（读者稍后才会返回成功）时取消先赢 ⇒
/// 父端必须丢弃这次成功（不当作通过），并且**不进入 CLI**；随后由
/// `DeliverySettlementGuard::Drop` 按 `unknown` 收敛。
///
/// 判据链：
/// * `cancel()` 在 `Open` 态成功（worker 尚未越过 `begin_cli`）；
/// * `verify_watermark_bounded` 返回前再查 `is_cancelled()` ⇒ 即便读者给出
///   合法成功也一律作废；
/// * `begin_cli()` 随后失败 ⇒ `run_queue_once_sync` 返回 `None`，executor 0 次。
#[test]
fn codex_native_queue_t2_cancel_during_gate2_wait_discards_success_and_skips_cli() {
    /// 先停住、收到信号后才返回「门 2 成功」的读者端口。
    struct SlowOkReader {
        release: Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>,
    }
    impl super::codex_native_queue_reader::reader_client::ReaderClient for SlowOkReader {
        fn run_once(
            &self,
            call: &ReaderCall,
        ) -> Result<super::codex_native_queue_reader::reader_client::ReaderOutcome, ReaderClientError>
        {
            let (lock, cond) = &*self.release;
            let mut released = lock.lock().unwrap();
            while !*released {
                released = cond.wait(released).unwrap();
            }
            if call.operation.op() != ReaderOp::VerifyWatermarkA {
                return Err(ReaderClientError::InvalidCall(
                    super::codex_native_queue_reader::protocol::ReaderError::new(
                        super::codex_native_queue_reader::protocol::ReaderErrorCode::InvalidRequest,
                        super::codex_native_queue_reader::protocol::ReaderStage::Request,
                    ),
                ));
            }
            Ok(
                super::codex_native_queue_reader::reader_client::ReaderOutcome {
                    id: "slow-ok".to_string(),
                    result: ReaderSuccess::VerifyWatermarkA,
                },
            )
        }
    }

    let _f = Fixture::new(crate::session::ProcessForm::App);
    let _reset = R6ReaderReset;
    let release = Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new()));
    // `Fixture::new` 已装好脚本读者的 `Expected`；这里只把**端口**换成慢读者，
    // `Expected` 保持不动（`verify_watermark_via_reader` 会先核 A 对位）。
    super::codex_native_queue_reader::reader_client::install_test_reader_client(Some(Arc::new(
        SlowOkReader {
            release: Arc::clone(&release),
        },
    )));

    let control = delivery::DeliveryControl::new();
    let canceller = control.clone();
    let cancel_thread = std::thread::spawn(move || {
        // 等门 2 的读者线程真的卡住后再取消（模拟 future 此时被丢弃）。
        std::thread::sleep(std::time::Duration::from_millis(60));
        canceller.cancel();
    });
    let executor = Arc::new(Scripted {
        calls: Arc::new(AtomicUsize::new(0)),
        outcome: nq::NativeQueueCliOutcome::Exited {
            code: 0,
            queue_id: Some("qmsg_1".into()),
        },
    });
    // 150 ms 后放行读者：此刻门 2 已在飞，而取消已先到（60 ms）。
    let releaser = {
        let release = Arc::clone(&release);
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(150));
            let (lock, cond) = &*release;
            *lock.lock().unwrap() = true;
            cond.notify_all();
        })
    };
    let outcome = delivery::run_queue_once_sync(
        executor.clone(),
        &identity::established().expect("M1 运行态").locator,
        None,
        None,
        std::path::Path::new("C:/synthetic/codex.exe"),
        THREAD_A,
        "synthetic",
        &crate::services::codex_formal_history::FormalWatermark {
            file_identity: (7, 11),
            file_created: 13,
            session_meta_id: THREAD_A.to_string(),
            file_len: 0,
            record_count: 0,
            prefix_sha256: [0u8; 32],
        },
        &control,
    );
    cancel_thread.join().unwrap();
    releaser.join().unwrap();
    assert!(control.is_cancelled(), "取消必须先赢");
    assert!(
        outcome.is_none(),
        "门 2 在飞期间到达的取消必须作废这次合法成功"
    );
    assert_eq!(
        executor.calls.load(Ordering::SeqCst),
        0,
        "门 2 被取消后不得触达 executor"
    );
    assert_eq!(nq::cli_exec_count(), 0);
}

/// 同票重放：CLI 总调用次数恒 ≤1（首发 1 + 重放 0 + GET 0）。
#[tokio::test]
async fn codex_native_queue_t2_same_ticket_replay_never_exceeds_one_cli_call() {
    let f = Fixture::new(crate::session::ProcessForm::App);
    let (j, _) = approved(&f).await;
    let v = issue(&f, &j).await;
    let (_, first) = post(&f, &j, &v, THREAD_A).await;
    assert_queued(&first);
    for _ in 0..3 {
        let (_, replay) = post(&f, &j, &v, THREAD_A).await;
        assert_eq!(replay, first, "同票重放必须逐字投影原结果");
        let (_, read) = get(&f, &j, &v, THREAD_A).await;
        assert_eq!(read, first);
    }
    assert_eq!(f.calls.load(Ordering::SeqCst), 1, "CLI 总调用次数必须 ≤1");
    assert_eq!(nq::cli_exec_count(), 1);
    assert_eq!(f.action_count(), 1);
}
