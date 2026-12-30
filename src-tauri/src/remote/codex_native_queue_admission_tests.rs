#![cfg(windows)]
// 交接清单（编译期范围：本文件仅在 Windows 测试构建编译）：
// Task 2 删除父侧内核时，以下父端读法覆盖须移交真实 reader 子进程门禁
// `src-tauri/tests/native_queue_reader_process.rs`，逐项补证后才能视为覆盖：
// - `red_locator_*` / `green_locator_*`：来源、首行、重解析点、索引指针、
//   history 缺席或替换、rollout/state 代际、替代对象零打开与正式正文。
// - `green_busy_idle_uses_bound_databases_only`：绑定库忙闲与新库不得取代。
// - `red_ticket_then_first_line_drift_post_zero_delivery`、
//   `red_delivered_then_pointer_drift_no_wrong_close`、
//   `green_positive_ticket_delivery_history_roundtrip`：读者语义与父端资格/投递
//   集成均须保留；子进程单测不能单独证明 HTTP、票据或投递行为。
// - `red_r2_1_*` 至 `red_r2_6_*`：各绑定停点的替换、钉句柄与零内容查询。
// - `app_source_test!`、`unknown_originator_case`：来源拒绝及正式正文/敏感内容
//   隔离；普通数据可用基于事实的脚本测试，文件形态与竞争须真实子进程。
// 当前真进程已有来源漂移、正文、WAL、非法伴随文件和停点到达用例；停点
// 到达不等于覆盖停点期间替换，缺失场景须补测，不得宣称已全部移交。
// 上述名称省略共同前缀 `codex_native_queue_admission_`；这里只标记交接，
// 不改变测试编译条件或断言，也不声称当前测试已通过。
use super::codex_native_queue as nq;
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
use rusqlite::Connection;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tower::ServiceExt;
#[test]
fn codex_native_queue_admission_red_same_file_identity_hard_link() {
    let dir = tempfile::tempdir().unwrap();
    let original = dir.path().join("original");
    let alias = dir.path().join("alias");
    std::fs::write(&original, b"test").unwrap();
    // 不支持硬链接时仍验证同一路径的文件身份。
    let other = if std::fs::hard_link(&original, &alias).is_ok() {
        &alias
    } else {
        &original
    };
    assert!(nq::same_file_identity(&original, other));
}

#[test]
fn codex_native_queue_admission_red_same_file_identity_distinct_same_name() {
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    let first = a.path().join("same");
    let second = b.path().join("same");
    std::fs::write(&first, b"test").unwrap();
    std::fs::write(&second, b"test").unwrap();
    assert!(!nq::same_file_identity(&first, &second));
}

#[test]
fn codex_native_queue_admission_red_same_file_identity_missing() {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("missing");
    assert!(!nq::same_file_identity(&missing, &missing));
}

#[test]
fn codex_native_queue_admission_red_version_accepts_pinned_stdout() {
    assert!(nq::version_output_ok(
        Some(0),
        "codex 0.174.0-alpha.17",
        "diagnostic"
    ));
}

#[test]
fn codex_native_queue_admission_red_version_accepts_stderr_error_with_valid_stdout() {
    // 契约检查退出码和 stdout 版本，stderr 的内容不改变结果。
    assert!(nq::version_output_ok(
        Some(0),
        "codex 0.174.0-alpha.17",
        "error: diagnostic"
    ));
}

#[test]
fn codex_native_queue_admission_red_version_rejects_nonzero_exit() {
    assert!(!nq::version_output_ok(
        Some(1),
        "codex 0.174.0-alpha.17",
        ""
    ));
}

#[test]
fn codex_native_queue_admission_red_version_rejects_missing_version() {
    assert!(!nq::version_output_ok(Some(0), "codex unknown", ""));
}

#[test]
fn codex_native_queue_admission_red_help_accepts_both_flags() {
    assert!(nq::queue_help_output_ok(
        Some(0),
        "--thread THREAD --message MESSAGE",
        ""
    ));
}

#[test]
fn codex_native_queue_admission_red_help_rejects_missing_thread() {
    assert!(!nq::queue_help_output_ok(Some(0), "--message MESSAGE", ""));
}

#[test]
fn codex_native_queue_admission_red_help_rejects_missing_message() {
    assert!(!nq::queue_help_output_ok(Some(0), "--thread THREAD", ""));
}

#[test]
fn codex_native_queue_admission_red_help_rejects_nonzero_exit() {
    assert!(!nq::queue_help_output_ok(Some(1), "--thread --message", ""));
}

#[test]
fn codex_native_queue_admission_red_help_rejects_empty_stdout_with_error() {
    assert!(!nq::queue_help_output_ok(Some(0), "", "error: unavailable"));
}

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
        turn_termination: crate::session::TurnTermination::Unknown,
    }
}

/// 与生产 `RemoteState` 同形，仅替换 store/hub/会话源；其余源全部为空桩，
/// 保证贯穿链不会意外读取真实主目录或发起其它桌面操作。
fn state(store: &DeviceStore, sessions: Vec<crate::session::Session>) -> Arc<RemoteState> {
    state_with_now_source(
        store,
        sessions,
        std::sync::Arc::new(|| chrono::Utc::now().timestamp_millis()),
    )
}

/// 与 [`state`] 同形，但允许注入可推进时钟（R4 事务内时钟 RED 专用）。
fn state_with_now_source(
    store: &DeviceStore,
    sessions: Vec<crate::session::Session>,
    now_source: std::sync::Arc<dyn Fn() -> i64 + Send + Sync>,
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
        now_source,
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

/// 在隔离临时根内建立可验证的 App 原线程身份（`state_5` + 正式 rollout），
/// 装入测试运行态使 `candidate_enabled()` 走已建立运行态的判定。
/// `data_root` 可显式传入错误根，供非法根/错库用例按语义模拟。
pub(super) fn install_test_runtime(
    data_root: PathBuf,
    codex_home_root: &std::path::Path,
    thread: &str,
) {
    let codex_home = codex_home_root.join(".codex");
    let dir = codex_home.join("sessions/2026/12/06");
    std::fs::create_dir_all(&dir).unwrap();
    let rollout = dir.join(format!("rollout-2026-12-06-{thread}.jsonl"));
    let records = [
        json!({"ordinal":0,"type":"session_meta","payload":{"id":thread,"cwd":"C:/synthetic","originator":"Codex Desktop"}}),
        json!({"ordinal":1,"type":"event_msg","payload":{"type":"item_completed","thread_id":thread,"turn_id":"turn-a","item":{"id":"u1","type":"userMessage"}}}),
        json!({"ordinal":2,"type":"event_msg","payload":{"type":"item_completed","thread_id":thread,"turn_id":"turn-a","item":{"id":"a1","type":"agentMessage"}}}),
    ];
    let data = records.iter().map(|v| format!("{v}\n")).collect::<String>();
    std::fs::write(&rollout, data).unwrap();
    let db = Connection::open(codex_home.join("state_5.sqlite")).unwrap();
    // 同一夹具可能被多个 worker / 钩子重复安装，DDL 必须幂等。
    db.execute_batch("CREATE TABLE IF NOT EXISTS threads(id TEXT PRIMARY KEY, source TEXT, archived INTEGER, rollout_path TEXT NOT NULL); DELETE FROM threads;").unwrap();
    db.execute(
        "INSERT INTO threads VALUES(?1,'app',0,?2)",
        rusqlite::params![thread, rollout.to_string_lossy()],
    )
    .unwrap();
    drop(db);
    let locator =
        identity::NativeQueueAppThreadLocator::resolve_with_roots(data_root, codex_home, thread)
            .unwrap();
    identity::install_test_native_queue_runtime(Some(identity::NativeQueueRuntime {
        locator,
        test_only: true,
    }));
}

/// 用用例自带的 `.codex`（正式索引 + 正式 rollout）替换默认运行态，
/// 让正式历史读取确实走该用例的夹具，而不是测试环境守卫的默认合成根。
pub(super) fn install_test_runtime_from_codex(
    data_root: PathBuf,
    codex_home: PathBuf,
    thread: &str,
) {
    let locator =
        identity::NativeQueueAppThreadLocator::resolve_with_roots(data_root, codex_home, thread)
            .unwrap();
    identity::install_test_native_queue_runtime(Some(identity::NativeQueueRuntime {
        locator,
        test_only: true,
    }));
}

/// 在测试线程调用真实绑定内核，所有资料均来自用例的隔离临时目录。
struct BoundFixtureReader;

impl super::codex_native_queue_reader::reader_client::ReaderClient for BoundFixtureReader {
    fn run_once(
        &self,
        call: &super::codex_native_queue_reader::reader_client::ReaderCall,
    ) -> Result<
        super::codex_native_queue_reader::reader_client::ReaderOutcome,
        super::codex_native_queue_reader::reader_client::ReaderClientError,
    > {
        use super::codex_native_queue_reader::protocol::{
            Nullable, ReadAppendEvidenceArgs, ReadMessagesArgs, ReaderArgs, VerifyWatermarkArgs,
        };
        use super::codex_native_queue_reader::reader_client::{
            ReaderClientError, ReaderOperation, ReaderOutcome,
        };
        let args = match &call.operation {
            ReaderOperation::ResolveApprovedA(roots) => ReaderArgs::ResolveApprovedA(roots.clone()),
            ReaderOperation::VerifyBoundA(expected) => ReaderArgs::VerifyBoundA(expected.clone()),
            ReaderOperation::ReadMessagesA { expected, limit } => {
                ReaderArgs::ReadMessagesA(ReadMessagesArgs {
                    expected: expected.clone(),
                    limit: *limit,
                })
            }
            ReaderOperation::ReadBusyA(expected) => ReaderArgs::ReadBusyA(expected.clone()),
            ReaderOperation::CaptureWatermarkA(expected) => {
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
            ) -> Result<(), super::codex_native_queue_reader::protocol::ReaderError> {
                Ok(())
            }
        }
        let result = identity::execute_reader_operation(
            identity::ReaderScope {
                thread_id: &call.thread_id,
            },
            &args,
            &mut Observer,
            &mut identity::ReaderDiagnostics::default(),
        )
        .map_err(ReaderClientError::ReaderRejected)?;
        Ok(ReaderOutcome {
            id: "fixture".into(),
            result,
        })
    }
}

fn install_bound_fixture_reader() {
    use super::codex_native_queue_reader::protocol::{ReaderSuccess, Roots, RootsArgs};
    use super::codex_native_queue_reader::reader_client::{
        ReaderCall, ReaderClient, ReaderOperation,
    };
    let runtime = identity::established().expect("隔离定位器已建立");
    // 进程内包装层也需要**显式启动范围**（fail-closed）：由夹具从已建立的隔离
    // 定位器安装，不从请求帧反推。生产读者子进程仍只认私有 env 白名单。
    let startup = super::codex_native_queue_reader::windows_process::StartupScope::new(
        &runtime.locator.thread_id,
        &runtime.locator.data_root.to_string_lossy(),
        &runtime.locator.codex_home.to_string_lossy(),
    )
    .expect("fixture startup scope must be well-formed");
    identity::install_test_startup_scope(Some(startup));
    let reader = Arc::new(BoundFixtureReader);
    let call = ReaderCall::new(
        &runtime.locator.thread_id,
        ReaderOperation::ResolveApprovedA(RootsArgs {
            roots: Roots {
                data_root: runtime.locator.data_root.to_string_lossy().into_owned(),
                codex_home: runtime.locator.codex_home.to_string_lossy().into_owned(),
            },
        }),
    );
    let ReaderSuccess::ResolveApprovedA(expected) = reader
        .run_once(&call)
        .expect("真实 reader 解析隔离夹具")
        .result
    else {
        panic!("reader 未返回定位描述");
    };
    identity::install_test_reader_expected(Some(expected));
    super::codex_native_queue_reader::reader_client::install_test_reader_client(Some(reader));
}

/// 来源不可证明的用例：装一个故意与磁盘身份不符的定位器，令读前复核
/// 必然以来源未证拒绝，覆盖真实 NQ 读链。
fn install_refusing_test_runtime(codex_home_root: &std::path::Path, thread: &str) {
    let codex_home = codex_home_root.join(".codex");
    identity::install_test_native_queue_runtime(Some(identity::NativeQueueRuntime {
        locator: identity::NativeQueueAppThreadLocator {
            data_root: codex_home_root.to_path_buf(),
            codex_home: codex_home.clone(),
            state_db: codex_home.join("state_5.sqlite"),
            history_db: codex_home.join("thread_history_1.sqlite"),
            rollout: None,
            state_id: (0, 0),
            history_id: None,
            rollout_id: None,
            source: String::new(),
            originator: None,
            session_meta_id: String::new(),
            session_meta_source: None,
            thread_id: thread.to_string(),
        },
        test_only: true,
    }));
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
        nq::reset_test_state();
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
        nq::reset_test_state();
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
    /// 与 `app` 共享同一 SQLite 连接的 store 克隆（R2-6 直接调用投递编排用）。
    store: DeviceStore,
    snapshot: std::cell::RefCell<Vec<Vec<Vec<rusqlite::types::Value>>>>,
}
impl Fixture {
    fn new(form: crate::session::ProcessForm) -> Self {
        Self::with_now_source(form, None)
    }
    /// 可注入时钟的夹具（R4-3 事务内实时时钟 RED 专用）。
    fn with_now_source(
        form: crate::session::ProcessForm,
        now_source: Option<std::sync::Arc<dyn Fn() -> i64 + Send + Sync>>,
    ) -> Self {
        let env = Env::new();
        let path = env.root.path().join(".tuvis").join("tuvis.db");
        let conn = Connection::open(&path).unwrap();
        crate::database::schema::init(&conn).unwrap();
        crate::database::migration::migrate(&conn).unwrap();
        let store = DeviceStore::Owned(Arc::new(Mutex::new(conn)));
        let mut a = session();
        a.form = form;
        let mut b = session();
        b.id = THREAD_B.into();
        let app = match now_source {
            Some(now_source) => {
                crate::remote::server::router(state_with_now_source(&store, vec![a, b], now_source))
            }
            None => crate::remote::server::router(state(&store, vec![a, b])),
        };
        Self {
            env,
            path,
            app,
            store,
            snapshot: std::cell::RefCell::new(Vec::new()),
        }
    }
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

#[tokio::test]
async fn codex_native_queue_admission_positive_issues_bound_ticket_zero_cli() {
    let f = Fixture::new(crate::session::ProcessForm::App);
    let (j, id) = approved(&f).await;
    let v = issue(&f, &j).await;
    assert_eq!(v["channels"], json!([nq::ROUTE]));
    assert_eq!(v["textOnly"], true);
    assert_eq!(v["attachmentUnavailableReasonCode"], "nq_text_only");
    assert!(hex64(&v["hostGenerationDigest"]));
    assert_eq!(v["ticketExpiresInMs"], 120000);
    let c = Connection::open(&f.path).unwrap();
    let (route,device,thread,generation):(String,String,String,String)=c.query_row("SELECT route,device_id,thread_id,host_generation FROM codex_native_queue_ticket WHERE action_id=?1",[v["actionId"].as_str().unwrap()],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).unwrap();
    assert_eq!(route, nq::ROUTE);
    assert_eq!(device, id);
    assert_eq!(thread, THREAD_A);
    assert_eq!(
        generation,
        "OpenAI.Codex_26.1201.5006.0_x64__2p2nqsd0c76g0:123:42"
    );
    assert_eq!(f.counts(), (1, 0));
    assert_eq!(nq::cli_exec_count(), 0);
}
#[tokio::test]
async fn codex_native_queue_admission_pending() {
    let f = Fixture::new(crate::session::ProcessForm::App);
    let (j, _) = pair(&f.app).await;
    let n = f.counts();
    let (s, v) = info(&f, &j, THREAD_A).await;
    f.unchanged(n);
    assert_eq!(s, StatusCode::FORBIDDEN);
    assert_eq!(v["error"], "nq_device_pending_approval");
}
#[tokio::test]
async fn codex_native_queue_admission_wrong_device() {
    let f = Fixture::new(crate::session::ProcessForm::App);
    let (_, id) = pair(&f.app).await;
    f.env.approve(&id);
    let (j, _) = pair(&f.app).await;
    let n = f.counts();
    let (s, _) = info(&f, &j, THREAD_A).await;
    f.unchanged(n);
    assert_eq!(s, StatusCode::FORBIDDEN);
}
#[tokio::test]
async fn codex_native_queue_admission_disabled() {
    let f = Fixture::new(crate::session::ProcessForm::App);
    let (j, _) = approved(&f).await;
    // 候选开关权威源已是「已建立运行态」而非环境变量；撤销测试运行态模拟未启用。
    std::env::remove_var(nq::ENV_SEND);
    identity::install_test_native_queue_runtime(None);
    let n = f.counts();
    let (_, v) = info(&f, &j, THREAD_A).await;
    f.unchanged(n);
    assert_ne!(v["route"], nq::ROUTE);
    assert!(v["actionTicket"].is_null());
}
#[tokio::test]
async fn codex_native_queue_admission_wrong_thread() {
    let f = Fixture::new(crate::session::ProcessForm::App);
    let (j, _) = approved(&f).await;
    let n = f.counts();
    let (s, v) = info(&f, &j, THREAD_B).await;
    f.unchanged(n);
    assert!(
        s == StatusCode::FORBIDDEN || (s == StatusCode::OK && v["injectable"] == false),
        "{s} {v}"
    );
    assert!(v["actionTicket"].is_null());
}
#[tokio::test]
async fn codex_native_queue_admission_cli_card() {
    let f = Fixture::new(crate::session::ProcessForm::Cli);
    let (j, _) = approved(&f).await;
    let n = f.counts();
    let (s, v) = info(&f, &j, THREAD_A).await;
    f.unchanged(n);
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v["injectable"], false);
    assert_eq!(v["reasonCode"], "nq_not_app_session");
}
async fn refusal(change: impl FnOnce(&mut nq::NativeQueueHostFacts), reason: &str) {
    let f = Fixture::new(crate::session::ProcessForm::App);
    let (j, _) = approved(&f).await;
    let mut x = facts();
    change(&mut x);
    nq::install_test_host_facts(Some(x));
    let n = f.counts();
    let (s, v) = info(&f, &j, THREAD_A).await;
    f.unchanged(n);
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["injectable"], false);
    assert_eq!(v["reasonCode"], reason, "{v}");
}
macro_rules! refusal_test {
    ($name:ident,$change:expr,$reason:expr) => {
        #[tokio::test]
        async fn $name() {
            refusal($change, $reason).await;
        }
    };
}
refusal_test!(
    codex_native_queue_admission_host_missing,
    |f: &mut nq::NativeQueueHostFacts| {
        f.host_unique = false;
        f.host_pid = None;
    },
    "nq_official_host_missing"
);
refusal_test!(
    codex_native_queue_admission_host_ambiguous,
    |f: &mut nq::NativeQueueHostFacts| {
        f.host_unique = false;
    },
    "nq_official_host_ambiguous"
);
refusal_test!(
    codex_native_queue_admission_cli_outside,
    |f: &mut nq::NativeQueueHostFacts| {
        f.cli_path = Some("C:/other/codex.exe".into());
    },
    "nq_cli_not_in_package"
);
refusal_test!(
    codex_native_queue_admission_digest,
    |f: &mut nq::NativeQueueHostFacts| {
        f.cli_sha256 = Some("0".repeat(64));
    },
    "nq_cli_digest_mismatch"
);
refusal_test!(
    codex_native_queue_admission_unverified,
    |f: &mut nq::NativeQueueHostFacts| {
        f.cli_version = Some("99.0.0".into());
        f.queue_help_ok = true;
    },
    "nq_package_cli_unverified"
);
refusal_test!(
    codex_native_queue_admission_busy,
    |f: &mut nq::NativeQueueHostFacts| {
        f.thread_idle = Some(true);
    },
    "nq_thread_busy"
);
refusal_test!(
    codex_native_queue_admission_idle_unproven,
    |f: &mut nq::NativeQueueHostFacts| {
        f.thread_idle = None;
    },
    "nq_thread_idle_unproven"
);

#[tokio::test]
async fn codex_native_queue_admission_ipc_priority() {
    let f = Fixture::new(crate::session::ProcessForm::App);
    let (j, _) = approved(&f).await;
    let mut x = facts();
    x.ipc_verified = true;
    nq::install_test_host_facts(Some(x));
    let n = f.counts();
    let (s, v) = info(&f, &j, THREAD_A).await;
    f.unchanged(n);
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v["route"], "desktop_ipc", "{v}");
}
fn old_action(f: &Fixture, id: &str, device: &str, outstanding: i32) {
    Connection::open(&f.path).unwrap().execute("INSERT INTO codex_actions (action_id,device_id,device_name,thread_id,kind,payload_hash,client_message_id,state,route,created_at,updated_at,compat_outstanding) VALUES (?1,?2,'test',?3,'send','hash',?1,'accepted','desktop_uia',1,1,?4)",rusqlite::params![id,device,THREAD_A,outstanding]).unwrap();
}
#[tokio::test]
async fn codex_native_queue_admission_old_action_route_unchanged() {
    let f = Fixture::new(crate::session::ProcessForm::App);
    let (j, id) = approved(&f).await;
    old_action(&f, "old-action", &id, 0);
    let n = f.counts();
    let _ = info(&f, &j, THREAD_A).await;
    assert_eq!(nq::cli_exec_count(), 0);
    let c = Connection::open(&f.path).unwrap();
    let route: String = c
        .query_row(
            "SELECT route FROM codex_actions WHERE action_id='old-action'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(route, "desktop_uia");
    assert_eq!(f.counts().1, n.1);
}
#[tokio::test]
async fn codex_native_queue_admission_unresolved() {
    let f = Fixture::new(crate::session::ProcessForm::App);
    let (j, id) = approved(&f).await;
    old_action(&f, "outstanding", &id, 1);
    let n = f.counts();
    let (s, v) = info(&f, &j, THREAD_A).await;
    f.unchanged(n);
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v["injectable"], false);
    assert_eq!(v["reasonCode"], "nq_action_unresolved", "{v}");
}
#[tokio::test]
async fn codex_native_queue_admission_post_placeholder() {
    use super::codex_native_queue_delivery as delivery;

    struct Scripted;
    impl nq::NativeQueueCliExecutor for Scripted {
        fn exec_queue(
            &self,
            _: &std::path::Path,
            thread: &str,
            text: &str,
            timeout: u64,
        ) -> nq::NativeQueueCliOutcome {
            nq::record_cli_exec();
            assert_eq!(thread, THREAD_A);
            assert_eq!(text, "synthetic");
            assert_eq!(timeout, 10_000);
            nq::NativeQueueCliOutcome::Exited {
                code: 0,
                queue_id: Some("qmsg_1".into()),
            }
        }
    }
    struct ResetDelivery;
    impl Drop for ResetDelivery {
        fn drop(&mut self) {
            delivery::install_test_cli_executor(None);
            delivery::install_test_formal_rollout(None);
        }
    }

    let f = Fixture::new(crate::session::ProcessForm::App);
    let _reset = ResetDelivery;
    install_bound_fixture_reader();
    delivery::install_test_formal_rollout(None);
    delivery::install_test_cli_executor(Some(Arc::new(Scripted)));
    let (j, _) = approved(&f).await;
    let v = issue(&f, &j).await;
    let (s, r) = post(&f, &j, &v, THREAD_A).await;
    assert_eq!(s, StatusCode::OK, "{r}");
    assert_eq!(r["status"], "desktop_native_queue_queued", "{r}");
    assert_eq!(nq::cli_exec_count(), 1);
    let _ = post(&f, &j, &v, THREAD_A).await;
    assert_eq!(nq::cli_exec_count(), 1, "重复提交不得再次执行 CLI");
}
#[tokio::test]
async fn codex_native_queue_admission_post_wrong_device() {
    let f = Fixture::new(crate::session::ProcessForm::App);
    let (j, _) = approved(&f).await;
    let v = issue(&f, &j).await;
    let (other, _) = pair(&f.app).await;
    let n = f.counts();
    let (s, _) = post(&f, &other, &v, THREAD_A).await;
    f.unchanged(n);
    assert!(s == StatusCode::FORBIDDEN || s == StatusCode::NOT_FOUND);
}
#[tokio::test]
async fn codex_native_queue_admission_post_wrong_thread() {
    let f = Fixture::new(crate::session::ProcessForm::App);
    let (j, _) = approved(&f).await;
    let v = issue(&f, &j).await;
    let n = f.counts();
    let (s, _) = post(&f, &j, &v, THREAD_B).await;
    f.unchanged(n);
    assert!(s == StatusCode::FORBIDDEN || s == StatusCode::NOT_FOUND);
}
#[tokio::test]
async fn codex_native_queue_admission_post_expired() {
    let f = Fixture::new(crate::session::ProcessForm::App);
    let (j, _) = approved(&f).await;
    let v = issue(&f, &j).await;
    Connection::open(&f.path)
        .unwrap()
        .execute(
            "UPDATE codex_native_queue_ticket SET expires_at=0 WHERE action_id=?1",
            [v["actionId"].as_str().unwrap()],
        )
        .unwrap();
    let n = f.counts();
    let (s, r) = post(&f, &j, &v, THREAD_A).await;
    let _ = f.counts(); // 合法过期封印允许更新原票。
    f.unchanged(n);
    assert_eq!(s, StatusCode::OK, "{r}");
    assert_eq!(r["status"], "desktop_native_queue_not_sent");
    assert_eq!(r["reasonCode"], "nq_ticket_expired");
}
#[tokio::test]
async fn codex_native_queue_admission_post_generation_changed() {
    let f = Fixture::new(crate::session::ProcessForm::App);
    let (j, _) = approved(&f).await;
    let v = issue(&f, &j).await;
    let mut x = facts();
    x.host_create_time = Some("43".into());
    nq::install_test_host_facts(Some(x));
    let n = f.counts();
    let (_, r) = post(&f, &j, &v, THREAD_A).await;
    f.unchanged(n);
    assert_eq!(r["reasonCode"], "nq_host_generation_changed", "{r}");
}

async fn ipc_post(f: &Fixture, jar: &str, extra: Value) -> (StatusCode, Value) {
    let mut body = json!({"sessionId":THREAD_A,"text":"synthetic","expectedHostId":"test-host-stable","agentType":"codex","actionId":"ipc-test","codexRoute":"desktop_ipc"});
    body.as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    request(&f.app, "POST", "/m/api/v1/session-send", jar, Some(body)).await
}

#[tokio::test]
async fn codex_native_queue_admission_red_ipc_unverified() {
    let f = Fixture::new(crate::session::ProcessForm::App);
    let (j, _) = approved(&f).await;
    let n = f.counts();
    let (s, v) = ipc_post(&f, &j, json!({})).await;
    assert_eq!(s, StatusCode::CONFLICT, "{v}");
    assert_eq!(v["reasonCode"], "codex_send_route_changed");
    f.unchanged(n);
}

#[tokio::test]
async fn codex_native_queue_admission_red_ipc_wrong_key() {
    let f = Fixture::new(crate::session::ProcessForm::App);
    let (j, _) = approved(&f).await;
    super::codex_ipc::install_test_native_queue_ipc_key(Some(
        crate::services::codex_desktop_ipc::types::ThreadKey {
            host_id: "local".into(),
            thread_id: THREAD_B.into(),
        },
    ));
    let n = f.counts();
    let (s, v) = ipc_post(&f, &j, json!({})).await;
    assert_eq!(s, StatusCode::CONFLICT, "{v}");
    assert_eq!(v["reasonCode"], "codex_candidate_thread_mismatch");
    f.unchanged(n);
}

#[tokio::test]
async fn codex_native_queue_admission_red_ipc_queue_only() {
    let f = Fixture::new(crate::session::ProcessForm::App);
    let (j, _) = approved(&f).await;
    let n = f.counts();
    let (s, v) = ipc_post(&f, &j, json!({"queueOnly":true})).await;
    assert_eq!(s, StatusCode::CONFLICT, "{v}");
    assert_eq!(v["reasonCode"], "codex_send_route_changed");
    f.unchanged(n);
}

#[tokio::test]
async fn codex_native_queue_admission_red_post_registered_expired() {
    let f = Fixture::new(crate::session::ProcessForm::App);
    let (j, _) = approved(&f).await;
    let v = issue(&f, &j).await;
    let c = Connection::open(&f.path).unwrap();
    c.execute("UPDATE codex_native_queue_ticket SET expires_at=0, disposition='registered' WHERE action_id=?1", [v["actionId"].as_str().unwrap()]).unwrap();
    let n = f.counts();
    let (s, r) = post(&f, &j, &v, THREAD_A).await;
    assert_eq!(s, StatusCode::NOT_FOUND, "{r}");
    assert_eq!(r["error"], "nq_ticket_invalid");
    let disposition: String = c
        .query_row(
            "SELECT disposition FROM codex_native_queue_ticket WHERE action_id=?1",
            [v["actionId"].as_str().unwrap()],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(disposition, "registered");
    f.unchanged(n);
}

#[tokio::test]
async fn codex_native_queue_admission_red_expiry_store_error() {
    let f = Fixture::new(crate::session::ProcessForm::App);
    let (j, _) = approved(&f).await;
    let v = issue(&f, &j).await;
    let c = Connection::open(&f.path).unwrap();
    c.execute(
        "UPDATE codex_native_queue_ticket SET expires_at=0 WHERE action_id=?1",
        [v["actionId"].as_str().unwrap()],
    )
    .unwrap();
    c.execute_batch("CREATE TRIGGER fail_expiry BEFORE UPDATE ON codex_native_queue_ticket BEGIN SELECT RAISE(ABORT, 'injected'); END;").unwrap();
    let n = f.counts();
    let (s, r) = post(&f, &j, &v, THREAD_A).await;
    assert_eq!(s, StatusCode::SERVICE_UNAVAILABLE, "{r}");
    assert_eq!(r["reasonCode"], "nq_ticket_store_unavailable");
    f.unchanged(n);
}

async fn post_drift(change: impl FnOnce(&mut nq::NativeQueueHostFacts), reason: &str) {
    let f = Fixture::new(crate::session::ProcessForm::App);
    let (j, _) = approved(&f).await;
    let v = issue(&f, &j).await;
    let mut x = facts();
    change(&mut x);
    nq::install_test_host_facts(Some(x));
    let n = f.counts();
    let (s, r) = post(&f, &j, &v, THREAD_A).await;
    assert_eq!(s, StatusCode::CONFLICT, "{r}");
    assert_eq!(r["reasonCode"], reason);
    f.unchanged(n);
}
macro_rules! drift_test {
    ($name:ident, $change:expr, $reason:expr) => {
        #[tokio::test]
        async fn $name() {
            post_drift($change, $reason).await;
        }
    };
}
drift_test!(
    codex_native_queue_admission_red_post_busy,
    |f: &mut nq::NativeQueueHostFacts| f.thread_idle = Some(true),
    "nq_thread_busy"
);
drift_test!(
    codex_native_queue_admission_red_post_idle_unknown,
    |f: &mut nq::NativeQueueHostFacts| f.thread_idle = None,
    "nq_thread_idle_unproven"
);
drift_test!(
    codex_native_queue_admission_red_post_history,
    |f: &mut nq::NativeQueueHostFacts| f.formal_snapshot_complete = false,
    "nq_formal_history_unavailable"
);
drift_test!(
    codex_native_queue_admission_red_post_digest,
    |f: &mut nq::NativeQueueHostFacts| f.cli_sha256 = Some("0".repeat(64)),
    "nq_cli_digest_mismatch"
);

#[tokio::test]
async fn codex_native_queue_admission_red_conflicting_candidates() {
    let f = Fixture::new(crate::session::ProcessForm::App);
    let (j, id) = approved(&f).await;
    let c = Connection::open(&f.path).unwrap();
    let before: Option<i64> = c
        .query_row(
            "SELECT last_seen_at FROM remote_devices WHERE id=?1",
            [&id],
            |r| r.get(0),
        )
        .unwrap();
    let n = f.counts();
    std::env::set_var("TUVIS_CODEX_UIA_SEND", "1");
    std::env::set_var("TUVIS_CODEX_UIA_THREADS", THREAD_A);
    let mut errors = Vec::new();
    let mut requests = vec![
        (
            "POST",
            "/m/api/v1/pair/pin",
            Some(json!({"pin":"1234","name":"test"})),
        ),
        ("GET", "/m/api/v1/pair/status", None),
        ("GET", "/m/api/v1/sessions", None),
        (
            "GET",
            "/m/api/v1/session-send-info?session_id=01a17628-1111-7def-8123-000000000001",
            None,
        ),
    ];
    for route in [
        Some(nq::ROUTE),
        Some("desktop_uia"),
        Some("desktop_ipc"),
        None,
    ] {
        let mut body = json!({"sessionId":THREAD_A,"text":"synthetic","expectedHostId":"test-host-stable","agentType":"codex"});
        if let Some(route) = route {
            body["codexRoute"] = json!(route);
        }
        requests.push(("POST", "/m/api/v1/session-send", Some(body)));
    }
    let original = f.business_snapshot();
    for (method, uri, body) in requests {
        let label = format!("{method} {uri} {body:?}");
        let (s, v) = request(&f.app, method, uri, &j, body).await;
        if s != StatusCode::SERVICE_UNAVAILABLE
            || v["error"] != "nq_candidate_conflict"
            || v["reasonCode"] != "nq_candidate_conflict"
        {
            errors.push(format!("{label}: {s} {v}"));
        }
        if f.business_snapshot() != original {
            errors.push(format!("{label}: 业务表变化"));
        }
        let seen: Option<i64> = c
            .query_row(
                "SELECT last_seen_at FROM remote_devices WHERE id=?1",
                [&id],
                |r| r.get(0),
            )
            .unwrap();
        if seen != before {
            errors.push(format!("{label}: last_seen_at 变化"));
        }
        if nq::cli_exec_count() != 0 {
            errors.push(format!("{label}: CLI 被调用"));
        }
    }
    if f.counts() != n {
        errors.push("业务表行数变化".into());
    }
    assert!(errors.is_empty(), "{}", errors.join("\n"));
}

#[tokio::test]
async fn codex_native_queue_admission_red_codex_home_empty_early() {
    let f = Fixture::new(crate::session::ProcessForm::App);
    let (j, _) = approved(&f).await;
    std::env::set_var("CODEX_HOME", "");
    let n = f.counts();
    let (_, v) = info(&f, &j, THREAD_A).await;
    assert_eq!(v["injectable"], false, "{v}");
    assert_eq!(v["reasonCode"], "nq_codex_home_override_forbidden");
    assert_eq!(nq::host_probe_call_count(), 0);
    f.unchanged(n);
}

#[tokio::test]
async fn codex_native_queue_admission_red_cli_card_early() {
    let f = Fixture::new(crate::session::ProcessForm::Cli);
    let (j, _) = approved(&f).await;
    let n = f.counts();
    let (_, v) = info(&f, &j, THREAD_A).await;
    assert_eq!(v["injectable"], false, "{v}");
    assert_eq!(nq::host_probe_call_count(), 0);
    f.unchanged(n);
}

#[tokio::test]
async fn codex_native_queue_admission_red_expiry_is_idempotent() {
    let f = Fixture::new(crate::session::ProcessForm::App);
    let (j, _) = approved(&f).await;
    let v = issue(&f, &j).await;
    Connection::open(&f.path)
        .unwrap()
        .execute(
            "UPDATE codex_native_queue_ticket SET expires_at=0 WHERE action_id=?1",
            [v["actionId"].as_str().unwrap()],
        )
        .unwrap();
    let c = Connection::open(&f.path).unwrap();
    c.execute_batch("CREATE TABLE expiry_updates (n INTEGER); CREATE TRIGGER count_expiry AFTER UPDATE OF disposition ON codex_native_queue_ticket BEGIN INSERT INTO expiry_updates VALUES (1); END;").unwrap();
    for _ in 0..2 {
        let (s, r) = post(&f, &j, &v, THREAD_A).await;
        assert_eq!(s, StatusCode::OK, "{r}");
        assert_eq!(r["status"], "desktop_native_queue_not_sent");
        assert_eq!(r["reasonCode"], "nq_ticket_expired");
    }
    let updates: i64 = c
        .query_row("SELECT count(*) FROM expiry_updates", [], |r| r.get(0))
        .unwrap();
    assert_eq!(updates, 1);
    assert_eq!(nq::cli_exec_count(), 0);
}

#[tokio::test]
async fn codex_native_queue_admission_red_ipc_verified_reaches_hub() {
    let f = Fixture::new(crate::session::ProcessForm::App);
    let (j, _) = approved(&f).await;
    super::codex_ipc::install_test_native_queue_ipc_key(Some(
        crate::services::codex_desktop_ipc::types::ThreadKey {
            host_id: "local".into(),
            thread_id: THREAD_A.into(),
        },
    ));
    nq::install_test_ipc_admission(Some(nq::NativeQueueIpcAdmissionFacts {
        verified: true,
        stale: false,
        pending_empty: true,
        runtime_status: "idle".into(),
    }));
    let (s, v) = ipc_post(&f, &j, json!({})).await;
    let c = Connection::open(&f.path).unwrap();
    let nq_count: i64 = c
        .query_row("SELECT count(*) FROM codex_native_queue_actions", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(nq_count, 0);
    assert_eq!(nq::cli_exec_count(), 0);
    assert!(
        !(s == StatusCode::CONFLICT
            && (v["reasonCode"] == "codex_send_route_changed"
                || v["reasonCode"] == "codex_candidate_thread_mismatch")),
        "{s} {v}"
    );
    let audit: i64 = c
        .query_row(
            "SELECT count(*) FROM write_audit WHERE summary LIKE '%ipc-test%' AND session_id=?1",
            [THREAD_A],
            |r| r.get(0),
        )
        .unwrap();
    assert!(audit > 0, "hub 未留下发送审计: {s} {v}");
}

async fn attachment_rejected(marker: &str) {
    let f = Fixture::new(crate::session::ProcessForm::App);
    let (j, _) = approved(&f).await;
    let n = f.counts();
    let (s, v) = ipc_post(&f, &j, json!({"text":marker})).await;
    f.unchanged(n);
    assert_eq!(s, StatusCode::CONFLICT, "{v}");
    assert_eq!(v["reasonCode"], "codex_send_route_changed");
}
#[tokio::test]
async fn codex_native_queue_admission_red_image_marker() {
    attachment_rejected("<image path=\"x\">").await;
}
#[tokio::test]
async fn codex_native_queue_admission_red_file_marker() {
    attachment_rejected("<file path=\"x\">").await;
}

#[tokio::test]
async fn codex_native_queue_admission_red_wrong_thread_no_probe() {
    let f = Fixture::new(crate::session::ProcessForm::App);
    let (j, _) = approved(&f).await;
    let n = f.counts();
    let (s, v) = info(&f, &j, THREAD_B).await;
    f.unchanged(n);
    assert!(
        s == StatusCode::FORBIDDEN || v["injectable"] == false,
        "{s} {v}"
    );
    assert_eq!(nq::host_probe_call_count(), 0);
}
async fn invalid_root_file(file: &str) {
    let f = Fixture::new(crate::session::ProcessForm::App);
    let (j, _) = approved(&f).await;
    std::fs::write(f.env.root.path().join(file), "marker").unwrap();
    let n = f.counts();
    let (s, v) = info(&f, &j, THREAD_A).await;
    f.unchanged(n);
    assert!(
        s == StatusCode::FORBIDDEN || v["injectable"] == false,
        "{s} {v}"
    );
    assert_eq!(nq::host_probe_call_count(), 0);
}
#[tokio::test]
async fn codex_native_queue_admission_red_uia_owner_root() {
    invalid_root_file(".tuvis-windows-uia-candidate-owner").await;
}
#[tokio::test]
async fn codex_native_queue_admission_red_uia_approval_root() {
    invalid_root_file(".tuvis/codex-uia-approved-device").await;
}
#[tokio::test]
async fn codex_native_queue_admission_red_codex_home_custom() {
    let f = Fixture::new(crate::session::ProcessForm::App);
    let (j, _) = approved(&f).await;
    let custom = f.env.root.path().join("custom-codex");
    std::fs::create_dir(&custom).unwrap();
    std::env::set_var("CODEX_HOME", custom);
    let n = f.counts();
    let (s, v) = info(&f, &j, THREAD_A).await;
    f.unchanged(n);
    assert!(
        s == StatusCode::FORBIDDEN || v["injectable"] == false,
        "{s} {v}"
    );
    assert_eq!(nq::host_probe_call_count(), 0);
}

async fn action_barrier(state_name: &str) {
    let f = Fixture::new(crate::session::ProcessForm::App);
    let (j, id) = approved(&f).await;
    let ticket = issue(&f, &j).await;
    old_action(&f, "barrier", &id, 0);
    Connection::open(&f.path)
        .unwrap()
        .execute(
            "UPDATE codex_actions SET state=?1 WHERE action_id='barrier'",
            [state_name],
        )
        .unwrap();
    let n = f.counts();
    let (get_s, get_v) = info(&f, &j, THREAD_A).await;
    let (post_s, post_v) = post(&f, &j, &ticket, THREAD_A).await;
    f.unchanged(n);
    assert_eq!(get_s, StatusCode::OK, "{get_v}");
    assert_eq!(get_v["reasonCode"], "nq_action_unresolved", "{get_v}");
    assert_eq!(post_s, StatusCode::CONFLICT, "{post_v}");
    assert_eq!(post_v["reasonCode"], "nq_action_unresolved");
}
#[tokio::test]
async fn codex_native_queue_admission_red_queued_barrier() {
    action_barrier("queued").await;
}
#[tokio::test]
async fn codex_native_queue_admission_red_reserved_barrier() {
    action_barrier("reserved").await;
}

async fn ticket_version(column: &str) {
    let f = Fixture::new(crate::session::ProcessForm::App);
    let (j, _) = approved(&f).await;
    let ticket = issue(&f, &j).await;
    Connection::open(&f.path)
        .unwrap()
        .execute(
            &format!("UPDATE codex_native_queue_ticket SET {column}='different'"),
            [],
        )
        .unwrap();
    let n = f.counts();
    let (s, v) = post(&f, &j, &ticket, THREAD_A).await;
    f.unchanged(n);
    assert_eq!(s, StatusCode::CONFLICT, "{v}");
    assert_eq!(v["reasonCode"], "nq_package_cli_unverified");
}
#[tokio::test]
async fn codex_native_queue_admission_red_package_version_drift() {
    ticket_version("package_version").await;
}
#[tokio::test]
async fn codex_native_queue_admission_red_cli_version_drift() {
    ticket_version("cli_version").await;
}

async fn bad_ticket(which: &str) {
    let f = Fixture::new(crate::session::ProcessForm::App);
    let (j, _) = approved(&f).await;
    let mut ticket = issue(&f, &j).await;
    match which {
        "id" => ticket["actionId"] = json!(""),
        "ticket" => ticket["actionTicket"] = json!(""),
        "digest" => ticket["actionTicket"] = json!("0".repeat(64)),
        "host" => {
            Connection::open(&f.path)
                .unwrap()
                .execute("UPDATE codex_native_queue_ticket SET host_id='other'", [])
                .unwrap();
        }
        _ => unreachable!(),
    }
    let n = f.counts();
    let (s, v) = post(&f, &j, &ticket, THREAD_A).await;
    f.unchanged(n);
    assert_eq!(s, StatusCode::NOT_FOUND, "{v}");
    assert_eq!(v["error"], "nq_ticket_invalid");
}
#[tokio::test]
async fn codex_native_queue_admission_red_empty_action_id() {
    bad_ticket("id").await;
}
#[tokio::test]
async fn codex_native_queue_admission_red_empty_ticket() {
    bad_ticket("ticket").await;
}
#[tokio::test]
async fn codex_native_queue_admission_red_wrong_ticket_digest() {
    bad_ticket("digest").await;
}
#[tokio::test]
async fn codex_native_queue_admission_red_wrong_ticket_host() {
    bad_ticket("host").await;
}

#[tokio::test]
async fn codex_native_queue_admission_red_messages_instance_forbidden() {
    let f = Fixture::new(crate::session::ProcessForm::App);
    let (j, _) = approved(&f).await;
    let n = f.counts();
    let (s, v) = request(
        &f.app,
        "GET",
        &format!(
            "/m/api/v1/session-messages?agent_type=codex&session_id={THREAD_A}&instanceId=other&expected_host_id=test-host-stable"
        ),
        &j,
        None,
    )
    .await;
    f.unchanged(n);
    assert_eq!(s, StatusCode::FORBIDDEN, "{v}");
}

#[tokio::test]
async fn codex_native_queue_admission_red_database_outside_root() {
    let f = Fixture::new(crate::session::ProcessForm::App);
    let (j, id) = approved(&f).await;
    let other = tempfile::tempdir().unwrap();
    std::fs::create_dir(other.path().join(".tuvis")).unwrap();
    std::fs::write(other.path().join(nq::APPROVED_DEVICE_FILE), id).unwrap();
    std::env::set_var("TUVIS_HOME", other.path());
    let n = f.counts();
    let (s, v) = info(&f, &j, THREAD_A).await;
    f.unchanged(n);
    assert!(
        s == StatusCode::FORBIDDEN || v["injectable"] == false,
        "{s} {v}"
    );
}

#[tokio::test]
async fn codex_native_queue_admission_red_junction_root() {
    let f = Fixture::new(crate::session::ProcessForm::App);
    let (j, id) = approved(&f).await;
    let other = tempfile::tempdir().unwrap();
    let link = other.path().join(".tuvis");
    let cmd = std::env::var_os("COMSPEC").unwrap_or_else(|| r"C:\Windows\System32\cmd.exe".into());
    let result = std::process::Command::new(cmd)
        .arg("/c")
        .arg("mklink")
        .arg("/J")
        .arg(&link)
        .arg(f.env.root.path().join(".tuvis"))
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "mklink /J 失败: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    std::env::set_var("TUVIS_HOME", other.path());
    let n = f.counts();
    let (s, v) = info(&f, &j, THREAD_A).await;
    std::fs::remove_dir(&link).unwrap();
    assert!(!id.is_empty());
    f.unchanged(n);
    assert!(
        s == StatusCode::FORBIDDEN || v["injectable"] == false,
        "{s} {v}"
    );
}

async fn action_read(thread: &str, route: &str, query: &str, expected: StatusCode) {
    let f = Fixture::new(crate::session::ProcessForm::App);
    let (j, id) = approved(&f).await;
    old_action(&f, "read-action", &id, 0);
    Connection::open(&f.path)
        .unwrap()
        .execute(
            "UPDATE codex_actions SET thread_id=?1, route=?2 WHERE action_id='read-action'",
            rusqlite::params![thread, route],
        )
        .unwrap();
    let n = f.counts();
    let (s, v) = request(
        &f.app,
        "GET",
        &format!("/m/api/v1/codex/action?action_id=read-action{query}"),
        &j,
        None,
    )
    .await;
    f.unchanged(n);
    assert_eq!(s, expected, "{v}");
    if expected == StatusCode::NOT_FOUND {
        assert_eq!(v["error"], "no_action");
    }
}
#[tokio::test]
async fn codex_native_queue_admission_red_action_other_thread_hidden() {
    action_read(THREAD_B, "desktop_ipc", "", StatusCode::NOT_FOUND).await;
}
#[tokio::test]
async fn codex_native_queue_admission_red_action_nq_hidden() {
    action_read(THREAD_A, "desktop_native_queue", "", StatusCode::NOT_FOUND).await;
}
#[tokio::test]
async fn codex_native_queue_admission_red_action_uia_query_hidden() {
    action_read(
        THREAD_A,
        "desktop_ipc",
        &format!("&uia_thread_id={THREAD_A}"),
        StatusCode::NOT_FOUND,
    )
    .await;
}
#[tokio::test]
async fn codex_native_queue_admission_red_action_approved_ipc_visible() {
    action_read(THREAD_A, "desktop_ipc", "", StatusCode::OK).await;
}

#[tokio::test]
async fn codex_native_queue_admission_red_messages_cli_not_returned() {
    let f = Fixture::new(crate::session::ProcessForm::Cli);
    let (j, _) = approved(&f).await;
    let store = DeviceStore::Owned(Arc::new(Mutex::new(Connection::open(&f.path).unwrap())));
    let mut cli = session();
    cli.form = crate::session::ProcessForm::Cli;
    let mut st = state(&store, vec![cli]);
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let seen = calls.clone();
    Arc::get_mut(&mut st).unwrap().message_source = Box::new(move |_, _, _| {
        seen.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Err("CLI_SECRET".to_string())
    });
    let app = crate::remote::server::router(st);
    let n = f.counts();
    let (s, v) = request(
        &app,
        "GET",
        &format!("/m/api/v1/session-messages?agent_type=codex&session_id={THREAD_A}&expected_host_id=test-host-stable"),
        &j,
        None,
    )
    .await;
    f.unchanged(n);
    assert_eq!(
        calls.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "CLI 源被读取: {s} {v}"
    );
    assert!(!v.to_string().contains("CLI_SECRET"), "{s} {v}");
}

#[tokio::test]
async fn codex_native_queue_admission_red_post_non_codex_same_id() {
    let f = Fixture::new(crate::session::ProcessForm::App);
    let (jar, _) = approved(&f).await;
    let ticket = issue(&f, &jar).await;
    let store = DeviceStore::Owned(Arc::new(Mutex::new(Connection::open(&f.path).unwrap())));
    let mut other = session();
    other.agent_type = crate::session::AgentType::Claude;
    let app = crate::remote::server::router(state(&store, vec![other]));
    let n = f.counts();
    let body = json!({"sessionId":THREAD_A,"text":"synthetic","expectedHostId":"test-host-stable","agentType":"claude","actionId":ticket["actionId"],"actionTicket":ticket["actionTicket"],"codexRoute":nq::ROUTE});
    let (status, response) =
        request(&app, "POST", "/m/api/v1/session-send", &jar, Some(body)).await;
    f.unchanged(n);
    assert_eq!(status, StatusCode::FORBIDDEN, "{response}");
}

// 保持 store 指向合法根的原库，同时令当前隔离根的 .tuvis 为 junction。
fn invalid_pair_root() -> (tempfile::TempDir, tempfile::TempDir) {
    let root = tempfile::tempdir().unwrap();
    let target = tempfile::tempdir().unwrap();
    let cmd = std::env::var_os("COMSPEC").unwrap_or_else(|| r"C:\Windows\System32\cmd.exe".into());
    let result = std::process::Command::new(cmd)
        .arg("/c")
        .arg("mklink")
        .arg("/J")
        .arg(root.path().join(".tuvis"))
        .arg(target.path())
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "mklink /J 失败: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    (root, target)
}

#[tokio::test]
async fn codex_native_queue_admission_red_invalid_root_pair_status_no_touch() {
    let f = Fixture::new(crate::session::ProcessForm::App);
    let (jar, id) = pair(&f.app).await;
    let c = Connection::open(&f.path).unwrap();
    let earlier = chrono::Utc::now().timestamp_millis() - 10_000;
    c.execute(
        "UPDATE remote_devices SET last_seen_at=?1 WHERE id=?2",
        rusqlite::params![earlier, id],
    )
    .unwrap();
    let before: i64 = c
        .query_row(
            "SELECT last_seen_at FROM remote_devices WHERE id=?1",
            [&id],
            |r| r.get(0),
        )
        .unwrap();
    let (root, _target) = invalid_pair_root();
    std::env::set_var("TUVIS_HOME", root.path());
    let (status, body) = request(&f.app, "GET", "/m/api/v1/pair/status", &jar, None).await;
    let after: i64 = c
        .query_row(
            "SELECT last_seen_at FROM remote_devices WHERE id=?1",
            [&id],
            |r| r.get(0),
        )
        .unwrap();
    std::fs::remove_dir(root.path().join(".tuvis")).unwrap();
    assert_eq!(
        status,
        StatusCode::SERVICE_UNAVAILABLE,
        "非法根的状态请求应拒绝: {body}; last_seen_at={before} → {after}"
    );
    assert_eq!(after, before, "非法根的状态请求修改了设备时间");
}

#[tokio::test]
async fn codex_native_queue_admission_red_invalid_root_pair_pin_no_write() {
    let f = Fixture::new(crate::session::ProcessForm::App);
    let (root, _target) = invalid_pair_root();
    std::env::set_var("TUVIS_HOME", root.path());
    // 运行态按本用例语义绑定非法根；候选仍开启，由最前置门禁给出受控 503。
    install_test_runtime(root.path().to_path_buf(), root.path(), THREAD_A);
    let (status, body) = request(
        &f.app,
        "POST",
        "/m/api/v1/pair/pin",
        "",
        Some(json!({"pin":"1234","name":"test"})),
    )
    .await;
    let c = Connection::open(&f.path).unwrap();
    let count: i64 = c
        .query_row("SELECT count(*) FROM remote_devices", [], |r| r.get(0))
        .unwrap();
    std::fs::remove_dir(root.path().join(".tuvis")).unwrap();
    assert!(
        status == StatusCode::SERVICE_UNAVAILABLE || status == StatusCode::FORBIDDEN,
        "非法根的配对请求应受控拒绝: {status} {body}; device count={count}"
    );
    assert_eq!(count, 0, "非法根的配对请求写入了设备");
}

#[tokio::test]
async fn codex_native_queue_admission_red_wrong_store_pair_before_write() {
    let f = Fixture::new(crate::session::ProcessForm::App);
    let other = tempfile::tempdir().unwrap();
    std::fs::create_dir(other.path().join(".tuvis")).unwrap();
    std::env::set_var("TUVIS_HOME", other.path());
    // 错库用例同样把运行态绑到错误根：候选开启但绑库校验必然失败。
    install_test_runtime(other.path().to_path_buf(), other.path(), THREAD_A);
    let c = Connection::open(&f.path).unwrap();
    let before: i64 = c
        .query_row("SELECT count(*) FROM remote_devices", [], |r| r.get(0))
        .unwrap();
    let (s, v) = request(
        &f.app,
        "POST",
        "/m/api/v1/pair/pin",
        "",
        Some(json!({"pin":"1234","name":"test"})),
    )
    .await;
    let after: i64 = c
        .query_row("SELECT count(*) FROM remote_devices", [], |r| r.get(0))
        .unwrap();
    assert_eq!(after, before, "错库配对写入设备: {s} {v}");
    assert_eq!(s, StatusCode::SERVICE_UNAVAILABLE, "{v}");
}

#[tokio::test]
async fn codex_native_queue_admission_red_wrong_store_all_gate_routes() {
    let f = Fixture::new(crate::session::ProcessForm::App);
    let (jar, id) = approved(&f).await;
    let ticket = issue(&f, &jar).await;
    let other = tempfile::tempdir().unwrap();
    std::fs::create_dir(other.path().join(".tuvis")).unwrap();
    std::fs::write(other.path().join(nq::APPROVED_DEVICE_FILE), &id).unwrap();
    std::env::set_var("TUVIS_HOME", other.path());
    let c = Connection::open(&f.path).unwrap();
    c.execute(
        "UPDATE remote_devices SET last_seen_at=0 WHERE id=?1",
        [&id],
    )
    .unwrap();
    let before = f.business_snapshot();
    let mut errors = Vec::new();
    let body = json!({"sessionId":THREAD_A,"text":"synthetic","expectedHostId":"test-host-stable","agentType":"claude","actionId":ticket["actionId"],"actionTicket":ticket["actionTicket"],"codexRoute":nq::ROUTE});
    for (method, uri, body) in [
        ("GET", "/m/api/v1/pair/status", None),
        ("GET", "/m/api/v1/sessions", None),
        (
            "GET",
            "/m/api/v1/session-send-info?session_id=01a17628-1111-7def-8123-000000000001",
            None,
        ),
        ("POST", "/m/api/v1/session-send", Some(body)),
    ] {
        let (s, v) = request(&f.app, method, uri, &jar, body).await;
        let seen: i64 = c
            .query_row(
                "SELECT last_seen_at FROM remote_devices WHERE id=?1",
                [&id],
                |r| r.get(0),
            )
            .unwrap();
        if s != StatusCode::SERVICE_UNAVAILABLE || seen != 0 || f.business_snapshot() != before {
            errors.push(format!("{method} {uri}: {s} {v}, last_seen={seen}"));
        }
    }
    assert_eq!(nq::cli_exec_count(), 0);
    assert!(errors.is_empty(), "{}", errors.join("\n"));
}

async fn single_uia_setting(key: &str, value: &str, conflict: bool) {
    let f = Fixture::new(crate::session::ProcessForm::App);
    let (jar, _) = approved(&f).await;
    std::env::set_var(key, value);
    let before = f.counts();
    let (s, v) = info(&f, &jar, THREAD_A).await;
    if conflict {
        f.unchanged(before);
        assert_eq!(s, StatusCode::SERVICE_UNAVAILABLE, "{key}: {v}");
        assert_eq!(v["reasonCode"], "nq_candidate_conflict");
    } else {
        assert_eq!(s, StatusCode::OK, "{key}: {v}");
        assert_eq!(v["route"], nq::ROUTE, "{v}");
    }
}
macro_rules! single_uia_test {
    ($name:ident, $key:expr, $value:expr, $conflict:expr) => {
        #[tokio::test]
        async fn $name() {
            single_uia_setting($key, $value, $conflict).await;
        }
    };
}
single_uia_test!(
    codex_native_queue_admission_red_uia_threads_alone,
    "TUVIS_CODEX_UIA_THREADS",
    THREAD_A,
    true
);
single_uia_test!(
    codex_native_queue_admission_red_uia_a_only_alone,
    "TUVIS_CODEX_UIA_A_ONLY",
    "1",
    true
);
single_uia_test!(
    codex_native_queue_admission_red_uia_port_alone,
    "TUVIS_WINDOWS_UIA_CANDIDATE_PORT",
    "9432",
    true
);
single_uia_test!(
    codex_native_queue_admission_red_uia_send_zero_alone,
    "TUVIS_CODEX_UIA_SEND",
    "0",
    false
);
single_uia_test!(
    codex_native_queue_admission_red_uia_send_one_alone,
    "TUVIS_CODEX_UIA_SEND",
    "1",
    true
);

async fn expired_replay_drift(change: impl FnOnce(&mut nq::NativeQueueHostFacts)) {
    let f = Fixture::new(crate::session::ProcessForm::App);
    let (jar, _) = approved(&f).await;
    let ticket = issue(&f, &jar).await;
    Connection::open(&f.path)
        .unwrap()
        .execute(
            "UPDATE codex_native_queue_ticket SET expires_at=0 WHERE action_id=?1",
            [ticket["actionId"].as_str().unwrap()],
        )
        .unwrap();
    let (s, v) = post(&f, &jar, &ticket, THREAD_A).await;
    assert_eq!(s, StatusCode::OK, "封印: {v}");
    assert_eq!(v["reasonCode"], "nq_ticket_expired");
    let mut x = facts();
    change(&mut x);
    nq::install_test_host_facts(Some(x));
    let n = f.counts();
    let (s, v) = post(&f, &jar, &ticket, THREAD_A).await;
    f.unchanged(n);
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["status"], "desktop_native_queue_not_sent");
    assert_eq!(v["reasonCode"], "nq_ticket_expired");
}
macro_rules! replay_test {
    ($name:ident, $change:expr) => {
        #[tokio::test]
        async fn $name() {
            expired_replay_drift($change).await;
        }
    };
}
replay_test!(
    codex_native_queue_admission_red_expired_replay_busy,
    |f: &mut nq::NativeQueueHostFacts| f.thread_idle = Some(true)
);
replay_test!(
    codex_native_queue_admission_red_expired_replay_generation,
    |f: &mut nq::NativeQueueHostFacts| f.host_create_time = Some("43".into())
);
replay_test!(
    codex_native_queue_admission_red_expired_replay_ipc,
    |f: &mut nq::NativeQueueHostFacts| f.ipc_verified = true
);

#[tokio::test]
async fn codex_native_queue_admission_red_get_verified_ipc_uses_approved_key() {
    let f = Fixture::new(crate::session::ProcessForm::App);
    let (jar, _) = approved(&f).await;
    super::codex_ipc::install_test_native_queue_ipc_key(Some(
        crate::services::codex_desktop_ipc::types::ThreadKey {
            host_id: "local".into(),
            thread_id: THREAD_A.into(),
        },
    ));
    nq::install_test_ipc_admission(Some(nq::NativeQueueIpcAdmissionFacts {
        verified: true,
        stale: false,
        pending_empty: true,
        runtime_status: "idle".into(),
    }));
    let n = f.counts();
    let (s, v) = info(&f, &jar, THREAD_A).await;
    f.unchanged(n);
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["route"], "desktop_ipc", "{v}");
    assert!(v["actionTicket"].is_null(), "{v}");
}

#[tokio::test]
async fn codex_native_queue_admission_red_app_messages_reject_same_id_cli_rollout() {
    let f = Fixture::new(crate::session::ProcessForm::App);
    let (jar, _) = approved(&f).await;
    let home = tempfile::tempdir().unwrap();
    let dir = home.path().join(".codex/sessions/2026/12/06");
    std::fs::create_dir_all(&dir).unwrap();
    let lines = format!(
        "{}\n{}\n",
        json!({"timestamp":"2026-12-06T00:00:00Z","type":"session_meta","payload":{"id":THREAD_A,"cwd":"C:/cli"}}),
        json!({"timestamp":"2026-12-06T00:00:01Z","type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"CLI_SECRET_SAME_ID"}]}})
    );
    std::fs::write(
        dir.join(format!("rollout-2026-12-06-{THREAD_A}.jsonl")),
        lines,
    )
    .unwrap();
    let store = DeviceStore::Owned(Arc::new(Mutex::new(Connection::open(&f.path).unwrap())));
    let mut st = state(&store, vec![session()]);
    let path = home.path().to_string_lossy().into_owned();
    Arc::get_mut(&mut st).unwrap().home_source = Box::new(move || Some(path.clone()));
    let app = crate::remote::server::router(st);
    let n = f.counts();
    let (s, v) = request(
        &app,
        "GET",
        &format!("/m/api/v1/session-messages?agent_type=codex&session_id={THREAD_A}&expected_host_id=test-host-stable"),
        &jar,
        None,
    )
    .await;
    f.unchanged(n);
    assert!(
        !v.to_string().contains("CLI_SECRET_SAME_ID"),
        "越界 CLI 正文: {s} {v}"
    );
}

async fn app_source_case(source: &str, archived: i64, originator: &str, allowed: bool) {
    let f = Fixture::new(crate::session::ProcessForm::App);
    let (jar, _) = approved(&f).await;
    let home = tempfile::tempdir().unwrap();
    let root = home.path().join(".codex");
    let dir = root.join("sessions/2026/12/06");
    std::fs::create_dir_all(&dir).unwrap();
    let rollout = dir.join(format!("rollout-2026-12-06-{THREAD_A}.jsonl"));
    let records = [
        json!({"ordinal":0,"type":"session_meta","payload":{"id":THREAD_A,"cwd":"C:/test","originator":originator}}),
        json!({"ordinal":1,"type":"event_msg","payload":{"type":"item_completed","thread_id":THREAD_A,"turn_id":"turn-a","item":{"id":"u1","type":"userMessage"}}}),
        json!({"ordinal":2,"type":"event_msg","payload":{"type":"item_completed","thread_id":THREAD_A,"turn_id":"turn-a","item":{"id":"a1","type":"agentMessage"}}}),
    ];
    let data = records.iter().map(|v| format!("{v}\n")).collect::<String>();
    std::fs::write(&rollout, &data).unwrap();
    let db = Connection::open(root.join("state_5.sqlite")).unwrap();
    db.execute_batch("CREATE TABLE threads(id TEXT PRIMARY KEY, source TEXT, archived INTEGER, rollout_path TEXT NOT NULL)").unwrap();
    db.execute(
        "INSERT INTO threads VALUES(?1,?2,?3,?4)",
        rusqlite::params![THREAD_A, source, archived, rollout.to_str().unwrap()],
    )
    .unwrap();
    let history = Connection::open(root.join("thread_history_1.sqlite")).unwrap();
    history.execute_batch("CREATE TABLE thread_history_projection_state(thread_id TEXT PRIMARY KEY, next_rollout_byte_offset INTEGER, next_rollout_ordinal INTEGER); CREATE TABLE thread_items(thread_id TEXT, turn_id TEXT, item_id TEXT, rollout_ordinal INTEGER, updated_at_ordinal INTEGER, item_type TEXT, item_json TEXT, created_at_ms INTEGER)").unwrap();
    history
        .execute(
            "INSERT INTO thread_history_projection_state VALUES(?1,?2,3)",
            rusqlite::params![THREAD_A, data.len() as i64],
        )
        .unwrap();
    history
        .execute(
            "INSERT INTO thread_items VALUES(?1,'turn-a','u1',1,1,'userMessage',?2,0)",
            rusqlite::params![
                THREAD_A,
                r#"{"content":[{"type":"text","text":"HISTORY_USER_SENTINEL"}]}"#
            ],
        )
        .unwrap();
    history
        .execute(
            "INSERT INTO thread_items VALUES(?1,'turn-a','a1',2,2,'agentMessage',?2,0)",
            rusqlite::params![THREAD_A, r#"{"text":"HISTORY_ASSISTANT_SENTINEL"}"#],
        )
        .unwrap();
    let cli_dir = root.join("sessions/2026/12/05");
    std::fs::create_dir_all(&cli_dir).unwrap();
    std::fs::write(cli_dir.join(format!("rollout-2026-12-05-{THREAD_A}.jsonl")), format!("{}\n{}\n", json!({"type":"session_meta","payload":{"id":THREAD_A,"originator":"codex_cli_rs"}}), json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"CLI_ROLLOUT_SENTINEL"}]}}))).unwrap();
    // 正式历史读取权威源是运行态定位器：切到本用例的 .codex 才能真实
    // 检验来源白名单，且不会回退到同 ID 的 CLI rollout。
    if allowed {
        install_test_runtime_from_codex(home.path().to_path_buf(), root.clone(), THREAD_A);
    } else {
        install_refusing_test_runtime(home.path(), THREAD_A);
    }
    let store = DeviceStore::Owned(Arc::new(Mutex::new(Connection::open(&f.path).unwrap())));
    let mut st = state(&store, vec![session()]);
    let path = home.path().to_string_lossy().into_owned();
    Arc::get_mut(&mut st).unwrap().home_source = Box::new(move || Some(path.clone()));
    let app = crate::remote::server::router(st);
    let (status, body) = request(
        &app,
        "GET",
        &format!("/m/api/v1/session-messages?agent_type=codex&session_id={THREAD_A}&expected_host_id=test-host-stable"),
        &jar,
        None,
    )
    .await;
    let text = body.to_string();
    assert!(!text.contains("CLI_ROLLOUT_SENTINEL"), "{status} {body}");
    if originator == " Codex Desktop " {
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    }
    if allowed {
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(
            text.contains("HISTORY_USER_SENTINEL") && text.contains("HISTORY_ASSISTANT_SENTINEL"),
            "{body}"
        );
    } else {
        assert!(
            status == StatusCode::FORBIDDEN || status == StatusCode::NOT_FOUND,
            "{source}/{originator}/{archived}: {status} {body}"
        );
        assert!(
            !text.contains("HISTORY_USER_SENTINEL") && !text.contains("HISTORY_ASSISTANT_SENTINEL"),
            "{body}"
        );
    }
}
macro_rules! app_source_test {
    ($name:ident, $source:expr, $archived:expr, $originator:expr, $allowed:expr) => {
        #[tokio::test]
        async fn $name() {
            app_source_case($source, $archived, $originator, $allowed).await;
        }
    };
}
app_source_test!(
    codex_native_queue_admission_red_source_cli,
    "cli",
    0,
    "codex_cli_rs",
    false
);
app_source_test!(
    codex_native_queue_admission_red_source_exec,
    "exec",
    0,
    "codex_cli_rs",
    false
);
app_source_test!(
    codex_native_queue_admission_red_source_subagent,
    "{\"subagent\":{}}",
    0,
    "codex_cli_rs",
    false
);
app_source_test!(
    codex_native_queue_admission_red_source_empty,
    "",
    0,
    "codex_cli_rs",
    false
);
app_source_test!(
    codex_native_queue_admission_red_source_archived,
    "app",
    1,
    "Codex Desktop",
    false
);
app_source_test!(
    codex_native_queue_admission_red_source_vscode_cli,
    "vscode",
    0,
    "codex_cli_rs",
    false
);
app_source_test!(
    codex_native_queue_admission_red_source_vscode_extension,
    "vscode",
    0,
    "codex_vscode",
    false
);
app_source_test!(
    codex_native_queue_admission_red_source_app,
    "app",
    0,
    "Codex Desktop",
    true
);
app_source_test!(
    codex_native_queue_admission_red_source_app_originator_whitespace,
    "app",
    0,
    " Codex Desktop ",
    false
);

async fn ipc_pause_case(paused_thread: &str, expected: bool) {
    let f = Fixture::new(crate::session::ProcessForm::App);
    let (jar, id) = approved(&f).await;
    let key = crate::services::codex_desktop_ipc::types::ThreadKey {
        host_id: "local".into(),
        thread_id: THREAD_A.into(),
    };
    let paused = crate::services::codex_desktop_ipc::types::ThreadKey {
        host_id: "local".into(),
        thread_id: paused_thread.into(),
    };
    super::codex_ipc::install_test_native_queue_ipc_key(Some(key));
    nq::install_test_ipc_admission(Some(nq::NativeQueueIpcAdmissionFacts {
        verified: true,
        stale: false,
        pending_empty: true,
        runtime_status: "idle".into(),
    }));
    old_action(&f, "queued-action", &id, 0);
    Connection::open(&f.path).unwrap().execute("UPDATE codex_actions SET state='queued', route='desktop_ipc' WHERE action_id='queued-action'", []).unwrap();
    let store = DeviceStore::Owned(Arc::new(Mutex::new(Connection::open(&f.path).unwrap())));
    let st = state(&store, vec![session()]);
    st.codex_control
        .router
        .store()
        .set_queue_pause(&paused, "test", "test-token", None)
        .unwrap();
    let app = crate::remote::server::router(st);
    let (status, body) = request(
        &app,
        "GET",
        &format!("/m/api/v1/session-send-info?session_id={THREAD_A}"),
        &jar,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["route"], "desktop_ipc", "{body}");
    assert_eq!(body["queuePaused"] == true, expected, "{body}");
    assert!(body["actionTicket"].is_null(), "{body}");
}
#[tokio::test]
async fn codex_native_queue_admission_red_ipc_paused_approved_key() {
    ipc_pause_case(THREAD_A, true).await;
}
#[tokio::test]
async fn codex_native_queue_admission_red_ipc_paused_other_key() {
    ipc_pause_case(THREAD_B, false).await;
}

fn probe_snapshot(
    pid: u32,
    parent: Option<u32>,
    start_time: u64,
    is_desktop: bool,
) -> nq::host_probe_kernel::SnapshotProcess {
    nq::host_probe_kernel::SnapshotProcess {
        pid,
        parent,
        start_time,
        is_desktop,
        exe: None,
    }
}

#[test]
fn codex_native_queue_admission_red_host_parent_times_are_checked_per_edge() {
    use nq::host_probe_kernel::{main_host_pids, pick_main_host, HostPick};
    let snapshot = vec![
        probe_snapshot(10, None, 80, true),
        probe_snapshot(20, Some(10), 50, false),
        probe_snapshot(30, Some(20), 100, true),
    ];
    assert_eq!(main_host_pids(&snapshot), vec![10, 30]);
    assert!(matches!(pick_main_host(&snapshot), HostPick::Ambiguous(_)));
}

#[test]
fn codex_native_queue_admission_red_host_cycle_preserves_candidates() {
    use nq::host_probe_kernel::{main_host_pids, pick_main_host, HostPick};
    let snapshot = vec![
        probe_snapshot(10, Some(20), 10, true),
        probe_snapshot(20, Some(10), 10, true),
    ];
    assert_eq!(main_host_pids(&snapshot), vec![10, 20]);
    assert!(matches!(pick_main_host(&snapshot), HostPick::Ambiguous(_)));
}

#[test]
fn codex_native_queue_admission_red_host_self_parent_preserves_candidate() {
    use nq::host_probe_kernel::{main_host_pids, pick_main_host, HostPick};
    let snapshot = vec![
        probe_snapshot(10, Some(10), 10, true),
        probe_snapshot(20, None, 10, true),
    ];
    assert_eq!(main_host_pids(&snapshot), vec![10, 20]);
    assert!(matches!(pick_main_host(&snapshot), HostPick::Ambiguous(_)));
}

#[test]
fn codex_native_queue_admission_red_host_zero_intermediate_time_preserves_candidate() {
    use nq::host_probe_kernel::{main_host_pids, pick_main_host, HostPick};
    let snapshot = vec![
        probe_snapshot(10, None, 10, true),
        probe_snapshot(20, Some(10), 0, false),
        probe_snapshot(30, Some(20), 20, true),
    ];
    assert_eq!(main_host_pids(&snapshot), vec![10, 30]);
    assert!(matches!(pick_main_host(&snapshot), HostPick::Ambiguous(_)));
}

#[test]
fn codex_native_queue_admission_red_zero_snapshot_time_does_not_match() {
    assert!(!nq::host_probe_kernel::start_time_matches(1, 0));
}

#[test]
fn codex_native_queue_admission_red_zero_creation_time_does_not_match() {
    assert!(!nq::host_probe_kernel::start_time_matches(0, 1));
}

#[test]
fn codex_native_queue_admission_red_process_probe_self_identity() {
    use nq::host_probe_kernel::{snapshot_processes, start_time_matches, ProcessProbe};
    let pid = std::process::id();
    let snapshot = snapshot_processes();
    let current = snapshot
        .iter()
        .find(|p| p.pid == pid)
        .expect("current process in snapshot");
    let probe = ProcessProbe::open(pid).expect("open current process");
    assert!(probe.is_alive());
    assert!(probe.image_path().is_some());
    let created = probe
        .creation_ticks()
        .expect("current process creation time");
    assert_ne!(
        current.start_time, 0,
        "snapshot start time must be available"
    );
    assert!(start_time_matches(created, current.start_time));
}

#[test]
fn codex_native_queue_admission_red_process_probe_detects_child_exit() {
    use nq::host_probe_kernel::ProcessProbe;
    let mut child = std::process::Command::new("cmd.exe")
        .args(["/c", "exit", "0"])
        .spawn()
        .expect("spawn controlled child");
    let probe = ProcessProbe::open(child.id()).expect("open child before wait");
    child.wait().expect("wait for child");
    assert!(!probe.is_alive());
}

const NQ_CHILD_MODE: &str = "TUVIS_NQ_T1D2_PROBE_CHILD_MODE";
const NQ_CHILD_DIR: &str = "TUVIS_NQ_T1D2_PROBE_CHILD_DIR";
const NQ_CHILD_TEST: &str = "remote::codex_native_queue_admission_tests::codex_native_queue_admission_red_probe_child_helper";

#[test]
fn codex_native_queue_admission_red_probe_child_helper() {
    use std::io::Write;
    let Ok(mode) = std::env::var(NQ_CHILD_MODE) else {
        return;
    };
    if mode == "ok" {
        println!("probe stdout");
        eprintln!("probe stderr");
        std::io::stdout().flush().unwrap();
        std::io::stderr().flush().unwrap();
        std::process::exit(0);
    }
    let dir = PathBuf::from(std::env::var_os(NQ_CHILD_DIR).unwrap());
    std::fs::write(dir.join("pid"), std::process::id().to_string()).unwrap();
    while !dir.join("opened").exists() {
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    if mode == "overflow" {
        std::io::stdout().write_all(&vec![b'x'; 80 * 1024]).unwrap();
        std::io::stdout().flush().unwrap();
    }
    std::thread::sleep(std::time::Duration::from_secs(5));
    std::process::exit(0);
}

#[test]
fn codex_native_queue_admission_red_cli_probe_returns_both_streams() {
    std::env::set_var(NQ_CHILD_MODE, "ok");
    let result = nq::host_probe_kernel::run_cli_bounded_with_timeout(
        &std::env::current_exe().unwrap(),
        &["--exact", NQ_CHILD_TEST, "--nocapture", "--quiet"],
        2000,
    );
    std::env::remove_var(NQ_CHILD_MODE);
    let output = result.expect("successful probe");
    assert_eq!(output.exit_code, 0);
    assert_eq!(output.stdout, "\nrunning 1 test\nprobe stdout\n");
    assert_eq!(output.stderr, "probe stderr\n");
}

fn probe_abort_case(mode: &str, timeout_ms: u64, limit_ms: u64) {
    use std::time::{Duration, Instant};
    let dir = tempfile::tempdir().unwrap();
    let observer_dir = dir.path().to_path_buf();
    let (ready_tx, ready_rx) = std::sync::mpsc::channel();
    let (check_tx, check_rx) = std::sync::mpsc::channel();
    let observer = std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(6);
        let pid_path = observer_dir.join("pid");
        while !pid_path.exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(1));
        }
        let pid: u32 = std::fs::read_to_string(pid_path)
            .expect("child reported pid")
            .parse()
            .unwrap();
        let probe =
            nq::host_probe_kernel::ProcessProbe::open(pid).expect("open running probe child");
        ready_tx.send(()).unwrap();
        std::fs::write(observer_dir.join("opened"), b"ready").unwrap();
        check_rx.recv().unwrap();
        probe.is_alive()
    });
    std::env::set_var(NQ_CHILD_MODE, mode);
    std::env::set_var(NQ_CHILD_DIR, dir.path());
    let start = Instant::now();
    let result = nq::host_probe_kernel::run_cli_bounded_with_timeout(
        &std::env::current_exe().unwrap(),
        &["--exact", NQ_CHILD_TEST, "--nocapture", "--quiet"],
        timeout_ms,
    );
    let elapsed = start.elapsed();
    std::env::remove_var(NQ_CHILD_MODE);
    std::env::remove_var(NQ_CHILD_DIR);
    ready_rx
        .recv_timeout(Duration::from_secs(6))
        .expect("observer opened child");
    check_tx.send(()).unwrap();
    let alive = observer.join().unwrap();
    assert!(result.is_none(), "probe must fail on {mode}");
    assert!(
        elapsed < Duration::from_millis(limit_ms),
        "{mode} took {elapsed:?}, limit {limit_ms}ms"
    );
    assert!(!alive, "{mode} child must be terminated");
}

#[test]
fn codex_native_queue_admission_red_cli_probe_timeout_reaps_child_promptly() {
    probe_abort_case("sleep", 250, 450);
}

#[test]
fn codex_native_queue_admission_red_cli_probe_overflow_reaps_child_promptly() {
    probe_abort_case("overflow", 2000, 500);
}

#[test]
fn codex_native_queue_admission_red_pipe_error_aborts_and_kills() {
    use nq::host_probe_kernel::{run_bounded_streams, BoundedChild};
    use std::io::{self, Read};
    use std::os::windows::process::ExitStatusExt;
    use std::process::ExitStatus;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    struct FailedReader;
    impl Read for FailedReader {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(io::Error::other("pipe error"))
        }
    }

    struct ChildStub {
        killed: AtomicBool,
        waited: AtomicBool,
    }
    impl BoundedChild for ChildStub {
        fn kill(&mut self) -> io::Result<()> {
            self.killed.store(true, Ordering::SeqCst);
            Ok(())
        }
        fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
            Ok(self
                .killed
                .load(Ordering::SeqCst)
                .then(|| ExitStatus::from_raw(0)))
        }
        fn wait(&mut self) -> io::Result<ExitStatus> {
            self.waited.store(true, Ordering::SeqCst);
            Ok(ExitStatus::from_raw(0))
        }
    }

    let mut child = ChildStub {
        killed: AtomicBool::new(false),
        waited: AtomicBool::new(false),
    };
    let start = Instant::now();
    let result = run_bounded_streams(&mut child, FailedReader, io::empty(), 2000);
    let elapsed = start.elapsed();

    assert!(result.is_none(), "pipe error must abort the probe");
    assert!(child.killed.load(Ordering::SeqCst), "child must be killed");
    assert!(child.waited.load(Ordering::SeqCst), "child must be reaped");
    assert!(
        elapsed < Duration::from_millis(100),
        "pipe error took {elapsed:?}"
    );
}

#[tokio::test]
async fn codex_native_queue_admission_red_object_meta_source_rejected() {
    let f = Fixture::new(crate::session::ProcessForm::App);
    let (jar, _) = approved(&f).await;
    let home = tempfile::tempdir().unwrap();
    let root = home.path().join(".codex");
    let dir = root.join("sessions/2026/12/06");
    std::fs::create_dir_all(&dir).unwrap();
    let rollout = dir.join(format!("rollout-2026-12-06-{THREAD_A}.jsonl"));
    let records = [
        json!({"ordinal":0,"type":"session_meta","payload":{"id":THREAD_A,"cwd":"C:/test","originator":"Codex Desktop","source":{"subagent":{}}}}),
        json!({"ordinal":1,"type":"event_msg","payload":{"type":"item_completed","thread_id":THREAD_A,"turn_id":"turn-a","item":{"id":"u1","type":"userMessage"}}}),
        json!({"ordinal":2,"type":"event_msg","payload":{"type":"item_completed","thread_id":THREAD_A,"turn_id":"turn-a","item":{"id":"a1","type":"agentMessage"}}}),
    ];
    let data = records.iter().map(|v| format!("{v}\n")).collect::<String>();
    std::fs::write(&rollout, &data).unwrap();
    let db = Connection::open(root.join("state_5.sqlite")).unwrap();
    db.execute_batch("CREATE TABLE threads(id TEXT PRIMARY KEY, source TEXT, archived INTEGER, rollout_path TEXT NOT NULL)").unwrap();
    db.execute(
        "INSERT INTO threads VALUES(?1,?2,?3,?4)",
        rusqlite::params![THREAD_A, "app", 0, rollout.to_str().unwrap()],
    )
    .unwrap();
    let history = Connection::open(root.join("thread_history_1.sqlite")).unwrap();
    history.execute_batch("CREATE TABLE thread_history_projection_state(thread_id TEXT PRIMARY KEY, next_rollout_byte_offset INTEGER, next_rollout_ordinal INTEGER); CREATE TABLE thread_items(thread_id TEXT, turn_id TEXT, item_id TEXT, rollout_ordinal INTEGER, updated_at_ordinal INTEGER, item_type TEXT, item_json TEXT, created_at_ms INTEGER)").unwrap();
    history
        .execute(
            "INSERT INTO thread_history_projection_state VALUES(?1,?2,3)",
            rusqlite::params![THREAD_A, data.len() as i64],
        )
        .unwrap();
    history
        .execute(
            "INSERT INTO thread_items VALUES(?1,'turn-a','u1',1,1,'userMessage',?2,0)",
            rusqlite::params![
                THREAD_A,
                r#"{"content":[{"type":"text","text":"HISTORY_USER_SENTINEL"}]}"#
            ],
        )
        .unwrap();
    history
        .execute(
            "INSERT INTO thread_items VALUES(?1,'turn-a','a1',2,2,'agentMessage',?2,0)",
            rusqlite::params![THREAD_A, r#"{"text":"HISTORY_ASSISTANT_SENTINEL"}"#],
        )
        .unwrap();
    let cli_dir = root.join("sessions/2026/12/05");
    std::fs::create_dir_all(&cli_dir).unwrap();
    std::fs::write(cli_dir.join(format!("rollout-2026-12-05-{THREAD_A}.jsonl")), format!("{}\n{}\n", json!({"type":"session_meta","payload":{"id":THREAD_A,"originator":"codex_cli_rs"}}), json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"CLI_ROLLOUT_SENTINEL"}]}}))).unwrap();
    // session_meta 的 source 是对象 → 来源未证；把定位器切到本用例，
    // 让真实 NQ 读链给出受控 403，而不是默认夹具的 404。
    install_refusing_test_runtime(home.path(), THREAD_A);
    let store = DeviceStore::Owned(Arc::new(Mutex::new(Connection::open(&f.path).unwrap())));
    let mut st = state(&store, vec![session()]);
    let path = home.path().to_string_lossy().into_owned();
    Arc::get_mut(&mut st).unwrap().home_source = Box::new(move || Some(path.clone()));
    let app = crate::remote::server::router(st);
    let (status, body) = request(
        &app,
        "GET",
        &format!("/m/api/v1/session-messages?agent_type=codex&session_id={THREAD_A}&expected_host_id=test-host-stable"),
        &jar,
        None,
    )
    .await;
    let text = body.to_string();
    assert!(!text.contains("CLI_ROLLOUT_SENTINEL"), "{status} {body}");
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert!(
        !text.contains("HISTORY_USER_SENTINEL") && !text.contains("HISTORY_ASSISTANT_SENTINEL"),
        "{body}"
    );
}

app_source_test!(
    codex_native_queue_admission_red_vscode_desktop_formal_history,
    "vscode",
    0,
    "Codex Desktop",
    true
);

#[tokio::test]
async fn codex_native_queue_admission_red_wrong_store_unauthenticated_routes() {
    let f = Fixture::new(crate::session::ProcessForm::App);
    let (jar, id) = approved(&f).await;
    let (control, _) = request(&f.app, "GET", "/m/api/v1/pair/status", "", None).await;
    assert_eq!(control, StatusCode::FORBIDDEN);
    let other = tempfile::tempdir().unwrap();
    std::fs::create_dir(other.path().join(".tuvis")).unwrap();
    std::fs::write(other.path().join(nq::APPROVED_DEVICE_FILE), &id).unwrap();
    std::env::set_var("TUVIS_HOME", other.path());
    let c = Connection::open(&f.path).unwrap();
    let device_snapshot = || {
        let mut q = c
            .prepare("SELECT * FROM remote_devices ORDER BY rowid")
            .unwrap();
        let n = q.column_count();
        q.query_map([], |r| {
            (0..n)
                .map(|i| r.get::<_, rusqlite::types::Value>(i))
                .collect::<rusqlite::Result<Vec<_>>>()
        })
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap()
    };
    let before = device_snapshot();
    let business = f.business_snapshot();
    let mut errors = Vec::new();
    for (uri, cookie) in [
        ("/m/api/v1/pair/status", ""),
        ("/m/api/v1/nope", ""),
        ("/m/api/v1/sessions", jar.as_str()),
    ] {
        let (status, body) = request(&f.app, "GET", uri, cookie, None).await;
        if status != StatusCode::SERVICE_UNAVAILABLE
            || body["reasonCode"] != "nq_data_root_not_isolated"
        {
            errors.push(format!("{uri}: {status} {body}"));
        }
    }
    let after = device_snapshot();
    assert_eq!(before, after);
    assert_eq!(business, f.business_snapshot());
    assert!(errors.is_empty(), "{}", errors.join("\n"));
}

#[test]
fn codex_native_queue_admission_red_abort_does_not_block_on_wait() {
    use nq::host_probe_kernel::{run_bounded_streams, BoundedChild};
    use std::io::{self, Read};
    use std::os::windows::process::ExitStatusExt;
    use std::process::ExitStatus;
    use std::time::{Duration, Instant};
    struct FailedReader;
    impl Read for FailedReader {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(io::Error::other("pipe error"))
        }
    }
    struct ChildStub {
        killed: bool,
    }
    impl BoundedChild for ChildStub {
        fn kill(&mut self) -> io::Result<()> {
            self.killed = true;
            Ok(())
        }
        fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
            Ok(None)
        }
        fn wait(&mut self) -> io::Result<ExitStatus> {
            std::thread::sleep(Duration::from_secs(5));
            Ok(ExitStatus::from_raw(0))
        }
    }
    let mut child = ChildStub { killed: false };
    let start = Instant::now();
    let result = run_bounded_streams(&mut child, FailedReader, io::empty(), 200);
    let elapsed = start.elapsed();
    assert!(result.is_none());
    assert!(child.killed);
    assert!(
        elapsed < Duration::from_millis(400),
        "abort took {elapsed:?}"
    );
}

#[tokio::test]
async fn codex_native_queue_admission_red_get_ipc_approved_key_differs_from_rollout() {
    let f = Fixture::new(crate::session::ProcessForm::App);
    let (jar, id) = approved(&f).await;
    let home = tempfile::tempdir().unwrap();
    let root = home.path().join(".codex");
    std::fs::create_dir_all(&root).unwrap();
    let rollout = root.join(format!("rollout-2026-12-06-{THREAD_B}.jsonl"));
    std::fs::write(&rollout, "").unwrap();
    let db = Connection::open(root.join("state_5.sqlite")).unwrap();
    db.execute_batch("CREATE TABLE threads(id TEXT PRIMARY KEY, rollout_path TEXT NOT NULL)")
        .unwrap();
    db.execute(
        "INSERT INTO threads VALUES(?1,?2)",
        rusqlite::params![THREAD_A, rollout.to_str().unwrap()],
    )
    .unwrap();
    let key = crate::services::codex_desktop_ipc::types::ThreadKey {
        host_id: "local".into(),
        thread_id: THREAD_A.into(),
    };
    let other = crate::services::codex_desktop_ipc::types::ThreadKey {
        host_id: "local".into(),
        thread_id: THREAD_B.into(),
    };
    super::codex_ipc::install_test_native_queue_ipc_key(Some(key.clone()));
    nq::install_test_ipc_admission(Some(nq::NativeQueueIpcAdmissionFacts {
        verified: true,
        stale: false,
        pending_empty: true,
        runtime_status: "idle".into(),
    }));
    old_action(&f, "queued-action", &id, 0);
    Connection::open(&f.path).unwrap().execute("UPDATE codex_actions SET state='queued', route='desktop_ipc' WHERE action_id='queued-action'", []).unwrap();
    for (paused, expected) in [(&key, true), (&other, false)] {
        Connection::open(&f.path)
            .unwrap()
            .execute(
                "DELETE FROM codex_queue_pause WHERE thread_id=?1",
                [THREAD_A],
            )
            .unwrap();
        let store = DeviceStore::Owned(Arc::new(Mutex::new(Connection::open(&f.path).unwrap())));
        let mut st = state(&store, vec![session()]);
        let path = home.path().to_string_lossy().into_owned();
        let home_called = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let home_called_by_source = home_called.clone();
        Arc::get_mut(&mut st).unwrap().home_source = Box::new(move || {
            home_called_by_source.store(true, std::sync::atomic::Ordering::SeqCst);
            Some(path.clone())
        });
        // 候选态缺少 reader Expected 时拒绝，不能按替代 home 重选出 B。
        assert!(super::codex_ipc::resolve_session_thread(&st, &session()).is_none());
        assert!(!home_called.load(std::sync::atomic::Ordering::SeqCst));
        st.codex_control
            .router
            .store()
            .set_queue_pause(paused, "test", "test-token", None)
            .unwrap();
        let app = crate::remote::server::router(st);
        let (status, body) = request(
            &app,
            "GET",
            &format!("/m/api/v1/session-send-info?session_id={THREAD_A}"),
            &jar,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["route"], "desktop_ipc", "{body}");
        assert_eq!(body["queuePaused"] == true, expected, "{body}");
        assert!(body["actionTicket"].is_null(), "{body}");
    }
}

async fn unauthenticated_wrong_store_case(
    method: &str,
    uri: &str,
    body: Option<serde_json::Value>,
) {
    let f = Fixture::new(crate::session::ProcessForm::App);
    let (_, id) = approved(&f).await;
    let before = f.business_snapshot();
    let (control, control_body) = request(&f.app, method, uri, "", body.clone()).await;
    assert_eq!(before, f.business_snapshot(), "正确库请求发生写入");
    assert_eq!(control, StatusCode::FORBIDDEN, "{control_body}");
    let other = tempfile::tempdir().unwrap();
    std::fs::create_dir(other.path().join(".tuvis")).unwrap();
    std::fs::write(other.path().join(nq::APPROVED_DEVICE_FILE), &id).unwrap();
    std::env::set_var("TUVIS_HOME", other.path());
    let c = Connection::open(&f.path).unwrap();
    let snapshot = || {
        let mut q = c
            .prepare("SELECT * FROM remote_devices ORDER BY rowid")
            .unwrap();
        let n = q.column_count();
        q.query_map([], |r| {
            (0..n)
                .map(|i| r.get::<_, rusqlite::types::Value>(i))
                .collect::<rusqlite::Result<Vec<_>>>()
        })
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap()
    };
    let devices = snapshot();
    let business = f.business_snapshot();
    let (status, response) = request(&f.app, method, uri, "", body).await;
    assert_eq!(devices, snapshot(), "错库请求写入设备");
    assert_eq!(business, f.business_snapshot(), "错库请求写入业务数据");
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{response}");
    assert_eq!(
        response["reasonCode"], "nq_data_root_not_isolated",
        "{response}"
    );
}

#[tokio::test]
async fn codex_native_queue_admission_red_wrong_store_bare_prefix_without_cookie() {
    unauthenticated_wrong_store_case("GET", "/m/api/v1/", None).await;
}

#[tokio::test]
async fn codex_native_queue_admission_red_wrong_store_post_without_cookie() {
    unauthenticated_wrong_store_case(
        "POST",
        "/m/api/v1/session-send",
        Some(json!({"sessionId":THREAD_A,"text":"synthetic","codexRoute":nq::ROUTE})),
    )
    .await;
}

async fn unknown_originator_case(source: &str, archived: i64, originator: &str, allowed: bool) {
    let f = Fixture::new(crate::session::ProcessForm::App);
    let (jar, _) = approved(&f).await;
    let home = tempfile::tempdir().unwrap();
    let root = home.path().join(".codex");
    let dir = root.join("sessions/2026/12/06");
    std::fs::create_dir_all(&dir).unwrap();
    let rollout = dir.join(format!("rollout-2026-12-06-{THREAD_A}.jsonl"));
    let records = [
        json!({"ordinal":0,"type":"session_meta","payload":{"id":THREAD_A,"cwd":"C:/test","originator":originator}}),
        json!({"ordinal":1,"type":"event_msg","payload":{"type":"item_completed","thread_id":THREAD_A,"turn_id":"turn-a","item":{"id":"u1","type":"userMessage"}}}),
        json!({"ordinal":2,"type":"event_msg","payload":{"type":"item_completed","thread_id":THREAD_A,"turn_id":"turn-a","item":{"id":"a1","type":"agentMessage"}}}),
    ];
    let data = records.iter().map(|v| format!("{v}\n")).collect::<String>();
    std::fs::write(&rollout, &data).unwrap();
    let db = Connection::open(root.join("state_5.sqlite")).unwrap();
    db.execute_batch("CREATE TABLE threads(id TEXT PRIMARY KEY, source TEXT, archived INTEGER, rollout_path TEXT NOT NULL)").unwrap();
    db.execute(
        "INSERT INTO threads VALUES(?1,?2,?3,?4)",
        rusqlite::params![THREAD_A, source, archived, rollout.to_str().unwrap()],
    )
    .unwrap();
    let history = Connection::open(root.join("thread_history_1.sqlite")).unwrap();
    history.execute_batch("CREATE TABLE thread_history_projection_state(thread_id TEXT PRIMARY KEY, next_rollout_byte_offset INTEGER, next_rollout_ordinal INTEGER); CREATE TABLE thread_items(thread_id TEXT, turn_id TEXT, item_id TEXT, rollout_ordinal INTEGER, updated_at_ordinal INTEGER, item_type TEXT, item_json TEXT, created_at_ms INTEGER)").unwrap();
    history
        .execute(
            "INSERT INTO thread_history_projection_state VALUES(?1,?2,3)",
            rusqlite::params![THREAD_A, data.len() as i64],
        )
        .unwrap();
    history
        .execute(
            "INSERT INTO thread_items VALUES(?1,'turn-a','u1',1,1,'userMessage',?2,0)",
            rusqlite::params![
                THREAD_A,
                r#"{"content":[{"type":"text","text":"HISTORY_USER_SENTINEL"}]}"#
            ],
        )
        .unwrap();
    history
        .execute(
            "INSERT INTO thread_items VALUES(?1,'turn-a','a1',2,2,'agentMessage',?2,0)",
            rusqlite::params![THREAD_A, r#"{"text":"HISTORY_ASSISTANT_SENTINEL"}"#],
        )
        .unwrap();
    let cli_dir = root.join("sessions/2026/12/05");
    std::fs::create_dir_all(&cli_dir).unwrap();
    std::fs::write(cli_dir.join(format!("rollout-2026-12-05-{THREAD_A}.jsonl")), format!("{}\n{}\n", json!({"type":"session_meta","payload":{"id":THREAD_A,"originator":"codex_cli_rs"}}), json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"CLI_ROLLOUT_SENTINEL"}]}}))).unwrap();
    // 同上：按本用例来源白名单切换定位器，禁止 CLI 正文混入。
    if allowed {
        install_test_runtime_from_codex(home.path().to_path_buf(), root.clone(), THREAD_A);
    } else {
        install_refusing_test_runtime(home.path(), THREAD_A);
    }
    let store = DeviceStore::Owned(Arc::new(Mutex::new(Connection::open(&f.path).unwrap())));
    let mut st = state(&store, vec![session()]);
    let path = home.path().to_string_lossy().into_owned();
    Arc::get_mut(&mut st).unwrap().home_source = Box::new(move || Some(path.clone()));
    let app = crate::remote::server::router(st);
    let (status, body) = request(
        &app,
        "GET",
        &format!("/m/api/v1/session-messages?agent_type=codex&session_id={THREAD_A}&expected_host_id=test-host-stable"),
        &jar,
        None,
    )
    .await;
    let text = body.to_string();
    assert!(!text.contains("CLI_ROLLOUT_SENTINEL"), "{status} {body}");
    if !allowed {
        assert!(!text.contains(THREAD_A), "session id leaked: {body}");
        assert!(!text.contains(source), "source leaked: {body}");
        assert!(!text.contains(originator), "originator leaked: {body}");
    }
    if allowed {
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(
            text.contains("HISTORY_USER_SENTINEL") && text.contains("HISTORY_ASSISTANT_SENTINEL"),
            "{body}"
        );
    } else {
        assert!(
            status == StatusCode::FORBIDDEN,
            "{source}/{originator}/{archived}: {status} {body}"
        );
        assert!(
            !text.contains("HISTORY_USER_SENTINEL") && !text.contains("HISTORY_ASSISTANT_SENTINEL"),
            "{body}"
        );
    }
}

#[tokio::test]
async fn codex_native_queue_admission_red_vscode_work_desktop_formal_history() {
    unknown_originator_case("vscode", 0, "codex_work_desktop", true).await;
}

#[tokio::test]
async fn codex_native_queue_admission_red_vscode_unknown_originator_rejected() {
    unknown_originator_case("vscode", 0, "codex_other_unknown", false).await;
}

#[tokio::test]
async fn codex_native_queue_admission_red_unknown_originator_rejected_and_redacted() {
    unknown_originator_case("app", 0, "some_unknown_string", false).await;
}

#[tokio::test]
async fn codex_native_queue_admission_red_desktop_originator_allowed() {
    unknown_originator_case("app", 0, "Codex Desktop", true).await;
}

#[tokio::test]
async fn codex_native_queue_admission_red_rejected_messages_response_redacted() {
    unknown_originator_case("cli", 0, "codex_cli_rs", false).await;
}

// ============================================================
// T2 · 定位器绑定实际使用的正式记录（RED → GREEN）
//
// 所有用例都用夹具记录「实际打开的文件」：反例必须证明从未打开替代资料源
// 去拿写资格或正式正文；正例必须证明正文来自定位器绑定的 history 库。
// ============================================================

fn nq_meta_line(source: Option<&str>, originator: Option<&str>) -> serde_json::Value {
    let mut payload = json!({"id": THREAD_A, "cwd": "C:/test"});
    if let Some(source) = source {
        payload["source"] = json!(source);
    }
    if let Some(originator) = originator {
        payload["originator"] = json!(originator);
    }
    json!({"ordinal":0,"type":"session_meta","payload":payload})
}

fn nq_write_rollout(path: &std::path::Path, source: Option<&str>, originator: Option<&str>) {
    let lines = [
        nq_meta_line(source, originator),
        json!({"ordinal":1,"type":"event_msg","payload":{"type":"item_completed","thread_id":THREAD_A,"turn_id":"turn-a","item":{"id":"u1","type":"userMessage"}}}),
        json!({"ordinal":2,"type":"event_msg","payload":{"type":"item_completed","thread_id":THREAD_A,"turn_id":"turn-a","item":{"id":"a1","type":"agentMessage"}}}),
    ];
    std::fs::write(
        path,
        lines.iter().map(|v| format!("{v}\n")).collect::<String>(),
    )
    .unwrap();
}

fn nq_write_state(path: &std::path::Path, source: &str, archived: i64, rollout: &std::path::Path) {
    let db = Connection::open(path).unwrap();
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS threads(id TEXT PRIMARY KEY, source TEXT, archived INTEGER, rollout_path TEXT NOT NULL); DELETE FROM threads;",
    )
    .unwrap();
    db.execute(
        "INSERT INTO threads VALUES(?1,?2,?3,?4)",
        rusqlite::params![
            THREAD_A,
            source,
            archived,
            rollout.to_string_lossy().as_ref()
        ],
    )
    .unwrap();
}

fn nq_write_history(path: &std::path::Path, user: &str, assistant: &str) {
    let db = Connection::open(path).unwrap();
    db.execute_batch("CREATE TABLE thread_items(thread_id TEXT, turn_id TEXT, item_id TEXT, rollout_ordinal INTEGER, updated_at_ordinal INTEGER, item_type TEXT, item_json TEXT, created_at_ms INTEGER)").unwrap();
    db.execute(
        "INSERT INTO thread_items VALUES(?1,'turn-a','u1',1,1,'userMessage',?2,0)",
        rusqlite::params![
            THREAD_A,
            json!({"content":[{"type":"text","text":user}]}).to_string()
        ],
    )
    .unwrap();
    db.execute(
        "INSERT INTO thread_items VALUES(?1,'turn-a','a1',2,2,'agentMessage',?2,0)",
        rusqlite::params![THREAD_A, json!({"text":assistant}).to_string()],
    )
    .unwrap();
}

fn nq_name(path: &std::path::Path) -> &std::ffi::OsStr {
    path.file_name().unwrap_or_default()
}

struct NqLocatorCase {
    _lock: std::sync::MutexGuard<'static, ()>,
    _home: tempfile::TempDir,
    data_root: PathBuf,
    codex_home: PathBuf,
    rollout: PathBuf,
    history_db: PathBuf,
}
impl NqLocatorCase {
    fn new() -> Self {
        let lock = crate::remote::codex_native_queue::CANDIDATE_ENV_LOCK
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let home = tempfile::tempdir().unwrap();
        let data_root = home.path().join(".tuvis");
        std::fs::create_dir_all(&data_root).unwrap();
        let codex_home = home.path().join(".codex");
        let sessions = codex_home.join("sessions/2026/12/06");
        std::fs::create_dir_all(&sessions).unwrap();
        let rollout = sessions.join("rollout-bound.jsonl");
        nq_write_rollout(&rollout, Some("app"), Some("Codex Desktop"));
        let state_db = codex_home.join("state_5.sqlite");
        nq_write_state(&state_db, "app", 0, &rollout);
        let history_db = codex_home.join("thread_history_1.sqlite");
        nq_write_history(&history_db, "BOUND_USER", "BOUND_ASSISTANT");
        identity::reset_opened_files();
        Self {
            _lock: lock,
            _home: home,
            data_root,
            codex_home,
            rollout,
            history_db,
        }
    }
    /// 启动时不存在任何 history 库：`roots.history_db` 落到无版本回退名
    /// `thread_history.sqlite`，定位器必须把「未绑定」冻结下来。
    fn without_history() -> Self {
        let case = Self::new();
        std::fs::remove_file(&case.history_db).unwrap();
        identity::reset_opened_files();
        case
    }
    fn unbound_history_path(&self) -> PathBuf {
        self.codex_home.join("thread_history.sqlite")
    }
    fn resolve(&self) -> identity::NativeQueueAppThreadLocator {
        identity::NativeQueueAppThreadLocator::resolve_with_roots(
            self.data_root.clone(),
            self.codex_home.clone(),
            THREAD_A,
        )
        .unwrap()
    }
    fn assert_never_opened(&self, path: &std::path::Path) {
        let opened = identity::opened_files();
        assert!(
            !opened.iter().any(|p| nq_name(p) == nq_name(path)),
            "反例打开了替代资料源 {:?}: {opened:?}",
            path
        );
    }
}
impl Drop for NqLocatorCase {
    fn drop(&mut self) {
        identity::install_test_native_queue_runtime(None);
    }
}

#[test]
fn codex_native_queue_admission_red_locator_bound_official_case_a_positive() {
    let case = NqLocatorCase::new();
    let locator = case.resolve();
    let page = locator.read_formal_messages(20).unwrap();
    let text = serde_json::to_string(&page).unwrap();
    assert!(
        text.contains("BOUND_USER") && text.contains("BOUND_ASSISTANT"),
        "{text}"
    );
    let opened = identity::opened_files();
    assert!(
        opened
            .iter()
            .any(|p| nq_name(p) == std::ffi::OsStr::new("state_5.sqlite")),
        "{opened:?}"
    );
    assert!(
        opened
            .iter()
            .any(|p| nq_name(p) == std::ffi::OsStr::new("thread_history_1.sqlite")),
        "{opened:?}"
    );
    let canon_rollout = std::fs::canonicalize(&case.rollout).unwrap();
    assert!(opened.iter().any(|p| p == &canon_rollout), "{opened:?}");
}

#[test]
fn codex_native_queue_admission_red_locator_same_uuid_cli_originator_not_mislabeled_app() {
    let case = NqLocatorCase::new();
    // 索引行声称 App，但首行 originator 是 CLI：同一个批准 UUID 被误标 App。
    nq_write_rollout(&case.rollout, Some("app"), Some("codex_cli_rs"));
    // 另处放一份真实 App 资料，证明定位器不会改用替代源取得身份。
    let other = case.codex_home.join("alt-sessions-2026-12-05.jsonl");
    nq_write_rollout(&other, Some("app"), Some("Codex Desktop"));
    let result = identity::NativeQueueAppThreadLocator::resolve_with_roots(
        case.data_root.clone(),
        case.codex_home.clone(),
        THREAD_A,
    );
    assert!(result.is_err(), "CLI 首行不得被误标为 App 正式线程");
    case.assert_never_opened(&other);
}

#[test]
fn codex_native_queue_admission_red_locator_cli_and_extension_sources_rejected() {
    for (source, originator) in [
        ("cli", "codex_cli_rs"),
        ("exec", "codex_cli_rs"),
        ("vscode", "codex_vscode"),
        ("app", "codex_cli_rs"),
    ] {
        let case = NqLocatorCase::new();
        nq_write_state(
            &case.codex_home.join("state_5.sqlite"),
            source,
            0,
            &case.rollout,
        );
        nq_write_rollout(&case.rollout, Some(source), Some(originator));
        let result = identity::NativeQueueAppThreadLocator::resolve_with_roots(
            case.data_root.clone(),
            case.codex_home.clone(),
            THREAD_A,
        );
        assert!(
            result.is_err(),
            "{source}/{originator} 不得通过 App 正向来源证明"
        );
    }
}

#[test]
fn codex_native_queue_admission_red_locator_missing_originator_rejected() {
    let case = NqLocatorCase::new();
    nq_write_rollout(&case.rollout, Some("app"), None);
    let result = identity::NativeQueueAppThreadLocator::resolve_with_roots(
        case.data_root.clone(),
        case.codex_home.clone(),
        THREAD_A,
    );
    assert!(result.is_err(), "首行缺失 originator 不得取得正式线程身份");
}

#[test]
fn codex_native_queue_admission_red_locator_first_line_source_rewrite_rejected() {
    let case = NqLocatorCase::new();
    let locator = case.resolve();
    // 原地改写首行 source：文件路径与句柄身份不变，但来源已漂移。
    nq_write_rollout(&case.rollout, Some("cli"), Some("Codex Desktop"));
    assert!(
        locator.verify_unchanged().is_err(),
        "首行来源改写后不得通过写前/读前复核"
    );
    assert!(
        locator.read_formal_messages(20).is_err(),
        "首行来源改写后不得读到正式正文"
    );
}

#[test]
fn codex_native_queue_admission_red_locator_same_volume_reparse_point_rejected() {
    let case = NqLocatorCase::new();
    let outside = case.codex_home.join("alt-sessions");
    std::fs::create_dir_all(&outside).unwrap();
    let target = outside.join("rollout-alt.jsonl");
    nq_write_rollout(&target, Some("app"), Some("Codex Desktop"));
    // mklink 经 cmd 传参必须用反斜杠形式；路径段单独 join 规避 `/2026` 被当开关。
    let link = case
        .codex_home
        .join("sessions")
        .join("2026")
        .join("12")
        .join("06")
        .join("link");
    let cmd = std::env::var_os("COMSPEC").unwrap_or_else(|| r"C:\Windows\System32\cmd.exe".into());
    let output = std::process::Command::new(cmd)
        .arg("/c")
        .arg("mklink")
        .arg("/J")
        .arg(&link)
        .arg(&outside)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "mklink /J 失败: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    // 索引指针经同卷 junction 绕到另一棵仍位于批准根内的目录。
    nq_write_state(
        &case.codex_home.join("state_5.sqlite"),
        "app",
        0,
        &link.join("rollout-alt.jsonl"),
    );
    let result = identity::NativeQueueAppThreadLocator::resolve_with_roots(
        case.data_root.clone(),
        case.codex_home.clone(),
        THREAD_A,
    );
    std::fs::remove_dir(&link).unwrap();
    assert_eq!(
        result.err(),
        Some(identity::NqLocatorError::ReparseOrCrossRoot),
        "同卷重解析点必须在读首行前被拒"
    );
    let _ = target;
}

#[test]
fn codex_native_queue_admission_red_locator_index_pointer_change_rejected() {
    let case = NqLocatorCase::new();
    let locator = case.resolve();
    let alternate = case
        .codex_home
        .join("sessions/2026/12/06/rollout-alternate.jsonl");
    nq_write_rollout(&alternate, Some("app"), Some("Codex Desktop"));
    nq_write_state(
        &case.codex_home.join("state_5.sqlite"),
        "app",
        0,
        &alternate,
    );
    assert!(
        locator.verify_unchanged().is_err(),
        "索引 rollout_path 指针变化后不得通过复核"
    );
    assert!(locator.read_formal_messages(20).is_err());
    // 身份检查可以打开候选路径核对句柄，但正式正文绝不能来自它：
    // `read_formal_messages` 只能经绑定 history 库出内容，上面已证明其失败。
}

#[test]
fn codex_native_queue_admission_red_locator_newer_history_db_not_selected() {
    let case = NqLocatorCase::new();
    let locator = case.resolve();
    let newer = case.codex_home.join("thread_history_2.sqlite");
    nq_write_history(&newer, "NEWER_USER_SENTINEL", "NEWER_ASSISTANT_SENTINEL");
    let page = locator.read_formal_messages(20).unwrap();
    let text = serde_json::to_string(&page).unwrap();
    assert!(
        text.contains("BOUND_USER") && !text.contains("NEWER_USER_SENTINEL"),
        "较新版历史库不得取代定位器绑定的正式库: {text}"
    );
    case.assert_never_opened(&newer);
    let canon_history = std::fs::canonicalize(&case.history_db).unwrap();
    assert!(
        identity::opened_files().iter().any(|p| p == &canon_history),
        "必须实际打开绑定历史库: {:?}",
        identity::opened_files()
    );
}

#[test]
fn codex_native_queue_admission_green_busy_idle_uses_bound_databases_only() {
    let case = NqLocatorCase::new();
    let db = Connection::open(&case.history_db).unwrap();
    db.execute_batch(
        "CREATE TABLE thread_turns(thread_id TEXT, rollout_ordinal INTEGER, status TEXT)",
    )
    .unwrap();
    db.execute(
        "INSERT INTO thread_turns VALUES(?1,1,'completed')",
        [THREAD_A],
    )
    .unwrap();
    let newer = case.codex_home.join("thread_history_2.sqlite");
    let newer_db = Connection::open(&newer).unwrap();
    newer_db
        .execute_batch(
            "CREATE TABLE thread_turns(thread_id TEXT, rollout_ordinal INTEGER, status TEXT)",
        )
        .unwrap();
    newer_db
        .execute(
            "INSERT INTO thread_turns VALUES(?1,1,'inProgress')",
            [THREAD_A],
        )
        .unwrap();
    identity::reset_opened_files();
    let idle = crate::services::codex_formal_history::latest_turn_running_bound(
        &case.codex_home.join("state_5.sqlite"),
        Some(&case.history_db),
        THREAD_A,
    );
    assert_eq!(idle, Some(false), "忙闲只能来自绑定历史库");
    case.assert_never_opened(&newer);
}

#[tokio::test]
async fn codex_native_queue_admission_red_ticket_then_first_line_drift_post_zero_delivery() {
    use super::codex_native_queue_delivery as delivery;

    struct NoCli;
    impl nq::NativeQueueCliExecutor for NoCli {
        fn exec_queue(
            &self,
            _: &std::path::Path,
            _: &str,
            _: &str,
            _: u64,
        ) -> nq::NativeQueueCliOutcome {
            nq::record_cli_exec();
            nq::NativeQueueCliOutcome::SpawnNotStarted { code: -1 }
        }
    }
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            delivery::install_test_cli_executor(None);
            delivery::install_test_formal_rollout(None);
        }
    }

    let f = Fixture::new(crate::session::ProcessForm::App);
    let _reset = Reset;
    delivery::install_test_formal_rollout(None);
    delivery::install_test_cli_executor(Some(Arc::new(NoCli)));
    let (j, _) = approved(&f).await;
    let v = issue(&f, &j).await;
    let before = f.counts();
    // 领票后漂移：原地改写绑定 rollout 首行来源（同一文件、同一句柄身份）。
    let bound = f
        .env
        .root
        .path()
        .join(".codex/sessions/2026/12/06")
        .join(format!("rollout-2026-12-06-{THREAD_A}.jsonl"));
    nq_write_rollout(&bound, Some("cli"), Some("Codex Desktop"));
    let (status, body) = post(&f, &j, &v, THREAD_A).await;
    f.unchanged(before);
    assert_eq!(nq::cli_exec_count(), 0);
    assert!(
        status == StatusCode::FORBIDDEN || status == StatusCode::CONFLICT,
        "领票后漂移必须零签票零投递: {status} {body}"
    );
}

#[tokio::test]
async fn codex_native_queue_admission_red_delivered_then_pointer_drift_no_wrong_close() {
    use super::codex_native_queue_delivery as delivery;

    struct Scripted(Arc<std::sync::atomic::AtomicUsize>);
    impl nq::NativeQueueCliExecutor for Scripted {
        fn exec_queue(
            &self,
            _: &std::path::Path,
            thread: &str,
            text: &str,
            timeout: u64,
        ) -> nq::NativeQueueCliOutcome {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            assert_eq!(thread, THREAD_A);
            assert_eq!(text, "synthetic");
            assert_eq!(timeout, 10_000);
            nq::NativeQueueCliOutcome::Exited {
                code: 0,
                queue_id: Some("qmsg_drift".into()),
            }
        }
    }
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            delivery::install_test_cli_executor(None);
            delivery::install_test_formal_rollout(None);
        }
    }

    let f = Fixture::new(crate::session::ProcessForm::App);
    let _reset = Reset;
    install_bound_fixture_reader();
    // 不安装 test_formal_rollout 覆盖：水位与追加都必须从定位器绑定文件读。
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    delivery::install_test_formal_rollout(None);
    delivery::install_test_cli_executor(Some(Arc::new(Scripted(calls.clone()))));
    let (j, _) = approved(&f).await;
    let v = issue(&f, &j).await;
    let (status, body) = post(&f, &j, &v, THREAD_A).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);

    // 投递后漂移：把绑定文件改名到另一路径（保留原句柄身份），在原路径放一份
    // 新文件，并把索引指针改到改名后的路径，再往改名路径追加完整同回合。
    let bound = f
        .env
        .root
        .path()
        .join(".codex/sessions/2026/12/06")
        .join(format!("rollout-2026-12-06-{THREAD_A}.jsonl"));
    let moved = bound.with_file_name("rollout-moved.jsonl");
    let original = std::fs::read(&bound).unwrap();
    std::fs::rename(&bound, &moved).unwrap();
    std::fs::write(&bound, &original).unwrap();
    nq_write_state(
        &f.env.root.path().join(".codex/state_5.sqlite"),
        "app",
        0,
        &moved,
    );
    let mut appended = String::new();
    for line in [
        json!({"ordinal":3,"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"synthetic"}]}}),
        json!({"ordinal":4,"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"text","text":"late reply"}]}}),
        json!({"ordinal":5,"type":"event_msg","payload":{"type":"task_complete","thread_id":THREAD_A,"turn_id":"turn-a"}}),
    ] {
        appended.push_str(&format!("{line}\n"));
    }
    use std::io::Write;
    std::fs::OpenOptions::new()
        .append(true)
        .open(&moved)
        .unwrap()
        .write_all(appended.as_bytes())
        .unwrap();

    let (status, body) = request(
        &f.app,
        "GET",
        &format!(
            "/m/api/v1/codex/action?action_id={}&nq_thread_id={}&action_ticket={}",
            v["actionId"].as_str().unwrap(),
            THREAD_A,
            v["actionTicket"].as_str().unwrap()
        ),
        &j,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_ne!(
        body["phase"], "replied_completed",
        "漂移后的替代记录不得把原动作误结案: {body}"
    );
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
}

// ============================================================
// Task 2 / 复审 P1-2：定位器约束必须真正约束「被读取的对象」
//
// * `.codex` 根为联接（junction）时必须在 canonicalize **之前**核验原始组件；
// * history 库在启动时未绑定，后来按同一路径出现不得补用；
// * 绑定对象被删除/同名换对象后 `verify_unchanged` 必须失败；
// * 索引指针变化后不得打开替代 rollout（零句柄、零正文、零内容查询）。
// ============================================================

/// 回归守卫：原始 `.codex` 根本身是 junction 时，定位器必须 fail-closed。
///
/// 生产 `resolve()` 在 canonicalize 之前是否核验原始 `home/.codex` 组件，
/// 需实现方先暴露可注入 home 的测试缝（见报告）；本用例固定
/// `resolve_with_roots` 这一层的「原始根组件先核验」边界。
#[test]
fn codex_native_queue_admission_green_locator_codex_root_junction_rejected() {
    let _lock = crate::remote::codex_native_queue::CANDIDATE_ENV_LOCK
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let home = tempfile::tempdir().unwrap();
    let data_root = home.path().join(".tuvis");
    std::fs::create_dir_all(&data_root).unwrap();
    let real = home.path().join("codex-real");
    let sessions = real.join("sessions/2026/12/06");
    std::fs::create_dir_all(&sessions).unwrap();
    let rollout = sessions.join("rollout-bound.jsonl");
    nq_write_rollout(&rollout, Some("app"), Some("Codex Desktop"));
    nq_write_state(&real.join("state_5.sqlite"), "app", 0, &rollout);
    nq_write_history(
        &real.join("thread_history_1.sqlite"),
        "BOUND_USER",
        "BOUND_ASSISTANT",
    );
    let junction = home.path().join(".codex");
    let cmd = std::env::var_os("COMSPEC").unwrap_or_else(|| r"C:\Windows\System32\cmd.exe".into());
    let output = std::process::Command::new(cmd)
        .arg("/c")
        .arg("mklink")
        .arg("/J")
        .arg(&junction)
        .arg(&real)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "mklink /J 失败: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let result = identity::NativeQueueAppThreadLocator::resolve_with_roots(
        data_root,
        junction.clone(),
        THREAD_A,
    );
    let removed = std::fs::remove_dir(&junction);
    assert!(removed.is_ok(), "清理 junction 失败: {removed:?}");
    assert_eq!(
        result.err(),
        Some(identity::NqLocatorError::ReparseOrCrossRoot),
        "原始 .codex 根为 junction 时必须在 canonicalize 前拒绝"
    );
}

/// RED（P1-2）：启动时未绑定 history，后来按同一路径出现，不得被补用。
///
/// 现状：`verify_unchanged` 的 history 分支只在 `history_id.is_some()` 时执行，
/// 未绑定路径后来长出的库既不复核、也会被 `read_formal_messages` 直接打开读取。
#[test]
fn codex_native_queue_admission_red_locator_unbound_history_later_not_adopted() {
    let case = NqLocatorCase::without_history();
    let locator = case.resolve();
    assert!(
        locator.history_id.is_none(),
        "前置：启动时没有 history 库必须绑定为「未绑定」"
    );
    assert!(
        locator.verify_unchanged().is_ok(),
        "前置：未出现前复核应通过（绑定只描述启动时事实）"
    );

    let late = case.unbound_history_path();
    nq_write_history(&late, "LATE_USER_SENTINEL", "LATE_ASSISTANT_SENTINEL");
    assert!(
        locator.verify_unchanged().is_err(),
        "启动时未绑定的 history 后来按同路径出现，复核必须失败（不得补用）"
    );

    identity::reset_opened_files();
    assert!(
        locator.read_formal_messages(20).is_err(),
        "未绑定 history 后来出现不得被采用读取"
    );
    let canon_late = std::fs::canonicalize(&late).unwrap();
    let opened = identity::opened_files();
    assert!(
        !opened.iter().any(|path| path == &canon_late),
        "未绑定 history 被打开并查询了内容: {opened:?}"
    );
}

/// RED（P1-2）：绑定的 history 库被删除后，身份已不可证明，复核必须失败。
///
/// 现状：`verify_unchanged` 的 history 分支把 `history_db.exists() == false`
/// 当成「没有要核验的对象」直接跳过，仍然返回 `Ok`。
#[test]
fn codex_native_queue_admission_red_locator_bound_history_removed_rejected() {
    let case = NqLocatorCase::new();
    let locator = case.resolve();
    assert!(locator.history_id.is_some(), "前置：history 已绑定");
    std::fs::remove_file(&case.history_db).unwrap();
    assert!(
        locator.verify_unchanged().is_err(),
        "绑定 history 消失后无法证明仍是原对象，复核必须失败"
    );
    assert!(
        locator.read_formal_messages(20).is_err(),
        "绑定 history 消失后不得读到正文"
    );
}

/// 守卫：绑定 history 被删除后原地新建同名不同内容的库，复核必须失败。
#[test]
fn codex_native_queue_admission_green_locator_history_same_name_replacement_rejected() {
    let case = NqLocatorCase::new();
    let locator = case.resolve();
    std::fs::remove_file(&case.history_db).unwrap();
    nq_write_history(
        &case.history_db,
        "REPLACED_USER_SENTINEL",
        "REPLACED_ASSISTANT_SENTINEL",
    );
    assert!(
        locator.verify_unchanged().is_err(),
        "同名新对象不得冒充绑定 history"
    );
    assert!(locator.read_formal_messages(20).is_err());
}

/// 守卫：绑定 rollout 改名后原地新建同名新对象，复核必须失败。
#[test]
fn codex_native_queue_admission_green_locator_rollout_same_name_replacement_rejected() {
    let case = NqLocatorCase::new();
    let locator = case.resolve();
    let moved = case
        .codex_home
        .join("sessions/2026/12/06/rollout-moved.jsonl");
    std::fs::rename(&case.rollout, &moved).unwrap();
    nq_write_rollout(&case.rollout, Some("app"), Some("Codex Desktop"));
    assert!(
        locator.verify_unchanged().is_err(),
        "同名新 rollout 不得冒充绑定对象"
    );
}

/// 守卫：绑定 state 索引库被删除后原地新建同名副本，复核必须失败。
#[test]
fn codex_native_queue_admission_green_locator_state_same_name_replacement_rejected() {
    let case = NqLocatorCase::new();
    let locator = case.resolve();
    let state = case.codex_home.join("state_5.sqlite");
    let copy = case.codex_home.join("state_5.sqlite.bak");
    std::fs::copy(&state, &copy).unwrap();
    std::fs::remove_file(&state).unwrap();
    std::fs::rename(&copy, &state).unwrap();
    assert!(
        locator.verify_unchanged().is_err(),
        "同名新 state 索引库不得冒充绑定对象"
    );
}

/// RED（P1-2）：索引指针改到另一条仍可读的 rollout 后，复核与正式读都不得
/// 打开替代对象（打开前先比较索引指针；零句柄、零正文、零内容查询）。
///
/// 现状：`verify_unchanged` 先对索引里的新指针做 `ensure_no_reparse_in_chain`，
/// 该函数会打开替代文件取句柄身份，之后才比较路径并返回 `Drifted`。
#[test]
fn codex_native_queue_admission_red_locator_pointer_change_never_opens_replacement() {
    let case = NqLocatorCase::new();
    let locator = case.resolve();
    assert!(
        std::fs::read(&case.rollout).is_ok(),
        "前置：旧绑定 rollout 仍可读（不得因旧文件消失而误判）"
    );
    let alternate = case
        .codex_home
        .join("sessions/2026/12/06/rollout-alternate.jsonl");
    nq_write_rollout(&alternate, Some("app"), Some("Codex Desktop"));
    nq_write_state(
        &case.codex_home.join("state_5.sqlite"),
        "app",
        0,
        &alternate,
    );
    let canon_alternate = std::fs::canonicalize(&alternate).unwrap();

    identity::reset_opened_files();
    assert!(
        locator.verify_unchanged().is_err(),
        "索引指针变化后复核必须失败"
    );
    let opened = identity::opened_files();
    assert!(
        !opened.iter().any(|path| path == &canon_alternate),
        "替代 rollout 被打开（应在打开前比较索引指针）: {opened:?}"
    );

    identity::reset_opened_files();
    assert!(
        locator.read_formal_messages(20).is_err(),
        "索引指针变化后不得读到正式正文"
    );
    let opened = identity::opened_files();
    assert!(
        !opened.iter().any(|path| path == &canon_alternate),
        "读正式历史时打开了替代 rollout: {opened:?}"
    );
}

/// 正例守卫（Task 2 验收）：领票 → 合成投递 → 经正式 history 读回。
#[tokio::test]
async fn codex_native_queue_admission_green_positive_ticket_delivery_history_roundtrip() {
    use super::codex_native_queue_delivery as delivery;

    struct Scripted;
    impl nq::NativeQueueCliExecutor for Scripted {
        fn exec_queue(
            &self,
            _: &std::path::Path,
            thread: &str,
            text: &str,
            timeout: u64,
        ) -> nq::NativeQueueCliOutcome {
            nq::record_cli_exec();
            assert_eq!(thread, THREAD_A);
            assert_eq!(text, "synthetic");
            assert_eq!(timeout, 10_000);
            nq::NativeQueueCliOutcome::Exited {
                code: 0,
                queue_id: Some("qmsg_roundtrip".into()),
            }
        }
    }
    struct ResetDelivery;
    impl Drop for ResetDelivery {
        fn drop(&mut self) {
            delivery::install_test_cli_executor(None);
            delivery::install_test_formal_rollout(None);
        }
    }

    let f = Fixture::new(crate::session::ProcessForm::App);
    let _reset = ResetDelivery;
    delivery::install_test_formal_rollout(None);
    delivery::install_test_cli_executor(Some(Arc::new(Scripted)));
    // 先落正式 history 再重建运行态：启动时存在的 history 才会被绑定。
    let codex_home = f.env.root.path().join(".codex");
    nq_write_history(
        &codex_home.join("thread_history.sqlite"),
        "ROUNDTRIP_USER_SENTINEL",
        "ROUNDTRIP_ASSISTANT_SENTINEL",
    );
    install_test_runtime_from_codex(f.env.root.path().to_path_buf(), codex_home, THREAD_A);
    install_bound_fixture_reader();

    let (j, _) = approved(&f).await;
    let v = issue(&f, &j).await;
    let (status, body) = post(&f, &j, &v, THREAD_A).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], "desktop_native_queue_queued", "{body}");
    assert_eq!(nq::cli_exec_count(), 1);

    let (status, messages) = request(
        &f.app,
        "GET",
        &format!("/m/api/v1/session-messages?agent_type=codex&session_id={THREAD_A}&expected_host_id=test-host-stable"),
        &j,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{messages}");
    let text = messages.to_string();
    assert!(
        text.contains("ROUNDTRIP_USER_SENTINEL") && text.contains("ROUNDTRIP_ASSISTANT_SENTINEL"),
        "正式历史必须从绑定 history 库读回: {text}"
    );
    assert_eq!(nq::cli_exec_count(), 1, "读回正式历史不得再次调用 CLI");
}

// ============================================================
// R2（复审 P1-2）：校验与消费必须绑定同一对象（B1-b RED / 回归守卫）
//
// 三个确定性停点来自 B0 测试钩子：
// * `after_state_verified_hook`：state 索引核验后、history/rollout 打开前；
// * `after_history_pinned_hook`：history `_pin` 建立后、SQLite 打开前；
// * `after_rollout_verified_hook`：rollout 句柄身份核验后、读首行/快照前。
// 全部钩子单次 `take()`；用例用 [`NqHookReset`] 在 Drop 时清回 None，防串扰。
// ============================================================

/// 任一用例 panic/提前返回都把进程级测试钩子清回 None，避免污染后续用例。
struct NqHookReset;
impl Drop for NqHookReset {
    fn drop(&mut self) {
        identity::install_test_after_state_verified_hook(None);
        identity::install_test_after_history_pinned_hook(None);
        identity::install_test_after_rollout_verified_hook(None);
        crate::database::dao::codex_actions::install_test_before_ticket_inspect_tx_hook(None);
    }
}

fn nq_attempted_replace(
    path: &std::path::Path,
    moved: &std::path::Path,
) -> Vec<(&'static str, Result<(), String>)> {
    // 先 rename 再 remove：终态实现中两者都必须被无 `FILE_SHARE_DELETE` 句柄拒绝；
    // 缺陷实现里 rename 会先成功，remove 将得到 NotFound——两者都不满足断言。
    let renamed = std::fs::rename(path, moved).map_err(|error| error.to_string());
    let removed = std::fs::remove_file(path).map_err(|error| error.to_string());
    vec![("rename", renamed), ("remove", removed)]
}

/// R2-1：state 核验后同名替换 history 为含哨兵的新库。
///
/// 契约：`read_formal_messages` 必须 `Err`，替代 history 的正文/SQLite 查询计数
/// 必须为 0，任何返回都不得携带 `REPLACED_HISTORY_SENTINEL`。
///
/// 现状说明（B1-b 实测）：`read_formal_messages` 先调 `verify_unchanged`，其
/// history FileId 复核在 `after_state_verified` 停点之后执行，能先行捕获替换。
/// 故本用例当前即绿，作为「替代 history 零查询」的行为锁保留；B2 收口
/// `BoundSqliteConn` 后必须继续绿。
#[test]
fn codex_native_queue_admission_red_r2_1_state_verified_replaced_history_zero_query() {
    let case = NqLocatorCase::new();
    // 守卫在 `case` 之后声明（逆序析构）：清缝必须在 `CANDIDATE_ENV_LOCK`
    // 仍被 `case` 持有时完成，不得越锁清掉其他用例的全局测试缝。
    let _hooks = NqHookReset;
    let locator = case.resolve();
    identity::reset_content_queried_files();
    let history = case.history_db.clone();
    identity::install_test_after_state_verified_hook(Some(Box::new(move || {
        std::fs::remove_file(&history).unwrap();
        nq_write_history(
            &history,
            "REPLACED_HISTORY_SENTINEL",
            "REPLACED_HISTORY_SENTINEL_ASSISTANT",
        );
    })));

    let result = locator.read_formal_messages(20);
    let rendered = match &result {
        Ok(page) => serde_json::to_string(page).unwrap_or_default(),
        Err(error) => format!("{error:?}"),
    };
    assert!(
        result.is_err(),
        "state 核验后同名替换 history 必须拒绝读取: {rendered}"
    );
    assert!(
        !rendered.contains("REPLACED_HISTORY_SENTINEL"),
        "返回值不得携带替代正文: {rendered}"
    );
    assert_eq!(
        identity::content_queried_count(&case.history_db),
        0,
        "替代 history 不得被正文/SQLite 查询消费"
    );
}

/// R2-2：history `_pin` 建立后尝试 remove/rename，操作系统必须拒绝，
/// 且读取仍返回原绑定内容、不含替代正文。
#[test]
fn codex_native_queue_admission_red_r2_2_history_pinned_blocks_replace_and_reads_original() {
    let case = NqLocatorCase::new();
    let _hooks = NqHookReset;
    let locator = case.resolve();
    let moved = case
        .history_db
        .with_file_name("thread_history_1.moved.sqlite");
    #[allow(clippy::type_complexity)]
    let attempts: Arc<Mutex<Vec<(&'static str, Result<(), String>)>>> =
        Arc::new(Mutex::new(Vec::new()));
    let hook_attempts = Arc::clone(&attempts);
    let history = case.history_db.clone();
    identity::install_test_after_history_pinned_hook(Some(Box::new(move || {
        let mut results = nq_attempted_replace(&history, &moved);
        hook_attempts
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .append(&mut results);
    })));

    let result = locator.read_formal_messages(20);
    let recorded = attempts
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone();
    assert_eq!(
        recorded.len(),
        2,
        "钩子必须各执行一次 rename/remove: {recorded:?}"
    );
    for (operation, outcome) in &recorded {
        assert!(
            outcome.is_err(),
            "history `_pin` 存活期间 {operation} 必须被操作系统拒绝: {outcome:?}"
        );
    }
    let page = result.expect("替代被拒后必须仍可读回原绑定 history");
    let text = serde_json::to_string(&page).unwrap();
    assert!(
        text.contains("BOUND_USER") && text.contains("BOUND_ASSISTANT"),
        "必须读回原绑定内容: {text}"
    );
    assert!(
        !text.contains("REPLACED_HISTORY_SENTINEL"),
        "不得读到替代正文: {text}"
    );
}

/// R2-3：state 核验后同名替换 rollout 为带 `REPLACED_ROLLOUT_META` 的新文件。
///
/// `verify_unchanged` / `read_formal_messages` 必须 `Err`，替代 rollout 的
/// 首行/内容读取计数必须为 0（绝不先读替代首行再拒）。
///
/// 现状说明（B1-b 实测 / B2 收口）：`after_state_verified` 停点早于同一次
/// `verify_unchanged` 的 rollout FileId 复核，替换被身份检查先行捕获，故当前
/// 即绿；已验证句柄存活期间的替换拒绝由 `r2_4` 覆盖。
#[test]
fn codex_native_queue_admission_red_r2_3_state_verified_replaced_rollout_zero_content_read() {
    let case = NqLocatorCase::new();
    let _hooks = NqHookReset;
    let locator = case.resolve();
    identity::reset_content_queried_files();
    let rollout = case.rollout.clone();
    identity::install_test_after_state_verified_hook(Some(Box::new(move || {
        std::fs::remove_file(&rollout).unwrap();
        let mut meta = nq_meta_line(Some("app"), Some("Codex Desktop"));
        meta["payload"]["replacement"] = json!("REPLACED_ROLLOUT_META");
        std::fs::write(&rollout, format!("{meta}\n")).unwrap();
    })));

    assert!(
        locator.verify_unchanged().is_err(),
        "state 核验后同名替换 rollout 必须拒绝对位"
    );
    assert!(
        locator.read_formal_messages(20).is_err(),
        "替代 rollout 不得读到正式正文"
    );
    assert_eq!(
        identity::content_queried_count(&case.rollout),
        0,
        "替代 rollout 首行/内容读取计数必须为 0"
    );
}

/// R2-4：rollout 句柄身份核验后尝试替换——替换必须被操作系统拒绝，
/// 首行核验与正式读取完全消费已验证句柄（仍读回原绑定内容）。
#[test]
fn codex_native_queue_admission_red_r2_4_rollout_verified_handle_blocks_replace() {
    let case = NqLocatorCase::new();
    let _hooks = NqHookReset;
    let locator = case.resolve();
    let moved = case
        .codex_home
        .join("sessions/2026/12/06/rollout-moved.jsonl");
    #[allow(clippy::type_complexity)]
    let attempts: Arc<Mutex<Vec<(&'static str, Result<(), String>)>>> =
        Arc::new(Mutex::new(Vec::new()));
    let hook_attempts = Arc::clone(&attempts);
    let rollout = case.rollout.clone();
    identity::install_test_after_rollout_verified_hook(Some(Box::new(move || {
        let mut results = nq_attempted_replace(&rollout, &moved);
        hook_attempts
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .append(&mut results);
    })));

    let verified = locator.verify_unchanged();
    let recorded = attempts
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone();
    assert_eq!(
        recorded.len(),
        2,
        "钩子必须各执行一次 rename/remove: {recorded:?}"
    );
    for (operation, outcome) in &recorded {
        assert!(
            outcome.is_err(),
            "已验证 rollout 句柄存活期间 {operation} 必须被操作系统拒绝（不得按路径二次打开）: {outcome:?}"
        );
    }
    verified.expect("替换被拒后首行核验必须消费已验证句柄并通过");
    let page = locator
        .read_formal_messages(20)
        .expect("替换被拒后必须仍可读回正式正文");
    let text = serde_json::to_string(&page).unwrap();
    assert!(
        text.contains("BOUND_USER") && text.contains("BOUND_ASSISTANT"),
        "必须读回原绑定 history 内容: {text}"
    );
}

fn nq_write_history_turns(path: &std::path::Path, status: &str) {
    let db = Connection::open(path).unwrap();
    db.execute_batch(
        "CREATE TABLE thread_turns(thread_id TEXT, rollout_ordinal INTEGER, status TEXT)",
    )
    .unwrap();
    db.execute(
        "INSERT INTO thread_turns VALUES(?1,1,?2)",
        rusqlite::params![THREAD_A, status],
    )
    .unwrap();
}

/// R2-5：启动时未绑定 history（`history_id == None`）。
///
/// ① 替代库出现前：忙闲探测只查 state、对 history 传 `None`（history 打开计数 0）；
/// ② 同路径写入带 `thread_turns(status='completed')` 的替代库后：复核失败返回
///    `None`，且替代 history 打开/查询计数均为 0（绝不补用未绑定库）。
#[test]
fn codex_native_queue_admission_red_r2_5_unbound_history_probe_passes_none() {
    let case = NqLocatorCase::without_history();
    let _hooks = NqHookReset;
    let locator = case.resolve();
    assert!(
        locator.history_id.is_none(),
        "前置：启动时没有 history 必须绑定为「未绑定」"
    );
    identity::install_test_native_queue_runtime(Some(identity::NativeQueueRuntime {
        locator,
        test_only: true,
    }));
    let late = case.unbound_history_path();

    identity::reset_opened_files();
    identity::reset_content_queried_files();
    let before =
        crate::remote::codex_native_queue::host_probe_kernel::test_locator_thread_idle(THREAD_A);
    let opened = identity::opened_files();
    assert!(
        opened
            .iter()
            .any(|path| nq_name(path) == std::ffi::OsStr::new("state_5.sqlite")),
        "未绑定 history 时忙闲探测必须查 state: {opened:?}"
    );
    assert!(
        !opened.iter().any(|path| nq_name(path) == nq_name(&late)),
        "未绑定 history 不得被尝试打开（必须对 history 传 None）: {opened:?}"
    );
    assert_eq!(
        identity::content_queried_count(&late),
        0,
        "未绑定 history 零查询"
    );
    assert!(before.is_none(), "无回合记录时忙闲必须未知: {before:?}");

    nq_write_history_turns(&late, "completed");
    identity::reset_opened_files();
    identity::reset_content_queried_files();
    let after =
        crate::remote::codex_native_queue::host_probe_kernel::test_locator_thread_idle(THREAD_A);
    assert!(
        after.is_none(),
        "未绑定 history 后来出现，复核必须失败并返回未知: {after:?}"
    );
    assert!(
        !identity::opened_files()
            .iter()
            .any(|path| nq_name(path) == nq_name(&late)),
        "替代 history 不得被打开: {:?}",
        identity::opened_files()
    );
    assert_eq!(
        identity::content_queried_count(&late),
        0,
        "替代 history 不得被 SQLite 查询"
    );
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

/// R2-6：写前水位捕获期间同名替换 rollout。
///
/// 停点选 `after_state_verified`（state 索引核验后、history/rollout 打开前）：
/// 此时尚无钉句柄，替换可完整落盘；随后 `verify_and_bind` 的 rollout FileId
/// 复核必须捕获替代对象并走 `Drifted` 路径（已验证句柄窗口由 `r2_4` 覆盖）。
///
/// 必须返回 `None`（投递结论 `nq_formal_history_unavailable`），绝不把替代
/// rollout 冻结为水位：票保持 NULL、零业务行、零 CLI、替代内容零读取。
#[tokio::test]
async fn codex_native_queue_admission_red_r2_6_watermark_capture_rejects_replaced_rollout() {
    use crate::remote::codex_native_queue_delivery as delivery;

    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            delivery::install_test_formal_rollout(None);
            crate::remote::codex_ipc::install_test_native_queue_ipc_key(None);
        }
    }
    let f = Fixture::new(crate::session::ProcessForm::App);
    // 守卫在 `f` 之后声明（逆序析构）：清缝必须发生在 `Env` 仍持有
    // `CANDIDATE_ENV_LOCK` 期间，不得越锁清掉其他用例的测试缝。
    let _hooks = NqHookReset;
    let _reset = Reset;
    delivery::install_test_formal_rollout(None);
    crate::remote::codex_ipc::install_test_native_queue_ipc_key(None);
    let (_jar, device_id) = approved(&f).await;
    let rollout = f
        .env
        .root
        .path()
        .join(".codex/sessions/2026/12/06")
        .join(format!("rollout-2026-12-06-{THREAD_A}.jsonl"));
    assert!(rollout.exists(), "前置：夹具 rollout 必须存在");

    let action_id = "r2-6-watermark-action";
    let token = "r2-6-watermark-token";
    let digest = nq::ticket_digest(token);
    let now = chrono::Utc::now().timestamp_millis();
    let generation = nq::host_generation_of(&facts()).unwrap();
    f.store
        .with(|conn| {
            crate::database::dao::codex_actions::mint_native_queue_ticket_conn(
                conn,
                &crate::database::dao::codex_actions::NativeQueueTicketIdentity {
                    action_id,
                    digest: &digest,
                    device_id: &device_id,
                    thread_id: THREAD_A,
                    host_id: nq::HOST_ID,
                },
                &generation,
                nq::PINNED_PACKAGE_VERSION,
                nq::PINNED_CLI_VERSION,
                now + nq::NATIVE_QUEUE_TICKET_TTL_MS,
            )
        })
        .unwrap();

    identity::reset_content_queried_files();
    let replacement = rollout.clone();
    identity::install_test_after_state_verified_hook(Some(Box::new(move || {
        std::fs::remove_file(&replacement).unwrap();
        let mut meta = nq_meta_line(Some("app"), Some("Codex Desktop"));
        meta["payload"]["replacement"] = json!("REPLACED_ROLLOUT_META");
        std::fs::write(&replacement, format!("{meta}\n")).unwrap();
    })));

    let st = state(&f.store, vec![session()]);
    let outcome = delivery::deliver_native_queue(
        &st,
        &device_id,
        THREAD_A,
        &session(),
        action_id,
        Some(token),
        "synthetic",
        now,
    )
    .await;
    assert_eq!(
        outcome,
        delivery::NativeQueueDeliveryOutcome::Conflict(nq::NQ_FORMAL_HISTORY_UNAVAILABLE),
        "替代 rollout 不得被冻结为水位: {outcome:?}"
    );
    assert_eq!(nq::cli_exec_count(), 0, "水位捕获失败不得启动 CLI");
    assert_eq!(ticket_disposition(&f, action_id), None, "不得消费票据");
    let c = Connection::open(&f.path).unwrap();
    let frozen: i64 = c
        .query_row("SELECT count(*) FROM codex_native_queue_actions", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(frozen, 0, "不得冻结任何动作/水位");
    assert_eq!(
        identity::content_queried_count(&rollout),
        0,
        "替代 rollout 内容必须零读取"
    );
}

// ============================================================
// R4（复审 P1-4 + P2）：预检批准/时钟必须在同一 IMMEDIATE 事务内，
// 存储/封印失败统一 503（B1-b RED）
//
// B0 停点：`before_ticket_inspect_tx_hook` 在 `inspect_or_expire_native_queue_ticket_conn`
// 开启 `IMMEDIATE` 事务之前触发（handler 静态预检通过之后）。用例在此窗口
// 删除批准文件或推进注入时钟，证明事务内必须重新采样、重新认证。
// ============================================================

/// 记录 CLI 调用次数的脚本化 executor：任何被误触发的投递都会让计数 > 0。
struct NqCountingCli(Arc<std::sync::atomic::AtomicUsize>);
impl nq::NativeQueueCliExecutor for NqCountingCli {
    fn exec_queue(
        &self,
        _: &std::path::Path,
        _: &str,
        _: &str,
        _: u64,
    ) -> nq::NativeQueueCliOutcome {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        nq::record_cli_exec();
        nq::NativeQueueCliOutcome::Exited {
            code: 0,
            queue_id: Some("r4-unexpected-run".into()),
        }
    }
}

fn nq_install_counting_cli() -> Arc<std::sync::atomic::AtomicUsize> {
    let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    crate::remote::codex_native_queue_delivery::install_test_cli_executor(Some(Arc::new(
        NqCountingCli(Arc::clone(&count)),
    )));
    count
}

/// 用例结束清回投递测试缝（CLI executor / 显式 rollout / 冻结钩子），
/// 防止进程级静态槽污染后续用例。
struct NqDeliveryReset;
impl Drop for NqDeliveryReset {
    fn drop(&mut self) {
        crate::remote::codex_native_queue_delivery::reset_delivery_test_state();
    }
}

/// 生成可推进的注入时钟与对应 `now_source`。
fn nq_clock(
    initial: i64,
) -> (
    Arc<std::sync::atomic::AtomicI64>,
    Arc<dyn Fn() -> i64 + Send + Sync>,
) {
    let clock = Arc::new(std::sync::atomic::AtomicI64::new(initial));
    let reader = Arc::clone(&clock);
    (
        clock,
        Arc::new(move || reader.load(std::sync::atomic::Ordering::SeqCst)),
    )
}

fn nq_approval_path(f: &Fixture) -> PathBuf {
    f.env.root.path().join(nq::APPROVED_DEVICE_FILE)
}

fn nq_set_ticket_expiry(f: &Fixture, action_id: &str, expires_at: i64) {
    Connection::open(&f.path)
        .unwrap()
        .execute(
            "UPDATE codex_native_queue_ticket SET expires_at=?2 WHERE action_id=?1",
            rusqlite::params![action_id, expires_at],
        )
        .unwrap();
}

fn nq_ticket_action_token(v: &Value) -> (&str, &str) {
    (
        v["actionId"].as_str().unwrap(),
        v["actionTicket"].as_str().unwrap(),
    )
}

fn nq_zero_action_rows(f: &Fixture) {
    let c = Connection::open(&f.path).unwrap();
    for table in ["codex_actions", "codex_native_queue_actions", "write_audit"] {
        let count: i64 = c
            .query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 0, "{table} 必须零写");
    }
}

/// R4-1（RED）：POST 预检事务前删除批准文件并推进时钟越过过期。
///
/// 现状：`inspect_or_expire` 只消费 handler 事务外采样的旧时钟、且不在事务内
/// 复核本机批准 → 仍把过期票封印为 `expired` 并返回 `200 not_sent`。
/// 契约：必须 403、票 `disposition` 保持 NULL、业务/审计零写、CLI 0。
#[tokio::test]
async fn codex_native_queue_admission_red_r4_1_post_precheck_approval_revoked_no_seal() {
    let t0 = chrono::Utc::now().timestamp_millis();
    let (clock, now_source) = nq_clock(t0);
    let f = Fixture::with_now_source(crate::session::ProcessForm::App, Some(now_source));
    // 守卫必须在 `f` 之后声明：Rust 逆序析构，保证清缝发生在 `Env` 仍持有
    // `CANDIDATE_ENV_LOCK` 期间，不会越过锁把其他用例刚装好的事实/计数清掉。
    let _hooks = NqHookReset;
    let _delivery = NqDeliveryReset;
    let _cli = nq_install_counting_cli();
    let (jar, _) = approved(&f).await;
    let v = issue(&f, &jar).await;
    let (action_id, _) = nq_ticket_action_token(&v);
    nq_set_ticket_expiry(&f, action_id, t0 - 1);

    let approval = nq_approval_path(&f);
    let hook_clock = Arc::clone(&clock);
    crate::database::dao::codex_actions::install_test_before_ticket_inspect_tx_hook(Some(
        Box::new(move || {
            std::fs::remove_file(&approval).unwrap();
            hook_clock.store(t0 + 1_000, std::sync::atomic::Ordering::SeqCst);
        }),
    ));

    let n = f.counts();
    let (status, body) = post(&f, &jar, &v, THREAD_A).await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "事务前撤批准必须 403（不得凭事务外批准封印过期票）: {body}"
    );
    f.unchanged(n);
    assert_eq!(ticket_disposition(&f, action_id), None, "不得封印票据");
    nq_zero_action_rows(&f);
}

/// R4-2（RED）：GET `/codex/action` 事务前删除批准文件并推进时钟越过过期。
///
/// 现状：`gate` 事务外批准通过后，`inspect_or_expire` 仍封印过期票 → 200；
/// 契约：403、票 NULL、零业务写。
#[tokio::test]
async fn codex_native_queue_admission_red_r4_2_get_precheck_approval_revoked_no_seal() {
    let t0 = chrono::Utc::now().timestamp_millis();
    let (clock, now_source) = nq_clock(t0);
    let f = Fixture::with_now_source(crate::session::ProcessForm::App, Some(now_source));
    let _hooks = NqHookReset;
    let _delivery = NqDeliveryReset;
    let _cli = nq_install_counting_cli();
    let (jar, _) = approved(&f).await;
    let v = issue(&f, &jar).await;
    let (action_id, token) = nq_ticket_action_token(&v);
    nq_set_ticket_expiry(&f, action_id, t0 - 1);

    let approval = nq_approval_path(&f);
    let hook_clock = Arc::clone(&clock);
    crate::database::dao::codex_actions::install_test_before_ticket_inspect_tx_hook(Some(
        Box::new(move || {
            std::fs::remove_file(&approval).unwrap();
            hook_clock.store(t0 + 1_000, std::sync::atomic::Ordering::SeqCst);
        }),
    ));

    let n = f.counts();
    let (status, body) = request(
        &f.app,
        "GET",
        &format!(
            "/m/api/v1/codex/action?action_id={action_id}&nq_thread_id={THREAD_A}&action_ticket={token}"
        ),
        &jar,
        None,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "事务前撤批准必须 403（不得凭 gate 事务外批准封印）: {body}"
    );
    f.unchanged(n);
    assert_eq!(ticket_disposition(&f, action_id), None, "不得封印票据");
    nq_zero_action_rows(&f);
}

fn nq_install_seal_counter(f: &Fixture) {
    Connection::open(&f.path)
        .unwrap()
        .execute_batch(
            "CREATE TABLE IF NOT EXISTS r4_3_updates(n INTEGER);
             CREATE TRIGGER IF NOT EXISTS r4_3_count AFTER UPDATE OF disposition
             ON codex_native_queue_ticket BEGIN INSERT INTO r4_3_updates VALUES(1); END;",
        )
        .unwrap();
}

fn nq_seal_count(f: &Fixture) -> i64 {
    Connection::open(&f.path)
        .unwrap()
        .query_row("SELECT count(*) FROM r4_3_updates", [], |r| r.get(0))
        .unwrap()
}

/// R4-3（RED，GET 腿）：停点内推进注入时钟跨过 `expires_at`（批准/写权未撤）。
///
/// 现状：handler 事务外采样旧时钟 → 未过期 → 无动作行时返回 404；
/// 契约：事务内重采时钟并恰封印 1 行，返回 200 `not_sent`。
#[tokio::test]
async fn codex_native_queue_admission_red_r4_3_get_tx_clock_seals_one_row() {
    let t0 = chrono::Utc::now().timestamp_millis();
    let (clock, now_source) = nq_clock(t0);
    let f = Fixture::with_now_source(crate::session::ProcessForm::App, Some(now_source));
    let _hooks = NqHookReset;
    let _delivery = NqDeliveryReset;
    let _cli = nq_install_counting_cli();
    let (jar, _) = approved(&f).await;
    let v = issue(&f, &jar).await;
    let (action_id, token) = nq_ticket_action_token(&v);
    nq_set_ticket_expiry(&f, action_id, t0 + 1_000);
    nq_install_seal_counter(&f);

    let hook_clock = Arc::clone(&clock);
    crate::database::dao::codex_actions::install_test_before_ticket_inspect_tx_hook(Some(
        Box::new(move || {
            hook_clock.store(t0 + 5_000, std::sync::atomic::Ordering::SeqCst);
        }),
    ));

    let (status, body) = request(
        &f.app,
        "GET",
        &format!(
            "/m/api/v1/codex/action?action_id={action_id}&nq_thread_id={THREAD_A}&action_ticket={token}"
        ),
        &jar,
        None,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "事务内新时钟必须见效并返回 not_sent: {body}"
    );
    assert_eq!(body["status"], "desktop_native_queue_not_sent", "{body}");
    assert_eq!(body["reasonCode"], "nq_ticket_expired", "{body}");
    assert_eq!(
        ticket_disposition(&f, action_id).as_deref(),
        Some("expired"),
        "必须封印过期票"
    );
    assert_eq!(nq_seal_count(&f), 1, "事务内恰封印 1 行");
    assert_eq!(nq::cli_exec_count(), 0);
    nq_zero_action_rows(&f);
}

/// R4-3（POST 腿）：同一停点推进时钟，POST 预检/冻结必须采新时钟并恰封印 1 行。
///
/// 现状已由冻结入口的事务内 `now_source` 兜底（预计 GREEN，记录为行为锁）。
#[tokio::test]
async fn codex_native_queue_admission_red_r4_3_post_tx_clock_seals_one_row() {
    let t0 = chrono::Utc::now().timestamp_millis();
    let (clock, now_source) = nq_clock(t0);
    let f = Fixture::with_now_source(crate::session::ProcessForm::App, Some(now_source));
    let _hooks = NqHookReset;
    let _delivery = NqDeliveryReset;
    let _cli = nq_install_counting_cli();
    let (jar, _) = approved(&f).await;
    let v = issue(&f, &jar).await;
    let (action_id, _) = nq_ticket_action_token(&v);
    nq_set_ticket_expiry(&f, action_id, t0 + 1_000);
    nq_install_seal_counter(&f);

    let hook_clock = Arc::clone(&clock);
    crate::database::dao::codex_actions::install_test_before_ticket_inspect_tx_hook(Some(
        Box::new(move || {
            hook_clock.store(t0 + 5_000, std::sync::atomic::Ordering::SeqCst);
        }),
    ));

    let (status, body) = post(&f, &jar, &v, THREAD_A).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], "desktop_native_queue_not_sent", "{body}");
    assert_eq!(body["reasonCode"], "nq_ticket_expired", "{body}");
    assert_eq!(
        ticket_disposition(&f, action_id).as_deref(),
        Some("expired"),
        "必须封印过期票"
    );
    assert_eq!(nq_seal_count(&f), 1, "恰封印 1 行（不得重复写）");
    assert_eq!(nq::cli_exec_count(), 0);
    nq_zero_action_rows(&f);
}

/// R4-4：已封印票仅撤写权（设备仍认证/批准）时，GET / POST 预检 /
/// DAO `inspect_or_expire` 均按归属读回 200 `not_sent`（零写）；
/// 换错设备或撤批准则 403/404。
///
/// 现状预计 GREEN（DAO 的 `Some("expired")` 分支先于写权检查）；本用例把
/// 三入口语义锁在同一条断言链上，B3 重写守卫后不得退化。
#[tokio::test]
async fn codex_native_queue_admission_red_r4_4_sealed_ticket_write_revoked_reads_back() {
    let f = Fixture::new(crate::session::ProcessForm::App);
    let _hooks = NqHookReset;
    let _delivery = NqDeliveryReset;
    let _cli = nq_install_counting_cli();
    let (jar, device_id) = approved(&f).await;
    let v = issue(&f, &jar).await;
    let (action_id, token) = nq_ticket_action_token(&v);
    nq_set_ticket_expiry(&f, action_id, 0);

    // 先由有权请求封印，再只撤写权（设备/批准保持）。
    let (status, body) = request(
        &f.app,
        "GET",
        &format!(
            "/m/api/v1/codex/action?action_id={action_id}&nq_thread_id={THREAD_A}&action_ticket={token}"
        ),
        &jar,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "封印请求: {body}");
    assert_eq!(
        ticket_disposition(&f, action_id).as_deref(),
        Some("expired")
    );
    Connection::open(&f.path)
        .unwrap()
        .execute(
            "INSERT INTO codex_write_revoke(action_id, revoked_at, reason) VALUES(?1, 1, 'r4-4')",
            [action_id],
        )
        .unwrap();
    // 任何二次 UPDATE disposition 都会失败：证明读回零写。
    Connection::open(&f.path)
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER r4_4_block_seal BEFORE UPDATE OF disposition
             ON codex_native_queue_ticket BEGIN SELECT RAISE(FAIL, 'r4-4 blocked'); END;",
        )
        .unwrap();

    let n = f.counts();
    let (status, body) = request(
        &f.app,
        "GET",
        &format!(
            "/m/api/v1/codex/action?action_id={action_id}&nq_thread_id={THREAD_A}&action_ticket={token}"
        ),
        &jar,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "GET 读回: {body}");
    assert_eq!(body["reasonCode"], "nq_ticket_expired", "{body}");
    let (status, body) = post(&f, &jar, &v, THREAD_A).await;
    assert_eq!(status, StatusCode::OK, "POST 预检读回: {body}");
    assert_eq!(body["reasonCode"], "nq_ticket_expired", "{body}");

    // DAO 直接入口同义。
    let digest = nq::ticket_digest(token);
    let conn = Connection::open(&f.path).unwrap();
    // 机械签名适配（B3）：approved/now_source 由调用方在同一事务内提供。
    let inspected =
        crate::database::dao::codex_actions::inspect_or_expire_native_queue_ticket_conn(
            &conn,
            &crate::database::dao::codex_actions::NativeQueueTicketIdentity {
                action_id,
                digest: &digest,
                device_id: &device_id,
                thread_id: THREAD_A,
                host_id: nq::HOST_ID,
            },
            &|conn| crate::remote::codex_native_queue::is_device_approved_conn(conn, &device_id),
            &|| chrono::Utc::now().timestamp_millis(),
        )
        .unwrap();
    assert_eq!(
        inspected,
        crate::database::dao::codex_actions::NativeQueueTicketInspection::AlreadyExpired,
        "DAO 必须按归属读回已封印票"
    );
    f.unchanged(n);
    assert_eq!(
        ticket_disposition(&f, action_id).as_deref(),
        Some("expired")
    );

    // 换错设备：未获本机批准的新设备 → 403/404。
    let (other_jar, _) = pair(&f.app).await;
    let (status, body) = request(
        &f.app,
        "GET",
        &format!(
            "/m/api/v1/codex/action?action_id={action_id}&nq_thread_id={THREAD_A}&action_ticket={token}"
        ),
        &other_jar,
        None,
    )
    .await;
    assert!(
        status == StatusCode::FORBIDDEN || status == StatusCode::NOT_FOUND,
        "错设备必须拒访: {status} {body}"
    );
    let (status, body) = post(&f, &other_jar, &v, THREAD_A).await;
    assert!(
        status == StatusCode::FORBIDDEN || status == StatusCode::NOT_FOUND,
        "错设备 POST 必须拒访: {status} {body}"
    );

    // 撤本机批准（设备仍认证）→ 403/404。
    std::fs::remove_file(nq_approval_path(&f)).unwrap();
    let (status, body) = request(
        &f.app,
        "GET",
        &format!(
            "/m/api/v1/codex/action?action_id={action_id}&nq_thread_id={THREAD_A}&action_ticket={token}"
        ),
        &jar,
        None,
    )
    .await;
    assert!(
        status == StatusCode::FORBIDDEN || status == StatusCode::NOT_FOUND,
        "撤批准后 GET 必须拒访: {status} {body}"
    );
    let (status, body) = post(&f, &jar, &v, THREAD_A).await;
    assert!(
        status == StatusCode::FORBIDDEN || status == StatusCode::NOT_FOUND,
        "撤批准后 POST 必须拒访: {status} {body}"
    );
    f.unchanged(n);
    assert_eq!(nq::cli_exec_count(), 0);
}

fn nq_block_ticket_seal(f: &Fixture) {
    Connection::open(&f.path)
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER r4_6_block_seal BEFORE UPDATE OF disposition
             ON codex_native_queue_ticket BEGIN SELECT RAISE(FAIL, 'r4-6 blocked'); END;",
        )
        .unwrap();
}

/// R4-6（P2，RED，GET 腿）：封印存储失败必须 503 `nq_ticket_store_unavailable`。
///
/// 现状：GET 把所有 DAO `Err(_)` 映射为 500 `internal`。
#[tokio::test]
async fn codex_native_queue_admission_red_r4_6_get_seal_store_failure_503() {
    let f = Fixture::new(crate::session::ProcessForm::App);
    let _hooks = NqHookReset;
    let _delivery = NqDeliveryReset;
    let _cli = nq_install_counting_cli();
    let (jar, _) = approved(&f).await;
    let v = issue(&f, &jar).await;
    let (action_id, token) = nq_ticket_action_token(&v);
    nq_set_ticket_expiry(&f, action_id, 0);
    nq_block_ticket_seal(&f);

    let (status, body) = request(
        &f.app,
        "GET",
        &format!(
            "/m/api/v1/codex/action?action_id={action_id}&nq_thread_id={THREAD_A}&action_ticket={token}"
        ),
        &jar,
        None,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::SERVICE_UNAVAILABLE,
        "GET 封印失败必须 503（不得 500 internal 或 200 not_sent）: {body}"
    );
    assert_eq!(body["error"], "nq_ticket_store_unavailable", "{body}");
    assert_eq!(body["reasonCode"], "nq_ticket_store_unavailable", "{body}");
    assert_eq!(ticket_disposition(&f, action_id), None, "失败事务必须回滚");
    assert_eq!(nq::cli_exec_count(), 0);
    nq_zero_action_rows(&f);
}

/// R4-6（P2，POST 腿）：POST 预检封印失败统一 503。
///
/// 现状已覆盖（`codex_native_queue_admission_red_expiry_store_error`）；本用例
/// 按 R4-6 契约复核 GET/POST 错误体一致（预计 GREEN，行为锁）。
#[tokio::test]
async fn codex_native_queue_admission_red_r4_6_post_seal_store_failure_503() {
    let f = Fixture::new(crate::session::ProcessForm::App);
    let _hooks = NqHookReset;
    let _delivery = NqDeliveryReset;
    let _cli = nq_install_counting_cli();
    let (jar, _) = approved(&f).await;
    let v = issue(&f, &jar).await;
    let (action_id, _) = nq_ticket_action_token(&v);
    nq_set_ticket_expiry(&f, action_id, 0);
    nq_block_ticket_seal(&f);

    let (status, body) = post(&f, &jar, &v, THREAD_A).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_eq!(body["error"], "nq_ticket_store_unavailable", "{body}");
    assert_eq!(body["reasonCode"], "nq_ticket_store_unavailable", "{body}");
    assert_eq!(ticket_disposition(&f, action_id), None, "失败事务必须回滚");
    assert_eq!(nq::cli_exec_count(), 0);
    nq_zero_action_rows(&f);
}

/// P0-1 真子进程证据用的**静止 WAL** 临时夹具（主库头 2/2 + 零长 WAL + SHM 在场
/// + journal 缺席）。资料全部来自隔离临时根，不触真实 `~/.codex`。
///
/// 返回仅保留 `roots`/`state`/`history`/`rollout` 的必要描述；临时目录由调用方
/// 通过 `TempDir` 持有（本函数返回 `TempDir` 与 `Roots` 的元组）。
pub(crate) fn ordinary_static_wal_fixture() -> StaticWalProbe {
    ordinary_static_wal_fixture_inner()
}

pub(crate) struct StaticWalProbe {
    /// 持有临时目录（drop 即删）。
    _temp: tempfile::TempDir,
    /// 保持两库连接存活：SQLite 才能在连接期间稳定保留零长 `-wal` 与 `-shm`。
    _state: Connection,
    _history: Connection,
    /// 本次夹具的认可根（`data_root` + `codex_home`）。
    pub roots: crate::remote::codex_native_queue_reader::protocol::Roots,
    /// 第二张卡（B）的线程 ID（同一 .codex 根下的另一条正式线程）。
    pub thread_b: String,
}

fn ordinary_static_wal_fixture_inner() -> StaticWalProbe {
    use crate::remote::codex_native_queue_reader::protocol::Roots;
    use rusqlite::Connection;

    let temp = tempfile::tempdir().expect("临时目录");
    let codex_home = temp.path().join(".codex");
    let dir = codex_home.join("sessions/2026/12/10");
    std::fs::create_dir_all(&dir).expect("会话目录");
    let state_db = codex_home.join("state_5.sqlite");
    let history_db = codex_home.join("thread_history_1.sqlite");
    let rollout = dir.join(format!("rollout-2026-12-10-{THREAD_A}.jsonl"));

    // rollout：正式首行 + 一条用户消息（正文读取的非空证据）。
    let records = [
        serde_json::json!({"ordinal":0,"type":"session_meta","payload":{"id":THREAD_A,"cwd":"C:/synthetic","originator":"Codex Desktop"}}),
        serde_json::json!({"ordinal":1,"type":"event_msg","payload":{"type":"item_completed","thread_id":THREAD_A,"turn_id":"turn-a","item":{"id":"u1","type":"userMessage","content":[{"type":"text","text":"ORDINARY_SCOPE_SENTINEL"}]}}}),
        serde_json::json!({"ordinal":2,"type":"event_msg","payload":{"type":"item_completed","thread_id":THREAD_A,"turn_id":"turn-a","item":{"id":"a1","type":"agentMessage","text":"ORDINARY_SCOPE_REPLY"}}}),
    ];
    let body: String = records
        .iter()
        .map(|v| {
            format!(
                "{v}
"
            )
        })
        .collect();
    std::fs::write(&rollout, body).expect("写 rollout");

    // state：threads 索引。
    let state = Connection::open(&state_db).expect("state 库");
    state
        .execute_batch(
            "CREATE TABLE IF NOT EXISTS threads(id TEXT PRIMARY KEY, source TEXT, archived INTEGER, rollout_path TEXT NOT NULL);",
        )
        .expect("state schema");
    state
        .execute(
            "INSERT OR REPLACE INTO threads VALUES(?1,'app',0,?2)",
            rusqlite::params![THREAD_A, rollout.to_string_lossy()],
        )
        .expect("state 行");
    drop(state);

    // history：正式回合与条目（读者按行窗读取）。
    let history = Connection::open(&history_db).expect("history 库");
    history
        .execute_batch(
            "CREATE TABLE IF NOT EXISTS thread_turns(thread_id TEXT, turn_id TEXT, rollout_ordinal INTEGER, status TEXT);             CREATE TABLE IF NOT EXISTS thread_items(thread_id TEXT, turn_id TEXT, item_id TEXT, rollout_ordinal INTEGER, created_at_ms INTEGER, item_json TEXT, item_type TEXT);",
        )
        .expect("history schema");
    history
        .execute(
            "INSERT INTO thread_turns VALUES(?1,'turn-a',1,'completed')",
            [THREAD_A],
        )
        .expect("turn");
    history
        .execute(
            "INSERT INTO thread_items VALUES(?1,'turn-a','u1',1,0,?2,'userMessage')",
            rusqlite::params![
                THREAD_A,
                serde_json::json!({"content":[{"type":"text","text":"ORDINARY_SCOPE_SENTINEL"}]})
                    .to_string()
            ],
        )
        .expect("item u1");
    history
        .execute(
            "INSERT INTO thread_items VALUES(?1,'turn-a','a1',2,0,?2,'agentMessage')",
            rusqlite::params![
                THREAD_A,
                serde_json::json!({"text":"ORDINARY_SCOPE_REPLY"}).to_string()
            ],
        )
        .expect("item a1");
    drop(history);

    // ---- 第二张卡（B）：同一 .codex 根下的另一条正式线程，各自独立哨兵。----
    // 用途（P0-1）：证明两张卡各自读回**本卡**哨兵，不走全局槽串线。
    let thread_b = "01a17628-1111-7def-8123-000000000002";
    let rollout_b = dir.join(format!("rollout-2026-12-10-{thread_b}.jsonl"));
    let records_b = [
        serde_json::json!({"ordinal":0,"type":"session_meta","payload":{"id":thread_b,"cwd":"C:/synthetic","originator":"Codex Desktop"}}),
        serde_json::json!({"ordinal":1,"type":"event_msg","payload":{"type":"item_completed","thread_id":thread_b,"turn_id":"turn-b","item":{"id":"u2","type":"userMessage","content":[{"type":"text","text":"ORDINARY_SCOPE_SENTINEL_B"}]}}}),
    ];
    let body_b: String = records_b
        .iter()
        .map(|v| {
            format!(
                "{v}
"
            )
        })
        .collect();
    std::fs::write(&rollout_b, body_b).expect("写 rollout B");
    let state_b = Connection::open(&state_db).expect("state 库 B");
    state_b
        .execute(
            "INSERT OR REPLACE INTO threads VALUES(?1,'app',0,?2)",
            rusqlite::params![thread_b, rollout_b.to_string_lossy()],
        )
        .expect("state 行 B");
    drop(state_b);
    let history_b = Connection::open(&history_db).expect("history 库 B");
    history_b
        .execute(
            "INSERT INTO thread_turns VALUES(?1,'turn-b',1,'completed')",
            [thread_b],
        )
        .expect("turn B");
    history_b
        .execute(
            "INSERT INTO thread_items VALUES(?1,'turn-b','u2',1,0,?2,'userMessage')",
            rusqlite::params![
                thread_b,
                serde_json::json!({"content":[{"type":"text","text":"ORDINARY_SCOPE_SENTINEL_B"}]})
                    .to_string()
            ],
        )
        .expect("item u2");
    drop(history_b);

    // 静止 WAL 形态：两库在**活连接**下 checkpoint 到主库、`-wal` 截零、`-shm`
    // 由 SQLite 写出。连接必须保持存活（drop 会删伴随文件）。
    let state_holder = Connection::open(&state_db).expect("重开 state");
    let history_holder = Connection::open(&history_db).expect("重开 history");
    for conn in [&state_holder, &history_holder] {
        let mode: String = conn
            .query_row("PRAGMA journal_mode=WAL", [], |row| row.get(0))
            .expect("WAL 模式");
        assert_eq!(mode, "wal");
        conn.execute_batch("PRAGMA wal_autocheckpoint=0; PRAGMA wal_checkpoint(TRUNCATE);")
            .expect("checkpoint");
    }
    // 断言静止形态：两库都有零长 `-wal` 与在场 `-shm`。
    for db in [&state_db, &history_db] {
        let wal = std::path::PathBuf::from(format!("{}-wal", db.display()));
        let shm = std::path::PathBuf::from(format!("{}-shm", db.display()));
        assert!(
            std::fs::metadata(&wal)
                .map(|m| m.len() == 0)
                .unwrap_or(false),
            "夹具必须形成零长 WAL: {}",
            wal.display()
        );
        assert!(shm.is_file(), "夹具必须有 SHM: {}", shm.display());
    }

    let roots = Roots {
        data_root: temp.path().to_string_lossy().into_owned(),
        codex_home: codex_home.to_string_lossy().into_owned(),
    };
    StaticWalProbe {
        _temp: temp,
        _state: state_holder,
        _history: history_holder,
        roots,
        thread_b: "01a17628-1111-7def-8123-000000000002".to_string(),
    }
}
