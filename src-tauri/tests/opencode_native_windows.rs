#![cfg(target_os = "windows")]
//! OpenCode 原生交互移动路由的 Windows 预发现门集成测试。
//!
//! 覆盖现有生产端点：`GET /opencode/view`、`GET /opencode/events`、
//! `POST /opencode/actions`。只锁四类发现前行为：
//! 1. 未配对 → 403，且零会话扫描；
//! 2. 已配对 + 非 OpenCode → view/events 400 `not_opencode`（POST actions 在 Windows
//!    先被平台门拒绝，故不适用该断言）；
//! 3. 已配对 + OpenCode 但无受信窗口观察 → view 409 `OC_RUNTIME_UNVERIFIED`、
//!    events 409 `OC_GENERATION_MISMATCH`；
//! 4. `POST actions` → 409 `OC_PLATFORM_UNVERIFIED`，先于会话解析、账本预留与派发。
//!
//! 零真实副作用：设备库为内存库；会话来自注入 source；hub 用 `with_sources` +
//! tempdir `DiscoveryInput`；不启动观察采集、不写 `~/.tuvis/opencode-tui`。四个门都在
//! 读登记文件/真实 home 之前返回。
//!
//! A+B1 正路径（`opencode-coordinator-tests` feature）：在 tempdir 用 rustc 编译
//! 最小 `opencode.exe` 子进程，连接到**本测试进程内**的回环 listener A/B；窗口按
//! 生产契约写 `~/.tuvis/opencode-tui/<pid>.json`（temp home），由真实
//! `collect_once_in_for_tests` 采集。`NativeHub::with_sources` 只注入 tempdir
//! `DiscoveryInput`；`process_fact` = 真实 sysinfo 启动时间，显式形态 = 生产
//! argv/env/`/api/info` 实现。断言经生产 `remote::server::router` 的
//! `GET /opencode/view` 读各自服务，且 HTTP/账本两侧零业务写；`GET /opencode/events`
//! 另用 A/B 双绑定用例覆盖「一侧上游断流重连、另一侧正文不被混淆/清空」。
//!
//! 正路径另含同 SID 双窗隔离：legacy `session_source` 只给窗口 A 的代表卡（与生产
//! `dedup_sessions` 同口径），窗口 B 必须由真实 observer 的
//! `/current.route.directory` 投影出来；`GET /sessions` 返回的两个不同
//! `windowIdentity` 分别驱动 view，各读各服务且互不串路；缺省 selector 必须
//! fail-closed，不能按代表卡任选一扇窗。同 SID 的 `GET /opencode/events` 同样要求
//! `windowIdentity` 与对应窗口 view 发布的 `bindingToken` 双要素同时匹配：缺省 selector
//! 与交叉组合都在建立上游订阅前受控拒绝，B 的断流重连只推进 B 的修订，不向 A 填 B 的正文。
//!
//! 窄门四条与正路径共用同一 `Fixture`，但窄门使用 `process_fact` 恒 `None` +
//! 不存在的 PID，不启动采集、不读写任何真实 home。

use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex as StdMutex};

use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use http_body_util::BodyExt as _;
use multi_agents_manager_lib::inject::engine::RealInjector;
use multi_agents_manager_lib::remote::pairing::{persist_device, DeviceStore, NewDevice};
use multi_agents_manager_lib::remote::server::{router, CreateTaskHub, RemoteState, SseRegistry};
use multi_agents_manager_lib::services::opencode_native::{DiscoveryInput, NativeHub};
use multi_agents_manager_lib::session::{
    AgentType, ProcessForm, Session, SessionStatus, SessionsResponse,
};
use tower::ServiceExt as _;

// 正路径夹具（Windows + coordinator feature）：
// * `opencode_http` = 既有集成测试共享的请求样板；
// * `opencode_windows_live` = 真实回环服务/观察者 + 运行时 rustc 编译的
//   `opencode.exe` 窗口子进程（support 文件，不参与产品构建）。
#[cfg(feature = "opencode-coordinator-tests")]
#[path = "support/opencode_http.rs"]
mod opencode_http;
#[cfg(feature = "opencode-coordinator-tests")]
#[path = "support/opencode_windows_live.rs"]
mod opencode_windows_live;

type LiveProcessFact = Arc<dyn Fn(u32) -> Option<i64> + Send + Sync>;
type FixtureServiceConflict = Arc<dyn Fn(&Path) -> bool + Send + Sync>;

const DEVICE_ID: &str = "dev-opencode-windows";
const COOKIE: &str = "mam_device=dev-opencode-windows";
const OPENCODE_SESSION: &str = "ses-win-opencode";
const NON_OPENCODE_SESSION: &str = "ses-win-non-opencode";
/// 不存在的进程：足以让观察门拒绝，同时保证测试不依赖任何真实进程。
const FIXTURE_PID: u32 = 47_001;

/// 最小可复用夹具：同一份会话快照同时喂给显示路径与动作路径。
struct Fixture {
    _temp: tempfile::TempDir,
    state: Arc<RemoteState>,
    app: axum::Router,
    ordinary_scans: Arc<AtomicUsize>,
    fresh_scans: Arc<AtomicUsize>,
    resume_spawns: Arc<AtomicUsize>,
    #[cfg(feature = "opencode-coordinator-tests")]
    retired_input: Arc<StdMutex<Option<(Session, u64)>>>,
}

impl Fixture {
    fn new(build: impl FnOnce(&Path) -> Vec<Session>) -> Self {
        let temp = tempfile::tempdir().expect("创建用例 tempdir");
        let discovery = DiscoveryInput {
            state_file: temp.path().join("no-opencode-service.json"),
            home: temp.path().join("fixture-home"),
        };
        // 窄门夹具：进程事实恒 None、服务冲突探针恒 false，均不触碰真实环境。
        Self::prepare(
            temp,
            discovery,
            Arc::new(|_pid: u32| None),
            Some(Arc::new(|_dir: &Path| false)),
            build,
        )
    }

    /// 正路径夹具：发现输入指向 tempdir，进程事实/显式凭据/窗口归属全部走生产实现。
    ///
    /// `process_fact` 必须传真实 sysinfo 启动时间（`production_process_fact`）——
    /// 采集器与视图消费侧都用它做代际核对；传常量会让正路径变成旁路。
    #[cfg(feature = "opencode-coordinator-tests")]
    fn live(
        temp: tempfile::TempDir,
        discovery: DiscoveryInput,
        process_fact: LiveProcessFact,
        build: impl FnOnce(&Path) -> Vec<Session>,
    ) -> Self {
        Self::prepare(temp, discovery, process_fact, None, build)
    }

    fn prepare(
        temp: tempfile::TempDir,
        discovery: DiscoveryInput,
        process_fact: LiveProcessFact,
        service_conflict: Option<FixtureServiceConflict>,
        build: impl FnOnce(&Path) -> Vec<Session>,
    ) -> Self {
        let project = temp.path().join("project");
        std::fs::create_dir_all(&project).expect("创建夹具项目目录");
        let project = project.canonicalize().expect("夹具项目目录 realpath");
        let sessions = build(&project);
        let total_count = sessions.len();
        let response = SessionsResponse {
            sessions,
            total_count,
            waiting_count: 0,
        };
        let ordinary_response = response.clone();
        #[cfg(not(feature = "opencode-coordinator-tests"))]
        let board_response = response.clone();
        let fresh_response = response;

        let ordinary_scans = Arc::new(AtomicUsize::new(0));
        let fresh_scans = Arc::new(AtomicUsize::new(0));
        let ordinary_counter = Arc::clone(&ordinary_scans);
        let fresh_counter = Arc::clone(&fresh_scans);

        // 设备门走进程内库；不会读写真实 ~/.tuvis。
        let store = DeviceStore::memory();
        store.with(|conn| {
            persist_device(
                conn,
                &NewDevice {
                    id: DEVICE_ID.to_string(),
                    name: "Windows 夹具手机".to_string(),
                    ua: "ua-opencode-windows-fixture".to_string(),
                    origin_ip: "127.0.0.1#opencode-windows".to_string(),
                    via: "lan".to_string(),
                    paired_at: chrono::Utc::now().timestamp_millis(),
                },
            )
            .expect("写入配对设备")
        });

        // 发现输入只落在 tempdir：
        // * 窄门用例不会走到读登记文件；
        // * 正路径用例由调用方传入 tempdir 的真实登记与观察器 home。
        // 显式形态保持 `None` = 生产 argv/env/`/api/info` 实现（不注入旁路）。
        let hub = NativeHub::with_sources(
            store.clone(),
            discovery,
            process_fact,
            service_conflict,
            None,
        );

        #[cfg(feature = "opencode-coordinator-tests")]
        let retired_input = Arc::new(StdMutex::new(None::<(Session, u64)>));
        let hub = Arc::new(hub);
        let resume_spawns = Arc::new(AtomicUsize::new(0));
        let resume_spawns_counter = Arc::clone(&resume_spawns);
        let state = Arc::new(RemoteState {
            confirm_source: Box::new(|_, _, _| Err("测试未配置严格确认源".into())),

            dsh_control: multi_agents_manager_lib::services::dsh_control::disabled_arc(),
            dsh_auto_adapt_source: Arc::new(|| true),
            dsh_console_mount: None,
            dsh_console_upstream_source: None,
            ui_config_source: Box::new(|| None),
            subagent_source: std::collections::HashMap::new(),
            subagent_message_source: std::collections::HashMap::new(),
            capability_table: multi_agents_manager_lib::inject::capability::new_table(),
            session_source: Box::new(move || {
                ordinary_counter.fetch_add(1, Ordering::SeqCst);
                ordinary_response.clone()
            }),
            // 看板源与显示源同源：行来自夹具，身份与版本由夹具显式交付；
            // 缺失即 fail-closed，绝不回落真实扫描。
            board_snapshot_source: {
                let counter = Arc::clone(&ordinary_scans);
                #[cfg(feature = "opencode-coordinator-tests")]
                let board_hub = hub.clone();
                #[cfg(feature = "opencode-coordinator-tests")]
                let retired = retired_input.clone();
                Some(Box::new(move || {
                    let version = counter.fetch_add(1, Ordering::SeqCst) as u64 + 1;
                    #[cfg(feature = "opencode-coordinator-tests")]
                    {
                        let mut frame = board_hub.board_snapshot_for_tests(version);
                        if let Some((row, creation)) = retired.lock().unwrap().as_ref() {
                            // 先证明该窗已退役。夹具显式保留建行时的旧扫描来源，检查实际交给 GET 的输入。
                            assert!(frame
                                .opencode_windows
                                .active
                                .iter()
                                .all(|w| w.pid != row.pid));
                            assert!(frame.window_creations.insert(row.pid, *creation).is_none());
                            frame.data.sessions.push(row.clone());
                            frame.data.total_count = frame.data.sessions.len();
                            let stale = frame
                                .data
                                .sessions
                                .iter()
                                .find(|s| s.pid == row.pid && s.id == row.id)
                                .expect("旧扫描代表行必须实际进入待过滤的看板快照");
                            assert_eq!(frame.window_creations[&stale.pid], *creation);
                            assert!(
                                frame.opencode_windows.for_session(stale).is_none(),
                                "退役旧行只能以裸行进入过滤"
                            );
                        }
                        frame
                    }
                    #[cfg(not(feature = "opencode-coordinator-tests"))]
                    {
                        multi_agents_manager_lib::adapter::scan_bus::RemoteSessionSnapshot {
                            opencode_windows: Default::default(),
                            data: board_response.clone(),
                            window_creations: Default::default(),
                            version,
                        }
                    }
                }))
            },
            fresh_session_snapshot: {
                let source = move || {
                    fresh_counter.fetch_add(1, Ordering::SeqCst);
                    fresh_response.clone()
                };
                Box::new(
                    move |_| multi_agents_manager_lib::adapter::scan_bus::FreshSnapshot {
                        data: source(),
                        window_creations: Default::default(),
                        version: 1,
                        epoch: 1,
                        degraded: false,
                        scanned_at: std::time::Instant::now(),
                        relay_observations: Vec::new(),
                    },
                )
            },
            pairing_counter: Box::new(Vec::new),
            board_hidden_ids: Box::new(Vec::new),
            board_hidden_hide: Arc::new(|_| 0usize),
            board_hidden_unhide: Arc::new(|_| 0usize),
            unread_mark_read: Arc::new(|_, _, _| ()),
            session_close: Arc::new(|_| Ok(())),
            store,
            host_source: Box::new(|| serde_json::json!({ "host": { "name": "windows-fixture" } })),
            message_source: Box::new(|_, _, _| Err("fixture: 未注入会话内容源".to_string())),
            path_source: Box::new(|_, _, _| (Vec::new(), false)),
            watcher_tx: tokio::sync::broadcast::channel(64).0,
            sse_registry: Arc::new(SseRegistry::default()),
            max_devices_source: Box::new(|| 3),
            pin_limiter: StdMutex::new(multi_agents_manager_lib::remote::pin::PinRateLimiter::new()),
            global_pin_limiter: StdMutex::new(
                multi_agents_manager_lib::remote::pin::PinRateLimiter::global(),
            ),
            pin_source: Box::new(|| Some("1234".to_string())),
            now_source: std::sync::Arc::new(|| chrono::Utc::now().timestamp_millis()),
            via_hosts_source: Box::new(|| None),
            rate_bucket_channels_source: Box::new(Vec::new),
            home_source: Box::new(|| None),
            injector: Arc::new(RealInjector),
            resume_spawner: Arc::new(
                move |_: &multi_agents_manager_lib::inject::resume::SpawnSpec| {
                    resume_spawns_counter.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                },
            ),
            create_hub: Arc::new(CreateTaskHub::stub()),
            archive_source: Box::new(Vec::new),
            archive_delete: Arc::new(|_| 0usize),
            confirm_probe: Arc::new(|_, _, _| true),
            dialog_probe: Arc::new(|_, _| None),
            screen_probe: Arc::new(|_, _| None),
            codex_control:
                multi_agents_manager_lib::remote::codex_ipc::CodexControlHub::disabled_arc(),
            desktop_language: Default::default(),
            opencode_native: hub,
        });
        let app = router(state.clone());
        Self {
            _temp: temp,
            state,
            app,
            ordinary_scans,
            fresh_scans,
            resume_spawns,
            #[cfg(feature = "opencode-coordinator-tests")]
            retired_input,
        }
    }

    #[cfg(feature = "opencode-coordinator-tests")]
    fn freeze_old_representative(&self, sid: &str, pid: u32) -> (Session, u64) {
        let row = (self.state.session_source)()
            .sessions
            .into_iter()
            .find(|s| s.agent_type == AgentType::OpenCode && s.id == sid && s.pid == pid)
            .expect("必须取自 build 提供的旧扫描原行");
        let seen = self.state.opencode_native.windows_seen_windows_for_tests();
        let [creation] = seen[&(sid.to_owned(), pid)].as_slice() else {
            panic!("退役前必须且仅有一个已发布的创建代际");
        };
        assert_ne!(*creation, 0);
        (row, *creation)
    }

    fn ordinary_scans(&self) -> usize {
        self.ordinary_scans.load(Ordering::SeqCst)
    }

    fn fresh_scans(&self) -> usize {
        self.fresh_scans.load(Ordering::SeqCst)
    }

    /// 账本零写断言：表名在本文件内是字面量，不来自请求/外部输入。
    fn count_rows(&self, table: &str) -> i64 {
        let sql = format!("SELECT COUNT(*) FROM {table}");
        self.state.store.with(|conn| {
            conn.query_row(&sql, [], |row| row.get(0))
                .expect("读取账本行数")
        })
    }
}

fn opencode_session(id: &str, dir: &Path) -> Session {
    session(id, AgentType::OpenCode, dir)
}

fn non_opencode_session(id: &str, dir: &Path) -> Session {
    session(id, AgentType::Claude, dir)
}

fn session(id: &str, agent_type: AgentType, dir: &Path) -> Session {
    session_with_pid(id, agent_type, dir, FIXTURE_PID)
}

fn session_with_pid(id: &str, agent_type: AgentType, dir: &Path, pid: u32) -> Session {
    Session {
        turn_termination: multi_agents_manager_lib::session::TurnTermination::Unknown,

        dsh_instance_id: None,
        dsh_subagent: None,
        id: id.to_string(),
        agent_type,
        project_name: "windows-fixture-project".to_string(),
        // Windows 原生读要求 `/api/session/{id}` 的 location.directory 与本字段
        // **逐字一致**（不做额外归一）；正路径夹具两侧共用同一 canonical 字符串。
        project_path: dir.to_string_lossy().into_owned(),
        title: None,
        git_branch: None,
        github_url: None,
        status: SessionStatus::Idle,
        last_message: None,
        last_message_role: None,
        last_message_subagent_report: false,
        flap_from_subagent_activity: false,
        last_activity_at: "2026-11-25T00:00:00Z".to_string(),
        pid,
        cpu_usage: 0.0,
        active_subagent_count: 0,
        form: ProcessForm::Cli,
        jump_supported: false,
        unread: false,
        unread_turned_green_at_ms: None,
    }
}

fn request(method: &str, uri: &str, cookie: Option<&str>, body: Option<String>) -> Request<Body> {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(cookie) = cookie {
        builder = builder.header(header::COOKIE, cookie);
    }
    if body.is_some() {
        builder = builder.header(header::CONTENT_TYPE, "application/json");
    }
    builder
        .body(body.map(Body::from).unwrap_or_else(Body::empty))
        .expect("构造请求")
}

async fn call(app: &axum::Router, request: Request<Body>) -> (StatusCode, String) {
    let response = app.clone().oneshot(request).await.expect("路由调用");
    let status = response.status();
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("读取响应体")
        .to_bytes();
    (
        status,
        String::from_utf8(bytes.to_vec()).expect("响应体必须是 UTF-8"),
    )
}

fn json(text: &str) -> serde_json::Value {
    serde_json::from_str(text).unwrap_or_else(|error| panic!("响应不是 JSON: {error}: {text}"))
}

fn action_body(session_id: &str, action_id: &str) -> String {
    serde_json::json!({
        "actionId": action_id,
        "sessionId": session_id,
        "bindingToken": "bt-win-fixture",
        "operation": {
            "kind": "send",
            "text": "Windows 平台门探针",
            "attachmentPaths": [],
            "delivery": "queue",
            "clientMessageId": format!("msg_{action_id}"),
        }
    })
    .to_string()
}

#[tokio::test]
async fn history_status_unknown_attempt_is_not_found_without_spawn_or_audit() {
    let f = Fixture::new(|dir| vec![opencode_session(OPENCODE_SESSION, dir)]);
    let uri = format!(
        "/m/api/v1/session-open/status?sessionId={OPENCODE_SESSION}&restoreAttemptId=0123456789abcdef0123456789abcdef"
    );
    let before_audit = f.count_rows("write_audit");
    let (status, body) = call(&f.app, request("GET", &uri, Some(COOKIE), None)).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(json(&body)["error"], "not_found");
    assert_eq!(f.resume_spawns.load(Ordering::SeqCst), 0);
    assert_eq!(f.ordinary_scans(), 0);
    assert_eq!(f.fresh_scans(), 0);
    assert_eq!(f.count_rows("write_audit"), before_audit);
}

#[tokio::test]
async fn history_status_requires_paired_device_without_spawn_or_audit() {
    let f = Fixture::new(|dir| vec![opencode_session(OPENCODE_SESSION, dir)]);
    let uri = format!(
        "/m/api/v1/session-open/status?sessionId={OPENCODE_SESSION}&restoreAttemptId=0123456789abcdef0123456789abcdef"
    );
    let before_audit = f.count_rows("write_audit");
    let (status, _) = call(&f.app, request("GET", &uri, None, None)).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(f.resume_spawns.load(Ordering::SeqCst), 0);
    assert_eq!(f.count_rows("write_audit"), before_audit);
}

// ============================================================
// 1. 未配对：所有三条路由在 gate 层 403，handler 零执行
// ============================================================

#[tokio::test]
async fn unauthenticated_native_routes_are_forbidden_before_any_session_scan() {
    let f = Fixture::new(|dir| vec![opencode_session(OPENCODE_SESSION, dir)]);
    let cases = [
        (
            "GET",
            format!("/m/api/v1/opencode/view?session_id={OPENCODE_SESSION}"),
            None,
        ),
        (
            "GET",
            format!("/m/api/v1/opencode/events?session_id={OPENCODE_SESSION}"),
            None,
        ),
        (
            "POST",
            "/m/api/v1/opencode/actions".to_string(),
            Some(action_body(OPENCODE_SESSION, "act-win-unpaired")),
        ),
    ];

    for (method, uri, body) in cases {
        let (status, text) = call(&f.app, request(method, &uri, None, body)).await;
        assert_eq!(
            status,
            StatusCode::FORBIDDEN,
            "未配对必须 403：{method} {uri}: {text}"
        );
        assert!(
            text.is_empty(),
            "gate 拒绝体必须为空，不区分未配对/失效：{method} {uri}: {text}"
        );
    }

    assert_eq!(f.ordinary_scans(), 0, "gate 必须先于显示路径会话扫描");
    assert_eq!(f.fresh_scans(), 0, "gate 必须先于动作路径会话解析");
}

// ============================================================
// 2. 已配对但非 OpenCode：读路由 400 not_opencode
// ============================================================

#[tokio::test]
async fn paired_non_opencode_read_routes_are_rejected() {
    let f = Fixture::new(|dir| vec![non_opencode_session(NON_OPENCODE_SESSION, dir)]);
    let view_uri = format!("/m/api/v1/opencode/view?session_id={NON_OPENCODE_SESSION}");
    let events_uri = format!("/m/api/v1/opencode/events?session_id={NON_OPENCODE_SESSION}");

    for uri in [&view_uri, &events_uri] {
        let (status, text) = call(&f.app, request("GET", uri, Some(COOKIE), None)).await;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "非 OpenCode 会话必须 400：{uri}: {text}"
        );
        let body = json(&text);
        assert_eq!(
            body["reasonCode"], "not_opencode",
            "必须是受控码而不是 404/500：{uri}: {text}"
        );
    }

    assert_eq!(
        f.fresh_scans(),
        2,
        "两条读路由都应先经 fresh_session_source 解析会话"
    );
    assert_eq!(
        f.count_rows("opencode_native_routes"),
        0,
        "非 OpenCode 拒绝不得留下路由行"
    );
}

// ============================================================
// 3. 已配对 + OpenCode，但无受信窗口观察：view 受控拒绝
// ============================================================

#[tokio::test]
async fn authorized_opencode_view_refuses_without_trusted_window_observation() {
    let f = Fixture::new(|dir| vec![opencode_session(OPENCODE_SESSION, dir)]);
    let uri = format!("/m/api/v1/opencode/view?session_id={OPENCODE_SESSION}");

    let (status, text) = call(&f.app, request("GET", &uri, Some(COOKIE), None)).await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "无窗口观察必须受控拒绝：{text}"
    );
    let body = json(&text);
    assert_eq!(
        body["reasonCode"], "OC_RUNTIME_UNVERIFIED",
        "必须命中 Windows 观察门，而不是平台门/404/500：{text}"
    );
    assert_eq!(f.fresh_scans(), 1, "观察门之前应已完成会话解析");
    assert_eq!(
        f.count_rows("opencode_native_routes"),
        0,
        "被拒的 view 不得认领路由"
    );
    assert_eq!(
        f.count_rows("opencode_native_actions"),
        0,
        "只读 view 拒绝不得创建动作行"
    );
}

// ============================================================
// 4. 已配对 + OpenCode，但无已发布 Windows 绑定：events 受控拒绝
// ============================================================

#[tokio::test]
async fn authorized_opencode_events_refuse_without_published_windows_binding() {
    let f = Fixture::new(|dir| vec![opencode_session(OPENCODE_SESSION, dir)]);
    let uri = format!(
        "/m/api/v1/opencode/events?session_id={OPENCODE_SESSION}&expected_binding_token=bt-win-fixture"
    );

    let (status, text) = call(&f.app, request("GET", &uri, Some(COOKIE), None)).await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "无已发布 Windows 绑定必须受控拒绝：{text}"
    );
    let body = json(&text);
    assert_eq!(
        body["reasonCode"], "OC_GENERATION_MISMATCH",
        "必须由 Windows watch 槽位拒绝：{text}"
    );
    assert_eq!(f.fresh_scans(), 1, "watch 门之前应已完成会话解析");
    assert_eq!(
        f.count_rows("opencode_native_routes"),
        0,
        "被拒的 events 不得认领路由"
    );
}

// ============================================================
// 5. Windows 原生写：平台门先于会话解析/账本预留/派发
// ============================================================

#[tokio::test]
async fn windows_native_action_is_refused_before_dispatch_or_ledger_write() {
    let f = Fixture::new(|dir| vec![opencode_session(OPENCODE_SESSION, dir)]);
    let body = action_body(OPENCODE_SESSION, "act-win-platform-gate");

    let (status, text) = call(
        &f.app,
        request(
            "POST",
            "/m/api/v1/opencode/actions",
            Some(COOKIE),
            Some(body),
        ),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "Windows 原生写未通过入口校验必须受控拒绝：{text}"
    );
    let body = json(&text);
    assert_eq!(
        body["reasonCode"], "OC_ACTION_INVALID",
        "现行入口已放开为逐操作准入，非法动作标识应命中 OC_ACTION_INVALID：{text}"
    );

    assert_eq!(f.fresh_scans(), 0, "入口拒绝必须先于动作路径会话解析");
    assert_eq!(f.ordinary_scans(), 0, "入口拒绝必须先于任何会话扫描");

    for table in [
        "opencode_native_actions",
        "opencode_native_claims",
        "opencode_native_routes",
        "opencode_native_rejections",
        "opencode_native_action_timings",
    ] {
        assert_eq!(
            f.count_rows(table),
            0,
            "入口拒绝不得写入账本/路由表：{table}"
        );
    }
}

// ============================================================
// 6. Windows 正路径：真实 TCP 归属 + 真实采集 + 真实 HTTP 路由
// ============================================================
//
// 这一组是 G1 的正例，不是 injected bypass：
// * 服务 listener A/B 与 health/current observer 全部驻测试进程；
// * 窗口是真实 `opencode.exe` 子进程，持有到目标 listener 的 ESTABLISHED 连接，
//   A 走登记、B1 走真实 `--server` + `OPENCODE_PASSWORD` 环境；
// * `NativeHub::with_sources` 只注入 `DiscoveryInput`（temp 登记/home），
//   `process_fact` = 真实 sysinfo 启动时间，显式来源 = 生产 argv/env/`/api/info`；
// * 请求经生产 `remote::server::router` 的 `GET /opencode/view`。

#[cfg(feature = "opencode-coordinator-tests")]
mod live {
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use axum::body::Body;
    use axum::http::{header, Request, StatusCode};
    use futures::StreamExt as _;
    use http_body_util::BodyExt as _;
    use multi_agents_manager_lib::monitor::opencode_observation::{
        collect_once_in_for_tests, production_process_fact,
    };
    use multi_agents_manager_lib::services::opencode_native::DiscoveryInput;
    use multi_agents_manager_lib::session::AgentType;
    use tower::ServiceExt as _;

    use super::opencode_http;
    use super::opencode_windows_live::{
        fixture_executable, ServicePeer, ServiceTarget, WindowProcess, SERVICE_VERSION,
    };
    use super::{call, json, session_with_pid, Fixture, LiveProcessFact, COOKIE};

    const SERVICE_A_ID: &str = "svc-win-live-a";
    const SERVICE_A_SESSION: &str = "ses-win-live-a";
    const SERVICE_B_SESSION: &str = "ses-win-live-b";
    const SERVICE_C_SESSION: &str = "ses-win-live-c";
    const BOOT_A: &str = "11111111-1111-4111-8111-111111111111";
    const BOOT_B: &str = "22222222-2222-4222-8222-222222222222";
    const BOOT_C: &str = "33333333-3333-4333-8333-333333333333";
    /// 断流期间 B 正式消息页新增的正文：重连补读必须看到它。
    const RECONNECTED_BODY: &str = "来自服务 B 的断流重连补读正文";
    const RECONNECTED_MESSAGE_ID: &str = "msg-b-2";
    /// 同 SID 双窗隔离场景的两份服务正文：同一 sessionID 下只能按窗口身份区分。
    const SAME_SID_A_BODY: &str = "来自同 SID 窗口 A 的独立正文";
    const SAME_SID_B_BODY: &str = "来自同 SID 窗口 B 的独立正文";

    /// A 的默认后台服务登记：监听器属主是测试进程，因此 `pid` 必须是真实测试进程 PID。
    fn register_service_a(home: &Path, service: &ServicePeer) -> PathBuf {
        let state_file = home.join(".local/state/opencode/service.json");
        std::fs::create_dir_all(state_file.parent().expect("登记文件父目录"))
            .expect("创建登记目录");
        std::fs::write(
            &state_file,
            serde_json::json!({
                "id": SERVICE_A_ID,
                "version": SERVICE_VERSION,
                "url": service.endpoint(),
                "pid": std::process::id(),
                "password": "service-a-password",
            })
            .to_string(),
        )
        .expect("写 A 服务登记文件");
        state_file
    }

    fn view_request(session_id: &str) -> Request<Body> {
        opencode_http::req(
            "GET",
            &format!("/m/api/v1/opencode/view?session_id={session_id}"),
            Some(COOKIE),
            None,
        )
    }

    /// 显式选择窗口的 view 请求：`windowIdentity` 必须来自 `/sessions` 的生产产物，
    /// 不接受测试自造 token。
    fn view_request_with_identity(session_id: &str, identity: &str) -> Request<Body> {
        opencode_http::req(
            "GET",
            &format!("/m/api/v1/opencode/view?session_id={session_id}&windowIdentity={identity}"),
            Some(COOKIE),
            None,
        )
    }

    /// 正路径就绪轮询：每拍先跑真实采集器再打生产路由。
    ///
    /// 只用于等待「子进程连接 + Win32 TCP 表 + 观察新鲜度」这类外部事实；任何逻辑
    /// 失败都会在 20s 后带着最后一次受控响应体失败，不会静默跳过。
    async fn view_until_ready(f: &Fixture, home: &Path, session_id: &str) -> serde_json::Value {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            collect_once_in_for_tests(home).await;
            let (status, text) = call(&f.app, view_request(session_id)).await;
            if status == StatusCode::OK {
                return json(&text);
            }
            let last = format!("{status}: {text}");
            if Instant::now() >= deadline {
                panic!("会话 {session_id} 的 Windows 原生 view 未在 20s 内就绪；最后响应：{last}");
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// 同 [`view_until_ready`]，但显式固定 `windowIdentity`：等待该窗口自己的观察
    /// 就绪，不因同 SID 的另一扇窗先就绪而误判。
    async fn view_until_ready_with_identity(
        f: &Fixture,
        home: &Path,
        session_id: &str,
        identity: &str,
    ) -> serde_json::Value {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            collect_once_in_for_tests(home).await;
            let (status, text) =
                call(&f.app, view_request_with_identity(session_id, identity)).await;
            if status == StatusCode::OK {
                return json(&text);
            }
            let last = format!("{status}: {text}");
            if Instant::now() >= deadline {
                panic!("会话 {session_id} 的窗口身份 {identity} 未在 20s 内就绪；最后响应：{last}");
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    fn body_contains(view: &serde_json::Value, marker: &str) -> bool {
        view.get("messages")
            .and_then(serde_json::Value::as_array)
            .is_some_and(|messages| {
                messages.iter().any(|message| {
                    message
                        .get("content")
                        .and_then(serde_json::Value::as_str)
                        .is_some_and(|content| content.contains(marker))
                })
            })
    }

    /// 视图里的某类消息正文是否含 marker（`kind` = assistant / tool-result ...）。
    fn message_contains(view: &serde_json::Value, kind: &str, marker: &str) -> bool {
        view.get("messages")
            .and_then(serde_json::Value::as_array)
            .is_some_and(|messages| {
                messages.iter().any(|message| {
                    message.get("kind").and_then(serde_json::Value::as_str) == Some(kind)
                        && message
                            .get("content")
                            .and_then(serde_json::Value::as_str)
                            .is_some_and(|content| content.contains(marker))
                })
            })
    }

    /// tool-call 的 `toolArgs`（入参 JSON 串）是否含 marker。
    fn tool_call_args_contain(view: &serde_json::Value, marker: &str) -> bool {
        view.get("messages")
            .and_then(serde_json::Value::as_array)
            .is_some_and(|messages| {
                messages.iter().any(|message| {
                    message.get("kind").and_then(serde_json::Value::as_str) == Some("tool-call")
                        && message
                            .get("toolArgs")
                            .and_then(serde_json::Value::as_str)
                            .is_some_and(|args| args.contains(marker))
                })
            })
    }

    /// 按 `kind + id` 找 pending 项，返回原 JSON 供字段级断言。
    fn pending_item<'a>(
        view: &'a serde_json::Value,
        kind: &str,
        id: &str,
    ) -> Option<&'a serde_json::Value> {
        view.get("pending")
            .and_then(serde_json::Value::as_array)
            .and_then(|pending| {
                pending.iter().find(|item| {
                    item.get("kind").and_then(serde_json::Value::as_str) == Some(kind)
                        && item.get("id").and_then(serde_json::Value::as_str) == Some(id)
                })
            })
    }

    /// 整个视图（消息 + 工具字段 + pending 字段）的序列化文本。
    ///
    /// 只用于「绝不出现另一服务标记」的反向归属断言；标记均为用例独有长串，
    /// 不会误命中端口、token 等随机值。
    fn view_json_text(view: &serde_json::Value) -> String {
        serde_json::to_string(view).expect("视图必须可序列化")
    }

    /// 一套服务写入的四类可区分内容标记。
    struct ServiceMarkers {
        model: String,
        tool_input: String,
        tool_output: String,
        permission_id: String,
        permission_resource: String,
        form_id: String,
        form_title: String,
        form_field_title: String,
    }

    /// 向一套服务写入模型正文 + 终态工具结果 + 待审批 + 待答题卡。
    ///
    /// 四类内容共用同一 assistant 记录 / 同一会话级 pending 列表，和生产投影
    /// 的实际来源一致；标记全部带本用例后缀，便于反向归属断言。
    fn seed_service_content(service: &ServicePeer, session_id: &str, tag: &str) -> ServiceMarkers {
        let model = format!("模型正文-{tag}-7d21");
        let tool_input = format!("tool-input-{tag}-7d21");
        let tool_output = format!("工具结果-{tag}-7d21");
        let permission_id = format!("per-{tag}-approval-7d21");
        let permission_resource = format!("{tag}-approval-7d21.txt");
        let form_id = format!("form-{tag}-question-7d21");
        let form_title = format!("{tag} 题卡标题-7d21");
        let form_field_title = format!("{tag} 题卡题目-7d21");
        service.append_assistant_turn(
            &format!("msg-{tag}-assistant-7d21"),
            &model,
            &format!("call-{tag}-7d21"),
            "bash",
            serde_json::json!({ "command": format!("echo {tool_input}") }),
            &tool_output,
        );
        service.add_permission_request(&permission_id, session_id, "bash", &permission_resource);
        service.add_form(
            &form_id,
            session_id,
            &form_title,
            "q0",
            &form_field_title,
            &format!("{tag}-yes-7d21"),
            &format!("{tag} 选项-7d21"),
        );
        ServiceMarkers {
            model,
            tool_input,
            tool_output,
            permission_id,
            permission_resource,
            form_id,
            form_title,
            form_field_title,
        }
    }

    /// 正向归属：视图必须包含本服务的四类内容，且审批仍为只读（无决定词）。
    fn assert_service_content(view: &serde_json::Value, markers: &ServiceMarkers, label: &str) {
        assert!(
            message_contains(view, "assistant", &markers.model),
            "{label} view 必须含本服务模型正文：{view}"
        );
        assert!(
            tool_call_args_contain(view, &markers.tool_input),
            "{label} view 必须含本服务工具入参：{view}"
        );
        assert!(
            message_contains(view, "tool-result", &markers.tool_output),
            "{label} view 必须含本服务工具结果：{view}"
        );
        let permission = pending_item(view, "permission", &markers.permission_id)
            .unwrap_or_else(|| panic!("{label} view 必须含本服务待审批：{view}"));
        assert!(
            permission["title"]
                .as_str()
                .is_some_and(|title| title.contains(&markers.permission_resource)),
            "{label} 待审批标题必须来自本服务资源：{permission}"
        );
        assert!(
            permission["decisions"]
                .as_array()
                .is_some_and(|decisions| decisions.is_empty()),
            "Windows 只读视图不得发布审批决定词：{permission}"
        );
        let form = pending_item(view, "form", &markers.form_id)
            .unwrap_or_else(|| panic!("{label} view 必须含本服务题卡：{view}"));
        assert_eq!(
            form["title"].as_str(),
            Some(markers.form_title.as_str()),
            "{label} 题卡标题必须来自本服务：{form}"
        );
        assert_eq!(
            form["state"].as_str(),
            Some("unknown"),
            "列表读没有权威状态，不得猜 pending/answered：{form}"
        );
        assert_eq!(
            form["fields"][0]["title"].as_str(),
            Some(markers.form_field_title.as_str()),
            "{label} 题卡题目必须来自本服务：{form}"
        );
    }

    /// 反向归属：整个视图不得出现另一服务的任何内容标记。
    fn assert_absent_markers(view: &serde_json::Value, markers: &ServiceMarkers, label: &str) {
        let text = view_json_text(view);
        for marker in [
            &markers.model,
            &markers.tool_input,
            &markers.tool_output,
            &markers.permission_id,
            &markers.permission_resource,
            &markers.form_id,
            &markers.form_title,
            &markers.form_field_title,
        ] {
            assert!(
                !text.contains(marker.as_str()),
                "{label} view 混入另一服务标记 {marker}：{text}"
            );
        }
    }

    /// 只读路由（view/events）的账本侧零写：五张原生路由/动作/时序表全部为空。
    fn assert_no_business_writes(f: &Fixture) {
        for table in [
            "opencode_native_actions",
            "opencode_native_claims",
            "opencode_native_routes",
            "opencode_native_rejections",
            "opencode_native_action_timings",
        ] {
            assert_eq!(
                f.count_rows(table),
                0,
                "Windows 只读路由不得写账本/路由表：{table}"
            );
        }
    }

    /// 实测形态：真实 TUI 插件上报的 `/current.route` 只有 `sessionID`，没有
    /// `directory`。support 的 `Observer` 固定带目录，所以这里在测试文件内搭一个
    /// 同契约最小 observer：`/health` + `/current`（无 directory）。子进程仍复用
    /// 共享 `fixture_executable` 与生产登记文件契约，不启动 GUI/TUI。
    struct NoDirectoryObserverState {
        pid: AtomicU32,
        boot: String,
        session_id: String,
        health_reads: AtomicUsize,
        current_reads: AtomicUsize,
    }

    struct NoDirectoryObserver {
        port: u16,
        state: Arc<NoDirectoryObserverState>,
        task: tokio::task::JoinHandle<()>,
    }

    impl NoDirectoryObserver {
        async fn start(boot: &str, session_id: &str) -> Self {
            use axum::{routing::get, Json, Router};
            let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
                .await
                .expect("bind 无目录 observer");
            let port = listener.local_addr().expect("无目录 observer 地址").port();
            let state = Arc::new(NoDirectoryObserverState {
                pid: AtomicU32::new(0),
                boot: boot.to_string(),
                session_id: session_id.to_string(),
                health_reads: AtomicUsize::new(0),
                current_reads: AtomicUsize::new(0),
            });
            let health_state = Arc::clone(&state);
            let current_state = Arc::clone(&state);
            let app = Router::new()
                .route(
                    "/health",
                    get(move || {
                        let state = Arc::clone(&health_state);
                        async move {
                            state.health_reads.fetch_add(1, Ordering::SeqCst);
                            Json(serde_json::json!({
                                "pid": state.pid.load(Ordering::SeqCst),
                                "boot": state.boot.clone(),
                                "ok": true,
                            }))
                        }
                    }),
                )
                .route(
                    "/current",
                    get(move || {
                        let state = Arc::clone(&current_state);
                        async move {
                            state.current_reads.fetch_add(1, Ordering::SeqCst);
                            // 真实形态：route 只带 sessionID，不带 directory。
                            Json(serde_json::json!({
                                "pid": state.pid.load(Ordering::SeqCst),
                                "boot": state.boot.clone(),
                                "route": {
                                    "type": "session",
                                    "sessionID": state.session_id.clone(),
                                },
                            }))
                        }
                    }),
                );
            let task = tokio::spawn(async move {
                let _ = axum::serve(listener, app).await;
            });
            Self { port, state, task }
        }

        fn set_pid(&self, pid: u32) {
            self.state.pid.store(pid, Ordering::SeqCst);
        }

        fn port(&self) -> u16 {
            self.port
        }

        fn health_reads(&self) -> usize {
            self.state.health_reads.load(Ordering::SeqCst)
        }

        fn current_reads(&self) -> usize {
            self.state.current_reads.load(Ordering::SeqCst)
        }
    }

    impl Drop for NoDirectoryObserver {
        fn drop(&mut self) {
            self.task.abort();
        }
    }

    /// 与 support `WindowProcess` 同契约的窗口子进程，但 observer 的 `/current`
    /// 不带 directory（真实 TUI 形态）。用于证明第二扇窗不依赖默认 SQLite/card。
    struct NoDirectoryWindow {
        child: std::process::Child,
        pid: u32,
        boot: String,
        observer: NoDirectoryObserver,
    }

    impl NoDirectoryWindow {
        async fn spawn_explicit(
            exe: &Path,
            home: &Path,
            boot: &str,
            session_id: &str,
            endpoint: &str,
        ) -> Self {
            let observer = NoDirectoryObserver::start(boot, session_id).await;
            let mut command = std::process::Command::new(exe);
            command
                .arg("--tuvis-observer-port")
                .arg(observer.port().to_string())
                .arg("--tuvis-boot")
                .arg(boot)
                .arg("--tuvis-home")
                .arg(home)
                .arg("--server")
                .arg(endpoint)
                .arg("--session")
                .arg(session_id)
                .env(
                    "OPENCODE_PASSWORD",
                    super::opencode_windows_live::FAKE_EXPLICIT_PASSWORD,
                )
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null());
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt as _;
                // CREATE_NO_WINDOW：测试夹具不弹控制台窗口，不影响进程事实读取。
                command.creation_flags(0x0800_0000);
            }
            let child = command
                .spawn()
                .expect("启动无目录 observer 的 opencode.exe 子进程");
            let pid = child.id();
            observer.set_pid(pid);
            Self {
                child,
                pid,
                boot: boot.to_string(),
                observer,
            }
        }

        fn pid(&self) -> u32 {
            self.pid
        }

        fn observer(&self) -> &NoDirectoryObserver {
            &self.observer
        }

        async fn wait_registration(&self, home: &Path) {
            let path = home
                .join(".tuvis")
                .join("opencode-tui")
                .join(format!("{}.json", self.pid));
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                if let Ok(bytes) = std::fs::read(&path) {
                    if let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes) {
                        let matches = value.get("pid").and_then(serde_json::Value::as_u64)
                            == Some(u64::from(self.pid))
                            && value.get("boot").and_then(serde_json::Value::as_str)
                                == Some(self.boot.as_str())
                            && value.get("port").and_then(serde_json::Value::as_u64)
                                == Some(u64::from(self.observer.port()));
                        if matches {
                            return;
                        }
                    }
                }
                if Instant::now() >= deadline {
                    panic!(
                        "无目录 observer 窗口 {} 未在 10s 内发布 self-registration：{}",
                        self.pid,
                        path.display()
                    );
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        }
    }

    impl Drop for NoDirectoryWindow {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }

    /// 同 SID 双窗场景：两套真实回环服务 + 两只真实 `opencode.exe` 子进程。
    /// 生产窗口身份 = PID + 进程启动时间 + boot（不含 HWND 字段）；两只独立子进程
    /// 即两扇独立窗口，全程不启动 GUI/TUI。
    /// 窗口 A 的 observer 带绝对目录；窗口 B 使用真实形态（`/current.route` 只有
    /// sessionID，没有 directory）。
    ///
    /// legacy `session_source` 只返回窗口 A 的代表卡（与生产 `dedup_sessions` 的
    /// 「同一 (tool, session id) 只留首张」同口径）。窗口 B 不允许由测试注入卡：
    /// 只能由生产 `/sessions` 从真实 observer 投影出空 `projectPath` 的卡，再凭
    /// `windowIdentity` 在服务读侧锁定 B 的正式目录。
    ///
    /// 生产读出的期望：
    /// * 窗口 A 卡 = observer A（A 目录 + pid A + identity A），覆盖 legacy 代表卡；
    /// * 窗口 B 卡 = observer B（空目录 + pid B + identity B），legacy 卡不得提供给 B；
    /// * 两卡同 `id`、不同 `windowIdentity`，各自 view 只读各自服务。
    struct SameSidScenario {
        // 先声明窗口/服务，最后声明 Fixture：字段按声明顺序析构，确保 temp home
        // 在窗口子进程退出后才被移除。
        window_a: WindowProcess,
        window_b: NoDirectoryWindow,
        service_a: ServicePeer,
        service_b: ServicePeer,
        f: Fixture,
        home: PathBuf,
        sid: String,
        directory_a: String,
        directory_b: String,
        identity_a: String,
        identity_b: String,
    }

    impl SameSidScenario {
        async fn start(sid: &str, boot_a: &str, boot_b: &str) -> Self {
            Self::start_with_b1_target(sid, boot_a, boot_b, false).await
        }

        /// `b1_to_registered_a = true`：B1 窗口的真实 argv `--server` 指向**登记
        /// 服务 A** 的 endpoint。独立服务 B 仍启动，用于证明「B1 指向登记 A 时
        /// 不触碰独立服务 B」。
        async fn start_with_b1_target(
            sid: &str,
            boot_a: &str,
            boot_b: &str,
            b1_to_registered_a: bool,
        ) -> Self {
            let temp = tempfile::tempdir().expect("创建同 SID 双窗 tempdir");
            let home = temp.path().join("home");
            std::fs::create_dir_all(&home).expect("创建同 SID 双窗 home");
            let project_a = temp.path().join("same-sid-project-a");
            let project_b = temp.path().join("same-sid-project-b");
            std::fs::create_dir_all(&project_a).expect("创建同 SID 窗口 A 项目目录");
            std::fs::create_dir_all(&project_b).expect("创建同 SID 窗口 B 项目目录");
            let directory_a = project_a
                .canonicalize()
                .expect("同 SID 窗口 A 项目目录 realpath")
                .to_string_lossy()
                .into_owned();
            let directory_b = project_b
                .canonicalize()
                .expect("同 SID 窗口 B 项目目录 realpath")
                .to_string_lossy()
                .into_owned();

            // A = 默认登记服务；B = B1 显式 `--server` 服务。两套服务故意返回不同
            // 正文与不同 location.directory，只有窗口身份能区分。
            let service_a = ServicePeer::start("a", &directory_a, SAME_SID_A_BODY).await;
            let service_b = ServicePeer::start("b", &directory_b, SAME_SID_B_BODY).await;
            let state_file = register_service_a(&home, &service_a);

            let exe = fixture_executable();
            let window_a = WindowProcess::spawn(
                exe,
                &home,
                boot_a,
                sid,
                &directory_a,
                ServiceTarget::Ordinary {
                    endpoint: service_a.endpoint().to_string(),
                },
            )
            .await;
            // B 使用真实 TUI 形态：observer 只上报 sessionID，不带目录。
            // B1→登记 A 变体把真实 `--server` 指向 A 的 endpoint；生产候选选择必须
            // 按实际连接/登记代际解析到登记服务 A，而不是漂移到独立服务 B。
            let b1_endpoint = if b1_to_registered_a {
                service_a.endpoint().to_string()
            } else {
                service_b.endpoint().to_string()
            };
            let window_b =
                NoDirectoryWindow::spawn_explicit(exe, &home, boot_b, sid, &b1_endpoint).await;
            window_a.wait_registration(&home).await;
            window_b.wait_registration(&home).await;

            let pid_a = window_a.pid();
            let pid_b = window_b.pid();
            let representative_directory = directory_a.clone();
            let representative_session_id = sid.to_string();
            let process_fact: LiveProcessFact = Arc::new(|pid: u32| production_process_fact(pid));
            let f = Fixture::live(
                temp,
                DiscoveryInput {
                    state_file,
                    home: home.clone(),
                },
                process_fact,
                move |_project| {
                    // 生产 dedup_sessions 同口径：legacy source 只留窗口 A 的代表卡。
                    // B 的目录/pid/身份只能来自真实 observer，不能由本卡克隆。
                    vec![session_with_pid(
                        &representative_session_id,
                        AgentType::OpenCode,
                        Path::new(&representative_directory),
                        pid_a,
                    )]
                },
            );

            let (card_a, card_b) =
                sessions_until_two_same_sid_windows(&f, &home, sid, pid_a, pid_b).await;
            assert_eq!(
                card_a["pid"].as_u64(),
                Some(u64::from(pid_a)),
                "窗口 A 卡必须带 A 的 pid：{card_a}"
            );
            assert_eq!(
                card_b["pid"].as_u64(),
                Some(u64::from(pid_b)),
                "窗口 B 卡必须带 B 的 pid：{card_b}"
            );
            assert_eq!(
                card_a["projectPath"].as_str(),
                Some(directory_a.as_str()),
                "窗口 A 卡必须用 observer A 的绝对目录：{card_a}"
            );
            assert_eq!(
                card_b["projectPath"].as_str(),
                Some(""),
                "无目录观测的 B 卡必须如实上报空 projectPath，不得克隆 legacy A 卡：{card_b}"
            );
            let identity_a = card_a["windowIdentity"]
                .as_str()
                .unwrap_or_else(|| panic!("窗口 A 卡必须带 windowIdentity：{card_a}"))
                .to_string();
            let identity_b = card_b["windowIdentity"]
                .as_str()
                .unwrap_or_else(|| panic!("窗口 B 卡必须带 windowIdentity：{card_b}"))
                .to_string();
            assert_ne!(
                identity_a, identity_b,
                "同 SID 的两扇窗必须产出不同 windowIdentity"
            );

            Self {
                window_a,
                window_b,
                service_a,
                service_b,
                f,
                home,
                sid: sid.to_string(),
                directory_a,
                directory_b,
                identity_a,
                identity_b,
            }
        }
    }

    /// 轮询真实采集器 + 生产 `GET /sessions`，直到同一 SID 出现两张开窗卡：
    /// 两卡各自带 observer 产出的不同 `windowIdentity`，且 pid 必须是两扇真实窗。
    async fn sessions_until_two_same_sid_windows(
        f: &Fixture,
        home: &Path,
        sid: &str,
        pid_a: u32,
        pid_b: u32,
    ) -> (serde_json::Value, serde_json::Value) {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            collect_once_in_for_tests(home).await;
            let (status, text) = call(
                &f.app,
                opencode_http::req("GET", "/m/api/v1/sessions", Some(COOKIE), None),
            )
            .await;
            assert_eq!(
                status,
                StatusCode::OK,
                "已配对 /sessions 必须 200：{status}: {text}"
            );
            let body = json(&text);
            let cards: Vec<&serde_json::Value> = body
                .get("sessions")
                .and_then(serde_json::Value::as_array)
                .map(|sessions| {
                    sessions
                        .iter()
                        .filter(|session| {
                            session.get("id").and_then(serde_json::Value::as_str) == Some(sid)
                                && session.get("agentType").and_then(serde_json::Value::as_str)
                                    == Some("opencode")
                        })
                        .collect()
                })
                .unwrap_or_default();
            if cards.len() == 2 {
                let card_a = cards.iter().find(|card| {
                    card.get("pid").and_then(serde_json::Value::as_u64) == Some(u64::from(pid_a))
                });
                let card_b = cards.iter().find(|card| {
                    card.get("pid").and_then(serde_json::Value::as_u64) == Some(u64::from(pid_b))
                });
                if let (Some(card_a), Some(card_b)) = (card_a, card_b) {
                    let identity_a = card_a
                        .get("windowIdentity")
                        .and_then(serde_json::Value::as_str);
                    let identity_b = card_b
                        .get("windowIdentity")
                        .and_then(serde_json::Value::as_str);
                    if let (Some(identity_a), Some(identity_b)) = (identity_a, identity_b) {
                        if identity_a != identity_b {
                            return ((*card_a).clone(), (*card_b).clone());
                        }
                    }
                }
            }
            if Instant::now() >= deadline {
                panic!(
                    "同 SID 双窗 /sessions 未在 20s 内返回两个带不同 windowIdentity 的卡：{body}"
                );
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    #[tokio::test]
    async fn live_a_and_b1_windows_read_their_own_services_with_zero_business_writes() {
        let temp = tempfile::tempdir().expect("创建正路径 tempdir");
        let home = temp.path().join("home");
        std::fs::create_dir_all(&home).expect("创建正路径 home");
        let project = temp.path().join("project");
        std::fs::create_dir_all(&project).expect("创建正路径项目目录");
        let project = project.canonicalize().expect("正路径项目目录 realpath");
        let directory = project.to_string_lossy().into_owned();

        // 两套真实回环服务：A = 登记默认；B = B1 显式指认的独立服务。
        let service_a = ServicePeer::start("a", &directory, "来自服务 A 的正文").await;
        let service_b = ServicePeer::start("b", &directory, "来自服务 B 的正文").await;
        let state_file = register_service_a(&home, &service_a);

        let exe = fixture_executable();
        let window_a = WindowProcess::spawn(
            exe,
            &home,
            BOOT_A,
            SERVICE_A_SESSION,
            &directory,
            ServiceTarget::Ordinary {
                endpoint: service_a.endpoint().to_string(),
            },
        )
        .await;
        let window_b = WindowProcess::spawn(
            exe,
            &home,
            BOOT_B,
            SERVICE_B_SESSION,
            &directory,
            ServiceTarget::Explicit {
                endpoint: service_b.endpoint().to_string(),
                session_id: SERVICE_B_SESSION.to_string(),
            },
        )
        .await;
        window_a.wait_registration(&home).await;
        window_b.wait_registration(&home).await;

        let process_fact: LiveProcessFact = Arc::new(|pid: u32| production_process_fact(pid));
        let pid_a = window_a.pid();
        let pid_b = window_b.pid();
        let f = Fixture::live(
            temp,
            DiscoveryInput {
                state_file,
                home: home.clone(),
            },
            process_fact,
            move |project| {
                vec![
                    session_with_pid(SERVICE_A_SESSION, AgentType::OpenCode, project, pid_a),
                    session_with_pid(SERVICE_B_SESSION, AgentType::OpenCode, project, pid_b),
                ]
            },
        );

        let view_a = view_until_ready(&f, &home, SERVICE_A_SESSION).await;
        let view_b = view_until_ready(&f, &home, SERVICE_B_SESSION).await;

        assert_eq!(
            view_a["route"], "opencode_native",
            "普通 A 窗口必须走 Windows 原生只读 view：{view_a}"
        );
        assert_eq!(
            view_b["route"], "opencode_native",
            "B1 显式窗口必须走 Windows 原生只读 view：{view_b}"
        );
        assert_eq!(view_a["sessionId"], SERVICE_A_SESSION);
        assert_eq!(view_b["sessionId"], SERVICE_B_SESSION);
        assert!(
            body_contains(&view_a, "来自服务 A"),
            "A view 必须读到 A 服务的正文：{view_a}"
        );
        assert!(
            body_contains(&view_b, "来自服务 B"),
            "B1 view 必须读到 B 服务的正文：{view_b}"
        );
        assert_ne!(
            view_a["bindingToken"], view_b["bindingToken"],
            "两个服务代际/会话的 bindingToken 不得相同"
        );

        // 每扇窗口只能读自己的服务：反向路径断言比 200 状态码更接近归属事实。
        let paths_a = service_a.paths();
        let paths_b = service_b.paths();
        assert!(
            service_a.requests() > 0 && service_b.requests() > 0,
            "A/B 两套服务都必须被真实读到：A={paths_a:?} B={paths_b:?}"
        );
        assert!(
            paths_a
                .iter()
                .any(|path| path == &format!("GET /api/session/{SERVICE_A_SESSION}/message")),
            "A 服务必须读出 A 会话消息：{paths_a:?}"
        );
        assert!(
            !paths_a.iter().any(|path| path.contains(SERVICE_B_SESSION)),
            "A 服务不得出现 B 会话读：{paths_a:?}"
        );
        assert!(
            paths_b
                .iter()
                .any(|path| path == &format!("GET /api/session/{SERVICE_B_SESSION}/message")),
            "B 服务必须读出 B1 会话消息：{paths_b:?}"
        );
        assert!(
            !paths_b.iter().any(|path| path.contains(SERVICE_A_SESSION)),
            "B 服务不得出现 A 会话读：{paths_b:?}"
        );

        // 观察快照来自真实采集器（health/current 都被读过），不是测试直接写缓存。
        assert!(
            window_a.observer().health_reads() > 0,
            "采集器必须真实读 A 的 /health"
        );
        assert!(
            window_a.observer().current_reads() > 0,
            "采集器必须真实读 A 的 /current"
        );
        assert!(
            window_b.observer().health_reads() > 0,
            "采集器必须真实读 B 的 /health"
        );
        assert!(
            window_b.observer().current_reads() > 0,
            "采集器必须真实读 B 的 /current"
        );

        // 只读：HTTP 侧零非 GET、账本侧零行、动作路径会话解析至少每 view 一次。
        assert_eq!(service_a.writes(), 0, "Windows view 不得向 A 发非 GET 请求");
        assert_eq!(service_b.writes(), 0, "Windows view 不得向 B 发非 GET 请求");
        assert_no_business_writes(&f);
        assert_eq!(f.ordinary_scans(), 0, "Windows view 不得消费显示路径会话源");
        assert!(
            f.fresh_scans() >= 2,
            "两个 view 都必须经动作路径会话源解析（实际 {}）",
            f.fresh_scans()
        );
    }

    #[tokio::test]
    async fn live_explicit_window_pointing_at_a_stays_on_a_and_never_touches_b() {
        let temp = tempfile::tempdir().expect("创建 explicit-to-A tempdir");
        let home = temp.path().join("home");
        std::fs::create_dir_all(&home).expect("创建 explicit-to-A home");
        let project = temp.path().join("project");
        std::fs::create_dir_all(&project).expect("创建 explicit-to-A 项目目录");
        let project = project
            .canonicalize()
            .expect("explicit-to-A 项目目录 realpath");
        let directory = project.to_string_lossy().into_owned();

        let service_a = ServicePeer::start("a", &directory, "来自服务 A 的正文").await;
        let service_b = ServicePeer::start("b", &directory, "来自服务 B 的正文").await;
        let state_file = register_service_a(&home, &service_a);

        // 显式窗口指向登记默认 A：仍只能选 A，不得因 B listener 存在而漂移。
        let window = WindowProcess::spawn(
            fixture_executable(),
            &home,
            BOOT_C,
            SERVICE_C_SESSION,
            &directory,
            ServiceTarget::Explicit {
                endpoint: service_a.endpoint().to_string(),
                session_id: SERVICE_C_SESSION.to_string(),
            },
        )
        .await;
        window.wait_registration(&home).await;

        let pid = window.pid();
        let process_fact: LiveProcessFact = Arc::new(|pid: u32| production_process_fact(pid));
        let f = Fixture::live(
            temp,
            DiscoveryInput {
                state_file,
                home: home.clone(),
            },
            process_fact,
            move |project| {
                vec![session_with_pid(
                    SERVICE_C_SESSION,
                    AgentType::OpenCode,
                    project,
                    pid,
                )]
            },
        );

        let view = view_until_ready(&f, &home, SERVICE_C_SESSION).await;
        assert_eq!(
            view["route"], "opencode_native",
            "显式-to-A 必须走原生只读：{view}"
        );
        assert_eq!(view["sessionId"], SERVICE_C_SESSION);
        assert!(
            body_contains(&view, "来自服务 A"),
            "显式指向 A 的窗口必须仍读 A 服务的正文：{view}"
        );

        let paths_a = service_a.paths();
        assert!(
            paths_a
                .iter()
                .any(|path| path == &format!("GET /api/session/{SERVICE_C_SESSION}/message")),
            "A 服务必须读出显式窗口的会话消息：{paths_a:?}"
        );
        assert!(
            !paths_a.iter().any(|path| path.contains(SERVICE_B_SESSION)),
            "A 服务不得出现 B 会话读：{paths_a:?}"
        );
        assert_eq!(
            service_b.requests(),
            0,
            "显式指向 A 时不得触碰 B 服务：{:?}",
            service_b.paths()
        );
        assert_eq!(service_b.writes(), 0);

        assert_eq!(service_a.writes(), 0, "Windows view 不得向 A 发非 GET 请求");
        assert_no_business_writes(&f);
    }

    /// G1 · 单卡 + 不匹配的窗口身份：view 必须 fail-closed，不得按裸 session id
    /// 降级成功。
    ///
    /// 初始 view 已成功发布窗口身份；随后同一 session 携带一个不在选中窗口上的
    /// opaque `windowIdentity` 再查。端点必须在任何上游读取之前拒绝（409）：
    /// 既不能忽略该参数、按 session_id 命中唯一窗口，也不能把 `windowIdentity`
    /// 当成不影响归属的展示字段。
    #[tokio::test]
    async fn live_view_rejects_mismatched_window_identity_without_upstream_reads() {
        const SERVICE_SESSION: &str = "ses-win-live-identity-mismatch";
        const BOOT: &str = "66666666-6666-4666-8666-666666666666";
        const WRONG_IDENTITY: &str = "opaque-window-not-selected";

        let temp = tempfile::tempdir().expect("创建身份错配 tempdir");
        let home = temp.path().join("home");
        std::fs::create_dir_all(&home).expect("创建身份错配 home");
        let project = temp.path().join("project");
        std::fs::create_dir_all(&project).expect("创建身份错配项目目录");
        let project = project.canonicalize().expect("身份错配项目目录 realpath");
        let directory = project.to_string_lossy().into_owned();

        let service = ServicePeer::start("a", &directory, "身份错配服务的正文").await;
        let state_file = register_service_a(&home, &service);
        let window = WindowProcess::spawn(
            fixture_executable(),
            &home,
            BOOT,
            SERVICE_SESSION,
            &directory,
            ServiceTarget::Ordinary {
                endpoint: service.endpoint().to_string(),
            },
        )
        .await;
        window.wait_registration(&home).await;

        let pid = window.pid();
        let process_fact: LiveProcessFact = Arc::new(|pid: u32| production_process_fact(pid));
        let f = Fixture::live(
            temp,
            DiscoveryInput {
                state_file,
                home: home.clone(),
            },
            process_fact,
            move |project| {
                vec![session_with_pid(
                    SERVICE_SESSION,
                    AgentType::OpenCode,
                    project,
                    pid,
                )]
            },
        );

        let view = view_until_ready(&f, &home, SERVICE_SESSION).await;
        assert_eq!(
            view["route"], "opencode_native",
            "前置：单卡窗口必须能正常走原生只读：{view}"
        );
        assert!(
            body_contains(&view, "身份错配服务的正文"),
            "前置：初始 view 必须已读到窗口自己的服务：{view}"
        );
        let requests_after_success = service.requests();

        let uri = format!(
            "/m/api/v1/opencode/view?session_id={SERVICE_SESSION}&windowIdentity={WRONG_IDENTITY}"
        );
        let (status, text) =
            call(&f.app, opencode_http::req("GET", &uri, Some(COOKIE), None)).await;
        assert_eq!(
            status,
            StatusCode::CONFLICT,
            "窗口身份不匹配必须 409 fail-closed，绝不能按裸 session id 降级：{text}"
        );
        assert!(
            json(&text)["reasonCode"].is_string(),
            "拒绝体必须带受控 reasonCode：{text}"
        );
        assert_eq!(
            service.requests(),
            requests_after_success,
            "身份不匹配的 view 不得发起任何上游请求：{:?}",
            service.paths()
        );
        assert_eq!(
            service.writes(),
            0,
            "身份不匹配的 view 不得向服务发非 GET 请求"
        );
        assert_no_business_writes(&f);
    }

    /// 生产 `/opencode/events` 的最小读取器：按空行切帧，只认 `event: revision`。
    ///
    /// `BodyDataStream::next` 可取消安全，且缓冲留在结构里；因此「限时确认没有
    /// 新修订」的超时取消不会破坏同一条流。
    struct RevisionStream {
        stream: axum::body::BodyDataStream,
        buffer: String,
    }

    impl RevisionStream {
        async fn open(f: &Fixture, session_id: &str, binding_token: &str) -> Self {
            let uri = format!(
                "/m/api/v1/opencode/events?session_id={session_id}&expected_binding_token={binding_token}"
            );
            Self::open_uri(f, session_id, &uri).await
        }

        /// 同 SID 双窗：events 必须携带 `/sessions` 产出的 `windowIdentity`，
        /// 不能只凭 token 区分窗口。
        async fn open_with_identity(
            f: &Fixture,
            session_id: &str,
            identity: &str,
            binding_token: &str,
        ) -> Self {
            let uri = format!(
                "/m/api/v1/opencode/events?session_id={session_id}&expected_binding_token={binding_token}&windowIdentity={identity}"
            );
            Self::open_uri(f, session_id, &uri).await
        }

        async fn open_uri(f: &Fixture, session_id: &str, uri: &str) -> Self {
            let response = f
                .app
                .clone()
                .oneshot(opencode_http::req("GET", uri, Some(COOKIE), None))
                .await
                .expect("调用 Windows 原生 events 路由");
            assert_eq!(
                response.status(),
                StatusCode::OK,
                "Windows 原生 events 必须 200：{session_id}"
            );
            let content_type = response
                .headers()
                .get(header::CONTENT_TYPE)
                .and_then(|value| value.to_str().ok())
                .unwrap_or_default()
                .to_string();
            assert!(
                content_type.starts_with("text/event-stream"),
                "Windows 原生 events 必须返回 SSE：{session_id}: {content_type}"
            );
            Self {
                stream: response.into_body().into_data_stream(),
                buffer: String::new(),
            }
        }

        async fn next_revision(&mut self) -> Result<u64, String> {
            loop {
                while let Some(frame) = self.take_frame() {
                    if let Some(revision) = revision_event(&frame) {
                        return Ok(revision);
                    }
                }
                match self.stream.next().await {
                    Some(Ok(chunk)) => {
                        let text = String::from_utf8_lossy(chunk.as_ref()).replace('\r', "");
                        self.buffer.push_str(&text);
                    }
                    Some(Err(error)) => return Err(format!("读取 SSE 数据帧失败：{error}")),
                    None => return Err("SSE 流在收到修订事件前结束".to_string()),
                }
            }
        }

        fn take_frame(&mut self) -> Option<String> {
            let end = self.buffer.find("\n\n")?;
            let frame = self.buffer[..end].to_string();
            self.buffer.drain(..end + 2);
            Some(frame)
        }
    }

    fn revision_event(frame: &str) -> Option<u64> {
        let mut event = None;
        let mut revision = None;
        for line in frame.lines() {
            if let Some(value) = line.strip_prefix("event:") {
                event = Some(value.trim());
            } else if let Some(value) = line.strip_prefix("data:") {
                revision = value.trim().parse::<u64>().ok();
            }
        }
        if event == Some("revision") {
            revision
        } else {
            None
        }
    }

    async fn await_revision(stream: &mut RevisionStream, context: &str) -> u64 {
        match tokio::time::timeout(Duration::from_secs(20), stream.next_revision()).await {
            Ok(Ok(revision)) => revision,
            Ok(Err(error)) => panic!("{context}：{error}"),
            Err(_) => panic!("{context}：20s 内未收到 revision 事件"),
        }
    }

    async fn wait_event_upstream(service: &ServicePeer, label: &str, at_least: usize) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while service.event_connects() < at_least {
            if Instant::now() >= deadline {
                panic!(
                    "{label} 服务未在 20s 内建立第 {at_least} 条 /api/event 连接（实际 {}）",
                    service.event_connects()
                );
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }

    fn count_event_connects(paths: &[String]) -> usize {
        paths
            .iter()
            .filter(|path| path.as_str() == "GET /api/event")
            .count()
    }

    fn count_message_reads(paths: &[String], session_id: &str) -> usize {
        let target = format!("GET /api/session/{session_id}/message");
        paths
            .iter()
            .filter(|path| path.as_str() == target.as_str())
            .count()
    }

    /// 受控拒绝的 SSE 订阅请求：先断状态码，绝不收集 200 响应体——成功的 events
    /// 响应是无限 SSE 流，收集会让用例永久挂起（失败信息也因此先落在 409 断言上）。
    async fn sse_refusal(f: &Fixture, uri: &str, label: &str) -> serde_json::Value {
        let response = f
            .app
            .clone()
            .oneshot(opencode_http::req("GET", uri, Some(COOKIE), None))
            .await
            .expect("调用受控拒绝的 Windows 原生 events 路由");
        let status = response.status();
        assert_eq!(
            status,
            StatusCode::CONFLICT,
            "SSE 订阅必须 409 受控拒绝（{label}），实际 {status}"
        );
        let bytes = response
            .into_body()
            .collect()
            .await
            .expect("读取 SSE 拒绝体")
            .to_bytes();
        json(&String::from_utf8(bytes.to_vec()).expect("SSE 拒绝体必须是 UTF-8"))
    }

    /// 同 SID 交叉组合（A 的窗口身份 + B 的绑定令牌 / B 的身份 + A 的令牌）：
    /// 身份与令牌必须指向同一扇窗，否则在建立任何上游订阅之前拒绝。
    async fn crossed_sse_refusal(
        f: &Fixture,
        session_id: &str,
        identity: &str,
        token: &str,
        label: &str,
    ) -> serde_json::Value {
        let uri = format!(
            "/m/api/v1/opencode/events?session_id={session_id}&expected_binding_token={token}&windowIdentity={identity}"
        );
        sse_refusal(f, &uri, label).await
    }

    /// 同 SID 无 `windowIdentity`：歧义窗口必须 fail-closed，不得凭 token 任选一窗。
    async fn selectorless_sse_refusal(
        f: &Fixture,
        session_id: &str,
        token: &str,
        label: &str,
    ) -> serde_json::Value {
        let uri = format!(
            "/m/api/v1/opencode/events?session_id={session_id}&expected_binding_token={token}"
        );
        sse_refusal(f, &uri, label).await
    }

    /// 等首轮 view + 首轮事件泵补读都真实读过消息页，再制造断流。
    ///
    /// 这样 B 的重连修订不可能被「首次建连补读」抢先解释，A 的「无新修订」
    /// 窗口也不会落在首轮泵补读尚未完成的时刻。
    async fn wait_message_reads(
        service: &ServicePeer,
        label: &str,
        session_id: &str,
        at_least: usize,
    ) {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let paths = service.paths();
            let reads = count_message_reads(&paths, session_id);
            if reads >= at_least {
                return;
            }
            if Instant::now() >= deadline {
                panic!(
                    "{label} 服务未在 20s 内完成第 {at_least} 次会话消息读（实际 {reads}）：{paths:?}"
                );
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }

    /// G1 events 正路径：A/B 两扇窗口、两个不同绑定，经生产路由订阅修订流；
    /// 断开 B 的上游事件流并让 B 的正式记录增长，重连补读只能影响 B。
    #[tokio::test]
    async fn live_ab_windows_events_reconnect_without_crossing_or_clearing_services() {
        // 场景内身份：观察缓存是**进程级全局 map**，并发的独立 live 用例若复用同一
        // session id / boot，会让彼此窗口在按 session 查观察时互相可见。这里用
        // 场景内常量遮蔽上面的共享 A/B 常量；A = 默认登记服务、B = B1 显式独立
        // 服务的用例语义保持不变，仅身份值改为本场景确定性独有。
        const SERVICE_A_SESSION: &str = "ses-win-live-recovery-a";
        const SERVICE_B_SESSION: &str = "ses-win-live-recovery-b";
        const BOOT_A: &str = "44444444-4444-4444-8444-444444444444";
        const BOOT_B: &str = "55555555-5555-4555-8555-555555555555";

        let temp = tempfile::tempdir().expect("创建 events 正路径 tempdir");
        let home = temp.path().join("home");
        std::fs::create_dir_all(&home).expect("创建 events 正路径 home");
        let project = temp.path().join("project");
        std::fs::create_dir_all(&project).expect("创建 events 正路径项目目录");
        let project = project
            .canonicalize()
            .expect("events 正路径项目目录 realpath");
        let directory = project.to_string_lossy().into_owned();

        let service_a = ServicePeer::start("a", &directory, "来自服务 A 的正文").await;
        let service_b = ServicePeer::start("b", &directory, "来自服务 B 的正文").await;
        let state_file = register_service_a(&home, &service_a);

        let exe = fixture_executable();
        let window_a = WindowProcess::spawn(
            exe,
            &home,
            BOOT_A,
            SERVICE_A_SESSION,
            &directory,
            ServiceTarget::Ordinary {
                endpoint: service_a.endpoint().to_string(),
            },
        )
        .await;
        let window_b = WindowProcess::spawn(
            exe,
            &home,
            BOOT_B,
            SERVICE_B_SESSION,
            &directory,
            ServiceTarget::Explicit {
                endpoint: service_b.endpoint().to_string(),
                session_id: SERVICE_B_SESSION.to_string(),
            },
        )
        .await;
        window_a.wait_registration(&home).await;
        window_b.wait_registration(&home).await;

        let process_fact: LiveProcessFact = Arc::new(|pid: u32| production_process_fact(pid));
        let pid_a = window_a.pid();
        let pid_b = window_b.pid();
        let f = Fixture::live(
            temp,
            DiscoveryInput {
                state_file,
                home: home.clone(),
            },
            process_fact,
            move |project| {
                vec![
                    session_with_pid(SERVICE_A_SESSION, AgentType::OpenCode, project, pid_a),
                    session_with_pid(SERVICE_B_SESSION, AgentType::OpenCode, project, pid_b),
                ]
            },
        );

        // 先发布两张只读视图：events 只接受已发布快照里的绑定令牌。
        let view_a = view_until_ready(&f, &home, SERVICE_A_SESSION).await;
        let view_b = view_until_ready(&f, &home, SERVICE_B_SESSION).await;
        let token_a = view_a["bindingToken"]
            .as_str()
            .expect("A view 必须带 bindingToken")
            .to_string();
        let token_b = view_b["bindingToken"]
            .as_str()
            .expect("B view 必须带 bindingToken")
            .to_string();
        assert_ne!(token_a, token_b, "A/B 必须发布不同绑定");
        assert!(
            body_contains(&view_a, "来自服务 A"),
            "A view 必须读到 A 的正文：{view_a}"
        );
        assert!(
            body_contains(&view_b, "来自服务 B"),
            "B view 必须读到 B 的正文：{view_b}"
        );

        // events 流建立后仍要持续刷新观察快照（15s 新鲜窗），与生产 2s 采集同形。
        let collector = {
            let collector_home = home.clone();
            tokio::spawn(async move {
                loop {
                    collect_once_in_for_tests(&collector_home).await;
                    tokio::time::sleep(Duration::from_millis(500)).await;
                }
            })
        };

        let mut events_a = RevisionStream::open(&f, SERVICE_A_SESSION, &token_a).await;
        let mut events_b = RevisionStream::open(&f, SERVICE_B_SESSION, &token_b).await;
        let rev_a = await_revision(&mut events_a, "A 首修订").await;
        let rev_b = await_revision(&mut events_b, "B 首修订").await;
        assert_eq!(
            Some(rev_a),
            view_a["revision"].as_u64(),
            "A 的首个 revision 必须等于已发布视图修订"
        );
        assert_eq!(
            Some(rev_b),
            view_b["revision"].as_u64(),
            "B 的首个 revision 必须等于已发布视图修订"
        );

        // 两套服务的上游事件流都必须真实建立后再制造断流，避免把「首连尚未发生」
        // 误当成「重连」。
        wait_event_upstream(&service_a, "A", 1).await;
        wait_event_upstream(&service_b, "B", 1).await;
        // 首轮 view + 首轮事件泵补读都已读过消息页，再制造断流。
        wait_message_reads(&service_a, "A", SERVICE_A_SESSION, 2).await;
        wait_message_reads(&service_b, "B", SERVICE_B_SESSION, 2).await;
        // 让首轮建连的回执与响应头落定，避免把「首连尚在握手」错当断流。
        tokio::time::sleep(Duration::from_millis(100)).await;

        // 断开 B 的上游事件流，并在断流期间增长 B 的正式记录：重连建连即补读。
        service_b.disconnect_event_stream();
        service_b.append_user_message(RECONNECTED_MESSAGE_ID, RECONNECTED_BODY);
        wait_event_upstream(&service_b, "B", 2).await;
        let rev_b_reconnected = await_revision(&mut events_b, "B 重连补读修订").await;
        assert!(
            rev_b_reconnected > rev_b,
            "B 重连补读必须推进修订：{rev_b} -> {rev_b_reconnected}"
        );

        // 未受影响的 A：流保持打开，且 B 的断流/重连不得向 A 推送新修订。
        match tokio::time::timeout(Duration::from_secs(2), events_a.next_revision()).await {
            Err(_) => {}
            Ok(Ok(revision)) => {
                panic!("B 的断流重连不得为 A 发布新修订，实际收到 {revision}")
            }
            Ok(Err(error)) => panic!("A 的修订流在 B 断流/重连期间被关闭：{error}"),
        }

        // 重新拉两卡：A 不串 B、不被清空；B 补读到增长后的正式记录。
        let after_a = view_until_ready(&f, &home, SERVICE_A_SESSION).await;
        let after_b = view_until_ready(&f, &home, SERVICE_B_SESSION).await;
        assert_eq!(after_a["route"], "opencode_native");
        assert_eq!(after_b["route"], "opencode_native");
        assert_eq!(after_a["sessionId"], SERVICE_A_SESSION);
        assert_eq!(after_b["sessionId"], SERVICE_B_SESSION);
        assert_eq!(
            after_a["bindingToken"].as_str(),
            Some(token_a.as_str()),
            "A 的绑定不得因 B 断流而变化"
        );
        assert_eq!(
            after_b["bindingToken"].as_str(),
            Some(token_b.as_str()),
            "B 同代际重连不得更换绑定"
        );
        assert!(
            body_contains(&after_a, "来自服务 A"),
            "A 正文不得被 B 的断流/重连清空：{after_a}"
        );
        assert!(
            !body_contains(&after_a, "来自服务 B") && !body_contains(&after_a, RECONNECTED_BODY),
            "A 不得混入 B 的任何正文：{after_a}"
        );
        assert!(
            body_contains(&after_b, "来自服务 B") && body_contains(&after_b, RECONNECTED_BODY),
            "B 必须保留原正文并补读断流期间的新正文：{after_b}"
        );
        assert!(
            !body_contains(&after_b, "来自服务 A"),
            "B 不得混入 A 的正文：{after_b}"
        );
        assert!(
            after_b["revision"]
                .as_u64()
                .is_some_and(|revision| revision >= rev_b_reconnected),
            "B 的已发布修订不得回退：{} < {rev_b_reconnected}",
            after_b["revision"]
        );
        assert_eq!(
            after_a["revision"], view_a["revision"],
            "A 的修订不得因 B 的断流/重连推进"
        );

        // 服务侧事实：A 的上游事件流只建一次；B 发生了真实重连。
        let paths_a = service_a.paths();
        let paths_b = service_b.paths();
        assert_eq!(
            count_event_connects(&paths_a),
            1,
            "A 的上游事件流不得被 B 的断流影响：{paths_a:?}"
        );
        assert!(
            count_event_connects(&paths_b) >= 2,
            "B 必须发生 /api/event 断线重连：{paths_b:?}"
        );
        assert!(
            paths_a
                .iter()
                .any(|path| path == &format!("GET /api/session/{SERVICE_A_SESSION}/message")),
            "A 服务必须读出 A 会话消息：{paths_a:?}"
        );
        assert!(
            !paths_a.iter().any(|path| path.contains(SERVICE_B_SESSION)),
            "A 服务不得出现 B 会话读：{paths_a:?}"
        );
        assert!(
            paths_b
                .iter()
                .any(|path| path == &format!("GET /api/session/{SERVICE_B_SESSION}/message")),
            "B 服务必须读出 B1 会话消息：{paths_b:?}"
        );
        assert!(
            !paths_b.iter().any(|path| path.contains(SERVICE_A_SESSION)),
            "B 服务不得出现 A 会话读：{paths_b:?}"
        );

        // 只读：HTTP 侧零非 GET、账本侧零行、显示路径会话源零消费。
        assert_eq!(service_a.writes(), 0, "events 不得向 A 发非 GET 请求");
        assert_eq!(service_b.writes(), 0, "events 不得向 B 发非 GET 请求");
        assert_no_business_writes(&f);
        assert_eq!(
            f.ordinary_scans(),
            0,
            "Windows events 不得消费显示路径会话源"
        );

        collector.abort();
        let _ = collector.await;
    }

    /// 同 SID、不同 PID/boot/服务/目录：`/sessions` 必须由真实 observer 投影出
    /// 两扇窗（A 带观察目录、B 只有 sessionID），并给出两个不同 `windowIdentity`；
    /// 现有 view 路由显式选择各窗后必须各读各的服务正文，互不串路、零非 GET。
    #[tokio::test]
    async fn live_same_sid_two_windows_read_their_own_services_without_crossing() {
        let scenario = SameSidScenario::start(
            "ses-win-live-same-sid-selector",
            "77777777-7777-4777-8777-777777777777",
            "88888888-8888-4888-8888-888888888888",
        )
        .await;

        assert!(
            scenario.window_a.observer().health_reads() > 0
                && scenario.window_a.observer().current_reads() > 0,
            "采集器必须真实读窗口 A 的 /health 与 /current"
        );
        assert!(
            scenario.window_b.observer().health_reads() > 0
                && scenario.window_b.observer().current_reads() > 0,
            "采集器必须真实读窗口 B 的 /health 与 /current（无目录形态）"
        );

        // 双窗预取并行，先确认两扇窗均读取过各自的会话记录。
        let prefetch_path = format!("GET /api/session/{}", scenario.sid);
        let deadline = Instant::now() + Duration::from_secs(20);
        while !scenario.service_a.paths().contains(&prefetch_path)
            || !scenario.service_b.paths().contains(&prefetch_path)
        {
            assert!(
                Instant::now() < deadline,
                "双窗预拉未完成：A={:?}, B={:?}",
                scenario.service_a.paths(),
                scenario.service_b.paths()
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let requests_a_before = scenario.service_a.requests();
        let requests_b_before = scenario.service_b.requests();

        let view_a = view_until_ready_with_identity(
            &scenario.f,
            &scenario.home,
            &scenario.sid,
            &scenario.identity_a,
        )
        .await;
        assert_eq!(
            view_a["route"], "opencode_native",
            "显式选择 A 窗口必须走 Windows 原生只读 view：{view_a}"
        );
        assert_eq!(
            view_a["sessionId"].as_str(),
            Some(scenario.sid.as_str()),
            "A view 必须仍是同 SID 会话：{view_a}"
        );
        assert_eq!(
            view_a["directory"].as_str(),
            Some(scenario.directory_a.as_str()),
            "A view 必须锁定 observer A 的目录：{view_a}"
        );
        assert!(
            body_contains(&view_a, SAME_SID_A_BODY),
            "A view 必须读到 A 服务的独立正文：{view_a}"
        );
        assert!(
            !body_contains(&view_a, SAME_SID_B_BODY),
            "A view 不得混入 B 服务的正文：{view_a}"
        );
        assert_eq!(
            scenario.service_b.requests(),
            requests_b_before,
            "显式选择 A 窗口的 view 不得触碰 B 服务：{:?}",
            scenario.service_b.paths()
        );
        assert!(
            scenario.service_a.requests() > requests_a_before,
            "显式选择 A 窗口的 view 必须真实读 A 服务：{:?}",
            scenario.service_a.paths()
        );

        let requests_a_after = scenario.service_a.requests();
        let view_b = view_until_ready_with_identity(
            &scenario.f,
            &scenario.home,
            &scenario.sid,
            &scenario.identity_b,
        )
        .await;
        assert_eq!(
            view_b["route"], "opencode_native",
            "显式选择 B 窗口必须走 Windows 原生只读 view：{view_b}"
        );
        assert_eq!(
            view_b["sessionId"].as_str(),
            Some(scenario.sid.as_str()),
            "B view 必须仍是同 SID 会话：{view_b}"
        );
        assert_eq!(
            view_b["directory"].as_str(),
            Some(scenario.directory_b.as_str()),
            "B 的 /current 不带目录时，必须从已核验服务记录锁定 B 目录：{view_b}"
        );
        assert!(
            body_contains(&view_b, SAME_SID_B_BODY),
            "B view 必须读到 B 服务的独立正文：{view_b}"
        );
        assert!(
            !body_contains(&view_b, SAME_SID_A_BODY),
            "B view 不得混入 A 服务的正文：{view_b}"
        );
        assert_eq!(
            scenario.service_a.requests(),
            requests_a_after,
            "显式选择 B 窗口的 view 不得触碰 A 服务：{:?}",
            scenario.service_a.paths()
        );
        assert!(
            scenario.service_b.requests() > requests_b_before,
            "显式选择 B 窗口的 view 必须真实读 B 服务：{:?}",
            scenario.service_b.paths()
        );
        assert_ne!(
            view_a["bindingToken"], view_b["bindingToken"],
            "同 SID 但不同服务/目录的窗口不得共用绑定"
        );

        let expected_message_path = format!("GET /api/session/{}/message", scenario.sid);
        for (label, service) in [("A", &scenario.service_a), ("B", &scenario.service_b)] {
            assert!(
                service
                    .paths()
                    .iter()
                    .any(|path| path == &expected_message_path),
                "{label} 服务必须被读到本会话消息页：{:?}",
                service.paths()
            );
            assert_eq!(service.writes(), 0, "{label} 服务不得收到非 GET 请求");
        }
        assert_no_business_writes(&scenario.f);
    }

    /// 显式重选预览必须按真实窗口归属返回候选，且不得产生业务写。
    #[tokio::test]
    async fn windows_reselect_preview_selects_each_window_without_business_writes() {
        let scenario = SameSidScenario::start(
            "ses-win-reselect-preview",
            "11111111-1111-4111-8111-111111111111",
            "22222222-2222-4222-8222-222222222222",
        )
        .await;
        let mut replies = Vec::new();
        for identity in [&scenario.identity_a, &scenario.identity_b] {
            let uri = format!(
                "/m/api/v1/opencode/route/preview?sessionId={}&windowIdentity={identity}",
                scenario.sid
            );
            replies.push(
                call(
                    &scenario.f.app,
                    super::request("GET", &uri, Some(COOKIE), None),
                )
                .await,
            );
        }
        assert_eq!(scenario.service_a.writes(), 0);
        assert_eq!(scenario.service_b.writes(), 0);
        assert_no_business_writes(&scenario.f);
        for (status, body) in &replies {
            assert_eq!(*status, StatusCode::OK, "窗口重选预览必须成功：{body}");
        }
        let a = json(&replies[0].1);
        let b = json(&replies[1].1);
        assert_eq!(a["candidate"]["directory"], scenario.directory_a);
        assert_eq!(b["candidate"]["directory"], scenario.directory_b);
        assert_ne!(
            a["candidate"]["bindingToken"],
            b["candidate"]["bindingToken"]
        );
        for candidate in [&a, &b] {
            assert!(candidate["previewToken"]
                .as_str()
                .is_some_and(|s| !s.is_empty()));
        }
    }

    /// G1 只读归属：同 SID 的 A（登记）与 B1（独立 `--server`）两扇窗，各自的
    /// 模型正文、工具入参与结果、待审批、题卡必须只来自自己的服务；跨服务零
    /// 混入、零认领、零非 GET。
    #[tokio::test]
    async fn windows_readonly_same_sid_four_content_kinds_stay_with_their_own_services() {
        let scenario = SameSidScenario::start(
            "ses-win-live-readonly-four-kinds",
            "1a1a1a1a-1a1a-4a1a-8a1a-1a1a1a1a1a1a",
            "2b2b2b2b-2b2b-4b2b-8b2b-2b2b2b2b2b2b",
        )
        .await;
        let markers_a = seed_service_content(&scenario.service_a, &scenario.sid, "a");
        let markers_b = seed_service_content(&scenario.service_b, &scenario.sid, "b");

        let requests_a_before = scenario.service_a.requests();
        let requests_b_before = scenario.service_b.requests();

        let view_a = view_until_ready_with_identity(
            &scenario.f,
            &scenario.home,
            &scenario.sid,
            &scenario.identity_a,
        )
        .await;
        assert_eq!(
            view_a["route"], "opencode_native",
            "A 窗口必须走 Windows 原生只读 view：{view_a}"
        );
        assert_eq!(
            view_a["serviceId"].as_str(),
            Some(SERVICE_A_ID),
            "A 窗口必须使用登记服务代际：{view_a}"
        );
        assert_service_content(&view_a, &markers_a, "A");
        assert_absent_markers(&view_a, &markers_b, "A");
        assert!(
            body_contains(&view_a, SAME_SID_A_BODY),
            "A view 必须保留本服务用户正文：{view_a}"
        );
        assert!(
            !view_json_text(&view_a).contains(SAME_SID_B_BODY),
            "A view 不得混入 B 服务的用户正文：{view_a}"
        );
        assert!(
            scenario.service_a.requests() > requests_a_before,
            "读 A 窗口必须真实访问 A 服务：{:?}",
            scenario.service_a.paths()
        );
        assert_eq!(
            scenario.service_b.requests(),
            requests_b_before,
            "读 A 窗口不得触碰 B 服务：{:?}",
            scenario.service_b.paths()
        );

        let requests_a_after_a = scenario.service_a.requests();
        let view_b = view_until_ready_with_identity(
            &scenario.f,
            &scenario.home,
            &scenario.sid,
            &scenario.identity_b,
        )
        .await;
        assert_service_content(&view_b, &markers_b, "B1");
        assert_absent_markers(&view_b, &markers_a, "B1");
        assert!(
            view_b["serviceId"]
                .as_str()
                .is_some_and(|service_id| service_id.starts_with("explicit:")),
            "B1 独立服务必须按显式代际解析，不得冒充登记服务：{view_b}"
        );
        assert!(
            body_contains(&view_b, SAME_SID_B_BODY),
            "B1 view 必须保留本服务用户正文：{view_b}"
        );
        assert!(
            !view_json_text(&view_b).contains(SAME_SID_A_BODY),
            "B1 view 不得混入 A 服务的用户正文：{view_b}"
        );
        assert_eq!(
            scenario.service_a.requests(),
            requests_a_after_a,
            "读 B1 窗口不得触碰 A 服务：{:?}",
            scenario.service_a.paths()
        );
        assert!(
            scenario.service_b.requests() > requests_b_before,
            "读 B1 窗口必须真实访问 B 服务：{:?}",
            scenario.service_b.paths()
        );

        let message_path = format!("GET /api/session/{}/message", scenario.sid);
        let form_path = format!("GET /api/session/{}/form", scenario.sid);
        let permission_path = format!("GET /api/session/{}/permission", scenario.sid);
        for (label, service) in [("A", &scenario.service_a), ("B1", &scenario.service_b)] {
            let paths = service.paths();
            assert!(
                paths.iter().any(|path| path == &message_path),
                "{label} 服务必须被读到本会话消息页：{paths:?}"
            );
            assert!(
                paths.iter().any(|path| path == &form_path),
                "{label} 服务必须被读到本会话题卡列表：{paths:?}"
            );
            assert!(
                paths.iter().any(|path| path == &permission_path),
                "{label} 服务必须被读到本会话审批列表：{paths:?}"
            );
            assert_eq!(service.writes(), 0, "{label} 服务不得收到任何非 GET 请求");
        }
        assert_eq!(
            scenario.f.count_rows("opencode_native_claims"),
            0,
            "Windows 只读读取不得认领任何动作"
        );
        assert_no_business_writes(&scenario.f);
    }

    /// G1 B1→登记 A：B1 窗口的 `--server` 指向登记服务 A，必须解析到登记服务
    /// 代际并读出 A 的四类内容；同 SID 的独立服务 B 即使存在也必须零请求。
    #[tokio::test]
    async fn windows_readonly_same_sid_b1_to_registered_a_reads_a_without_touching_b() {
        let scenario = SameSidScenario::start_with_b1_target(
            "ses-win-live-readonly-b1-to-a",
            "3c3c3c3c-3c3c-4c3c-8c3c-3c3c3c3c3c3c",
            "4d4d4d4d-4d4d-4d4d-8d4d-4d4d4d4d4d4d",
            true,
        )
        .await;
        let markers_a = seed_service_content(&scenario.service_a, &scenario.sid, "a");
        let markers_b = seed_service_content(&scenario.service_b, &scenario.sid, "b");

        let view_a = view_until_ready_with_identity(
            &scenario.f,
            &scenario.home,
            &scenario.sid,
            &scenario.identity_a,
        )
        .await;
        assert_service_content(&view_a, &markers_a, "A");
        assert_absent_markers(&view_a, &markers_b, "A");

        let view_b = view_until_ready_with_identity(
            &scenario.f,
            &scenario.home,
            &scenario.sid,
            &scenario.identity_b,
        )
        .await;
        assert_eq!(
            view_b["route"], "opencode_native",
            "B1→A 窗口必须走 Windows 原生只读 view：{view_b}"
        );
        assert_eq!(
            view_b["serviceId"].as_str(),
            Some(SERVICE_A_ID),
            "B1 指向登记 A 必须解析到登记服务代际，而不是显式别名：{view_b}"
        );
        assert_eq!(
            view_b["directory"].as_str(),
            Some(scenario.directory_a.as_str()),
            "无目录观察的 B1 窗口必须从登记服务 A 的正式记录锁定目录：{view_b}"
        );
        assert_service_content(&view_b, &markers_a, "B1→A");
        assert_absent_markers(&view_b, &markers_b, "B1→A");
        assert_ne!(
            view_a["bindingToken"], view_b["bindingToken"],
            "同 SID 两扇窗的绑定必须按窗口身份区分"
        );
        assert_eq!(
            scenario.service_b.requests(),
            0,
            "B1 指向登记 A 时不得触碰独立服务 B：{:?}",
            scenario.service_b.paths()
        );
        assert_eq!(scenario.service_b.writes(), 0);
        assert!(
            scenario.service_a.requests() > 0,
            "B1→A 必须真实读登记服务 A：{:?}",
            scenario.service_a.paths()
        );
        assert_eq!(
            scenario.service_a.writes(),
            0,
            "B1→A 只读，不得发非 GET 请求"
        );
        assert_eq!(
            scenario.f.count_rows("opencode_native_claims"),
            0,
            "Windows 只读读取不得认领任何动作"
        );
        assert_no_business_writes(&scenario.f);
    }

    /// G1 断流隔离：B 的上游 `/api/event` 断开期间，B 增长模型正文、工具结果、
    /// 审批和题卡；重连后只推进 B，A 的流、修订、补读与内容都不受影响。
    #[tokio::test]
    async fn windows_readonly_same_sid_disconnect_keeps_content_with_its_service() {
        let scenario = SameSidScenario::start(
            "ses-win-live-readonly-disconnect",
            "5e5e5e5e-5e5e-4e5e-8e5e-5e5e5e5e5e5e",
            "6f6f6f6f-6f6f-4f6f-8f6f-6f6f6f6f6f6f",
        )
        .await;
        let markers_a = seed_service_content(&scenario.service_a, &scenario.sid, "a");
        let markers_b = seed_service_content(&scenario.service_b, &scenario.sid, "b");

        let view_a = view_until_ready_with_identity(
            &scenario.f,
            &scenario.home,
            &scenario.sid,
            &scenario.identity_a,
        )
        .await;
        let view_b = view_until_ready_with_identity(
            &scenario.f,
            &scenario.home,
            &scenario.sid,
            &scenario.identity_b,
        )
        .await;
        assert_service_content(&view_a, &markers_a, "A");
        assert_absent_markers(&view_a, &markers_b, "A");
        assert_service_content(&view_b, &markers_b, "B1");
        assert_absent_markers(&view_b, &markers_a, "B1");
        let token_a = view_a["bindingToken"]
            .as_str()
            .expect("A view 必须带 bindingToken")
            .to_string();
        let token_b = view_b["bindingToken"]
            .as_str()
            .expect("B1 view 必须带 bindingToken")
            .to_string();
        assert_ne!(token_a, token_b, "同 SID 两扇窗必须发布不同绑定");

        // events 流建立后仍要持续刷新观察快照（15s 新鲜窗），与生产 2s 采集同形。
        let collector = {
            let collector_home = scenario.home.clone();
            tokio::spawn(async move {
                loop {
                    collect_once_in_for_tests(&collector_home).await;
                    tokio::time::sleep(Duration::from_millis(500)).await;
                }
            })
        };

        let mut events_a = RevisionStream::open_with_identity(
            &scenario.f,
            &scenario.sid,
            &scenario.identity_a,
            &token_a,
        )
        .await;
        let mut events_b = RevisionStream::open_with_identity(
            &scenario.f,
            &scenario.sid,
            &scenario.identity_b,
            &token_b,
        )
        .await;
        let rev_a = await_revision(&mut events_a, "同 SID A 首修订").await;
        let rev_b = await_revision(&mut events_b, "同 SID B 首修订").await;
        assert_eq!(
            Some(rev_a),
            view_a["revision"].as_u64(),
            "A 的首个 revision 必须等于 A 已发布视图修订"
        );
        assert_eq!(
            Some(rev_b),
            view_b["revision"].as_u64(),
            "B 的首个 revision 必须等于 B 已发布视图修订"
        );

        wait_event_upstream(&scenario.service_a, "同 SID A", 1).await;
        wait_event_upstream(&scenario.service_b, "同 SID B", 1).await;
        wait_message_reads(&scenario.service_a, "同 SID A", &scenario.sid, 2).await;
        wait_message_reads(&scenario.service_b, "同 SID B", &scenario.sid, 2).await;
        let a_reads_before = count_message_reads(&scenario.service_a.paths(), &scenario.sid);

        // 只断开 B 的上游事件流，并在断流期间增长 B 的四类内容。
        scenario.service_b.disconnect_event_stream();
        scenario.service_b.append_assistant_turn(
            "msg-b-after-disconnect-7d21",
            "B 断流后模型正文-after-disconnect-7d21",
            "call-b-after-disconnect-7d21",
            "bash",
            serde_json::json!({ "command": "echo b-tool-input-after-disconnect-7d21" }),
            "B 断流后工具结果-after-disconnect-7d21",
        );
        scenario.service_b.add_permission_request(
            "per-b-after-disconnect-7d21",
            &scenario.sid,
            "bash",
            "b-after-disconnect-7d21.txt",
        );
        scenario.service_b.add_form(
            "form-b-after-disconnect-7d21",
            &scenario.sid,
            "B 断流后题卡-after-disconnect-7d21",
            "q0",
            "B 断流后题目-after-disconnect-7d21",
            "b-after-yes-7d21",
            "B 断流后选项-7d21",
        );

        wait_event_upstream(&scenario.service_b, "同 SID B", 2).await;
        let rev_b_reconnected = await_revision(&mut events_b, "同 SID B 重连补读修订").await;
        assert!(
            rev_b_reconnected > rev_b,
            "B 重连补读必须推进 B 的修订：{rev_b} -> {rev_b_reconnected}"
        );

        // 未受影响的 A：流保持打开，且 B 的断流/重连不得为 A 发布新修订或触发补读。
        match tokio::time::timeout(Duration::from_secs(2), events_a.next_revision()).await {
            Err(_) => {}
            Ok(Ok(revision)) => {
                panic!("B 的同 SID 断流重连不得为 A 发布新修订，实际收到 {revision}")
            }
            Ok(Err(error)) => panic!("A 的修订流在 B 断流/重连期间被关闭：{error}"),
        }
        assert_eq!(
            count_message_reads(&scenario.service_a.paths(), &scenario.sid),
            a_reads_before,
            "B 的断流重连不得触发 A 的补读：{:?}",
            scenario.service_a.paths()
        );

        // 重新拉两窗视图：A 不串 B、不被清空；B 补读到断流期间增长的四类内容。
        let after_a = view_until_ready_with_identity(
            &scenario.f,
            &scenario.home,
            &scenario.sid,
            &scenario.identity_a,
        )
        .await;
        let after_b = view_until_ready_with_identity(
            &scenario.f,
            &scenario.home,
            &scenario.sid,
            &scenario.identity_b,
        )
        .await;
        assert_eq!(
            after_a["bindingToken"].as_str(),
            Some(token_a.as_str()),
            "A 的绑定不得因 B 的断流/重连而变化"
        );
        assert_eq!(
            after_b["bindingToken"].as_str(),
            Some(token_b.as_str()),
            "B 同代际重连不得更换绑定"
        );
        assert_eq!(
            after_a["revision"], view_a["revision"],
            "A 的修订不得因 B 的断流/重连推进"
        );
        assert!(
            after_b["revision"]
                .as_u64()
                .is_some_and(|revision| revision >= rev_b_reconnected),
            "B 的已发布修订不得回退：{} < {rev_b_reconnected}",
            after_b["revision"]
        );
        assert_service_content(&after_a, &markers_a, "A");
        assert_absent_markers(&after_a, &markers_b, "A");
        assert!(
            !view_json_text(&after_a).contains("after-disconnect-7d21"),
            "A 不得出现 B 断流期间新增的任何内容：{after_a}"
        );
        assert_service_content(&after_b, &markers_b, "B1");
        assert_absent_markers(&after_b, &markers_a, "B1");
        assert!(
            message_contains(
                &after_b,
                "assistant",
                "B 断流后模型正文-after-disconnect-7d21"
            ),
            "B 补读必须含断流期间的模型正文：{after_b}"
        );
        assert!(
            tool_call_args_contain(&after_b, "b-tool-input-after-disconnect-7d21"),
            "B 补读必须含断流期间的工具入参：{after_b}"
        );
        assert!(
            message_contains(
                &after_b,
                "tool-result",
                "B 断流后工具结果-after-disconnect-7d21"
            ),
            "B 补读必须含断流期间的工具结果：{after_b}"
        );
        assert!(
            pending_item(&after_b, "permission", "per-b-after-disconnect-7d21").is_some(),
            "B 补读必须含断流期间新增的审批：{after_b}"
        );
        assert!(
            pending_item(&after_b, "form", "form-b-after-disconnect-7d21").is_some(),
            "B 补读必须含断流期间新增的题卡：{after_b}"
        );

        // 服务侧事实：A 的上游事件流只建一次；B 发生真实重连；两侧都只读。
        assert_eq!(
            count_event_connects(&scenario.service_a.paths()),
            1,
            "A 的上游事件流不得被 B 的同 SID 断流影响：{:?}",
            scenario.service_a.paths()
        );
        assert!(
            count_event_connects(&scenario.service_b.paths()) >= 2,
            "B 必须发生 /api/event 断线重连：{:?}",
            scenario.service_b.paths()
        );
        assert_eq!(
            scenario.service_a.writes(),
            0,
            "同 SID 断流用例不得向 A 发非 GET 请求"
        );
        assert_eq!(
            scenario.service_b.writes(),
            0,
            "同 SID 断流用例不得向 B 发非 GET 请求"
        );
        assert_eq!(
            scenario.f.count_rows("opencode_native_claims"),
            0,
            "Windows 只读读取不得认领任何动作"
        );
        assert_no_business_writes(&scenario.f);

        collector.abort();
        let _ = collector.await;
    }

    /// 同 SID 双窗在场时，不带 `windowIdentity` 的 view 必须 fail-closed，不能按
    /// legacy 代表卡任选一扇窗（否则 A/B 内容会被随机串读）。
    #[tokio::test]
    async fn live_same_sid_view_without_window_selector_refuses_instead_of_picking_one() {
        let scenario = SameSidScenario::start(
            "ses-win-live-same-sid-no-selector",
            "99999999-9999-4999-8999-999999999999",
            "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa",
        )
        .await;

        let paths_a_before = scenario.service_a.paths().len();
        let paths_b_before = scenario.service_b.paths().len();

        let (status, text) = call(&scenario.f.app, view_request(&scenario.sid)).await;
        assert_eq!(
            status,
            StatusCode::CONFLICT,
            "同 SID 双窗且未指定 windowIdentity 时必须 409 fail-closed，不能任选一窗：{text}"
        );
        let body = json(&text);
        assert_eq!(
            body["reasonCode"], "OC_RUNTIME_UNVERIFIED",
            "必须命中窗口唯一性观察门：{text}"
        );
        let new_paths_a = scenario.service_a.paths();
        let new_paths_a = &new_paths_a[paths_a_before..];
        let new_paths_b = scenario.service_b.paths();
        let new_paths_b = &new_paths_b[paths_b_before..];
        assert!(
            new_paths_a.iter().all(|p| p == "GET /api/info"),
            "无 selector 的拒绝不得发起 A 业务读取：{new_paths_a:?}"
        );
        assert!(
            new_paths_b.iter().all(|p| p == "GET /api/info"),
            "无 selector 的拒绝不得发起 B 业务读取（仅允许 /sessions 异步预拉的 GET /api/info 探针）：{new_paths_b:?}"
        );
        assert_eq!(scenario.service_a.writes(), 0);
        assert_eq!(scenario.service_b.writes(), 0);
        assert_no_business_writes(&scenario.f);
        assert!(
            scenario.f.fresh_scans() > 0,
            "无 selector 路径应先经动作路径会话解析（fresh_session_source）"
        );
    }

    /// 等真实采集器把指定窗口 pid 投影成带 `windowIdentity` 的看板卡。
    ///
    /// 与 [`sessions_until_two_same_sid_windows`] 的区别：这里不要求两张卡同 SID，
    /// 只按真实窗口 pid 核对每扇窗都已上板（用于 A/B1 不同会话的失效场景）。
    async fn sessions_until_window_cards(
        f: &Fixture,
        home: &Path,
        expected_pids: &[u32],
    ) -> Vec<serde_json::Value> {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            collect_once_in_for_tests(home).await;
            let (status, text) = call(
                &f.app,
                opencode_http::req("GET", "/m/api/v1/sessions", Some(COOKIE), None),
            )
            .await;
            assert_eq!(
                status,
                StatusCode::OK,
                "已配对 /sessions 必须 200：{status}: {text}"
            );
            let body = json(&text);
            let cards: Vec<serde_json::Value> = body
                .get("sessions")
                .and_then(serde_json::Value::as_array)
                .map(|sessions| {
                    sessions
                        .iter()
                        .filter(|session| {
                            session.get("agentType").and_then(serde_json::Value::as_str)
                                == Some("opencode")
                        })
                        .cloned()
                        .collect()
                })
                .unwrap_or_default();
            if expected_pids.iter().all(|pid| {
                cards.iter().any(|card| {
                    card.get("pid").and_then(serde_json::Value::as_u64) == Some(u64::from(*pid))
                        && card
                            .get("windowIdentity")
                            .is_some_and(|value| value.is_string())
                })
            }) {
                return cards;
            }
            if Instant::now() >= deadline {
                panic!(
                    "窗口 pid {expected_pids:?} 未在 20s 内全部投影成带 windowIdentity 的看板卡：{body}"
                );
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    fn window_identity_of(cards: &[serde_json::Value], pid: u32) -> String {
        cards
            .iter()
            .find(|card| {
                card.get("pid").and_then(serde_json::Value::as_u64) == Some(u64::from(pid))
            })
            .and_then(|card| card.get("windowIdentity"))
            .and_then(serde_json::Value::as_str)
            .unwrap_or_else(|| panic!("pid {pid} 的窗口卡必须带 windowIdentity：{cards:?}"))
            .to_string()
    }

    fn registration_path(home: &Path, pid: u32) -> PathBuf {
        home.join(".tuvis/opencode-tui").join(format!("{pid}.json"))
    }

    fn remove_registration(home: &Path, pid: u32) {
        std::fs::remove_file(registration_path(home, pid))
            .unwrap_or_else(|error| panic!("删除 pid {pid} 的插件登记失败：{error}"));
    }

    /// 同 PID 插件 reload：登记文件换 boot，但 observer 仍是旧 boot（采集器应拒绝
    /// 吸收旧观察，不得用旧窗口身份继续出卡/读数）。
    fn rewrite_registration_boot(home: &Path, pid: u32, boot: &str) {
        let path = registration_path(home, pid);
        let bytes = std::fs::read(&path)
            .unwrap_or_else(|error| panic!("读取 pid {pid} 的插件登记失败：{error}"));
        let mut value: serde_json::Value = serde_json::from_slice(&bytes)
            .unwrap_or_else(|error| panic!("解析 pid {pid} 的插件登记失败：{error}"));
        value["boot"] = serde_json::Value::String(boot.to_string());
        std::fs::write(
            &path,
            serde_json::to_vec(&value).expect("序列化改写后的插件登记"),
        )
        .unwrap_or_else(|error| panic!("改写 pid {pid} 的插件登记失败：{error}"));
    }

    async fn sessions_snapshot(f: &Fixture) -> serde_json::Value {
        let (status, text) = call(
            &f.app,
            opencode_http::req("GET", "/m/api/v1/sessions", Some(COOKIE), None),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "已配对 /sessions 必须 200：{text}");
        json(&text)
    }

    fn opencode_cards(snapshot: &serde_json::Value, sid: &str) -> Vec<serde_json::Value> {
        snapshot
            .get("sessions")
            .and_then(serde_json::Value::as_array)
            .map(|sessions| {
                sessions
                    .iter()
                    .filter(|session| {
                        session.get("agentType").and_then(serde_json::Value::as_str)
                            == Some("opencode")
                            && session.get("id").and_then(serde_json::Value::as_str) == Some(sid)
                    })
                    .cloned()
                    .collect()
            })
            .unwrap_or_default()
    }

    /// G1 · 旧扫描仍带 A 卡：A 的插件登记删除后，旧扫描里的 OpenCode 卡不得以
    /// 「裸 SID」（无 `windowIdentity`）重新上板。
    ///
    /// 真实采集器仍能看到窗口 B（不同 SID），但 A 已失去当前登记；看板只允许出现
    /// 由新鲜窗口观察投影出的卡。随后用 A 曾经的 `windowIdentity` 拉详情必须在任何
    /// 默认服务读取前拒绝；B 仍可正常读取自己的服务。
    #[tokio::test]
    async fn live_invalidated_a_legacy_card_does_not_return_as_bare_sid() {
        const SID_A: &str = "ses-win-live-stale-a";
        const SID_B: &str = "ses-win-live-stale-b";
        const BOOT_A: &str = "d1d1d1d1-d1d1-41d1-81d1-d1d1d1d1d1d1";
        const BOOT_B: &str = "d2d2d2d2-d2d2-42d2-82d2-d2d2d2d2d2d2";

        let temp = tempfile::tempdir().expect("创建 A 失效 tempdir");
        let home = temp.path().join("home");
        std::fs::create_dir_all(&home).expect("创建 A 失效 home");
        let project = temp.path().join("project");
        std::fs::create_dir_all(&project).expect("创建 A 失效项目目录");
        let project = project.canonicalize().expect("A 失效项目目录 realpath");
        let directory = project.to_string_lossy().into_owned();

        let service_a = ServicePeer::start("a", &directory, "来自失效 A 服务的正文").await;
        let service_b = ServicePeer::start("b", &directory, "来自仍有效 B 服务的正文").await;
        let state_file = register_service_a(&home, &service_a);

        let exe = fixture_executable();
        let window_a = WindowProcess::spawn(
            exe,
            &home,
            BOOT_A,
            SID_A,
            &directory,
            ServiceTarget::Ordinary {
                endpoint: service_a.endpoint().to_string(),
            },
        )
        .await;
        let window_b = WindowProcess::spawn(
            exe,
            &home,
            BOOT_B,
            SID_B,
            &directory,
            ServiceTarget::Explicit {
                endpoint: service_b.endpoint().to_string(),
                session_id: SID_B.to_string(),
            },
        )
        .await;
        window_a.wait_registration(&home).await;
        window_b.wait_registration(&home).await;

        let pid_a = window_a.pid();
        let pid_b = window_b.pid();
        let process_fact: LiveProcessFact = Arc::new(|pid: u32| production_process_fact(pid));
        let f = Fixture::live(
            temp,
            DiscoveryInput {
                state_file,
                home: home.clone(),
            },
            process_fact,
            move |project| {
                // 旧扫描的代表卡集合冻结在 A/B 均在场时：A 失效后本轮仍返回 A 卡，
                // 用来证明裸 SID 不能借道旧扫描回流。
                vec![
                    session_with_pid(SID_A, AgentType::OpenCode, project, pid_a),
                    session_with_pid(SID_B, AgentType::OpenCode, project, pid_b),
                ]
            },
        );

        let baseline = sessions_until_window_cards(&f, &home, &[pid_a, pid_b]).await;
        let identity_a = window_identity_of(&baseline, pid_a);
        let identity_b = window_identity_of(&baseline, pid_b);

        let stale_a = f.freeze_old_representative(SID_A, pid_a);
        assert_eq!(
            baseline.iter().find(|r| r["pid"] == pid_a).unwrap()["windowCreation"],
            stale_a.1
        );
        // A 的插件登记删除；A 进程仍存活，旧观察缓存可能还在，采集一拍后不得出卡。
        remove_registration(&home, pid_a);
        collect_once_in_for_tests(&home).await;

        *f.retired_input.lock().unwrap() = Some(stale_a);
        let (status, text) = call(
            &f.app,
            opencode_http::req("GET", "/m/api/v1/sessions", Some(COOKIE), None),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "已配对 /sessions 必须 200：{text}");
        let snapshot = json(&text);
        let a_cards = opencode_cards(&snapshot, SID_A);
        assert!(
            a_cards.is_empty(),
            "A 的插件登记已删除，旧扫描里的 A 卡不得以裸 SID 重新上板：{snapshot}"
        );
        let cards = opencode_cards(&snapshot, SID_B);
        assert_eq!(
            cards.len(),
            1,
            "仍有效的 B 窗口必须保留唯一一张带身份的卡：{snapshot}"
        );
        assert_eq!(
            cards[0]["windowIdentity"].as_str(),
            Some(identity_b.as_str()),
            "B 卡必须沿用观察产出的 windowIdentity：{snapshot}"
        );
        assert_eq!(
            cards[0]["pid"].as_u64(),
            Some(u64::from(pid_b)),
            "B 卡必须带 B 的真实 pid：{snapshot}"
        );
        assert!(
            !snapshot
                .get("sessions")
                .and_then(serde_json::Value::as_array)
                .is_some_and(|sessions| sessions.iter().any(|session| {
                    session.get("agentType").and_then(serde_json::Value::as_str) == Some("opencode")
                        && session.get("windowIdentity").is_none()
                })),
            "Windows 看板不得保留任何无窗口身份的裸 OpenCode 卡：{snapshot}"
        );

        // 旧详情（A 曾经的身份）必须在读取默认服务之前 fail-closed。
        let requests_a_before = service_a.requests();
        let (status, text) = call(&f.app, view_request_with_identity(SID_A, &identity_a)).await;
        assert_eq!(
            status,
            StatusCode::CONFLICT,
            "失效 A 的旧详情必须受控拒绝，不得回落默认服务：{text}"
        );
        assert!(
            json(&text)["reasonCode"].is_string(),
            "失效详情拒绝体必须带受控 reasonCode：{text}"
        );
        assert_eq!(
            service_a.requests(),
            requests_a_before,
            "失效 A 的旧详情不得读取默认服务：{:?}",
            service_a.paths()
        );
        assert_eq!(service_a.writes(), 0, "失效 A 的旧详情不得发非 GET 请求");

        // 同场仍有效的 B 窗口可用，且只读。
        let view_b = view_until_ready_with_identity(&f, &home, SID_B, &identity_b).await;
        assert_eq!(
            view_b["route"], "opencode_native",
            "B 仍必须走 Windows 原生只读：{view_b}"
        );
        assert!(
            body_contains(&view_b, "来自仍有效 B 服务的正文"),
            "B view 必须读到 B 自己的服务正文：{view_b}"
        );
        assert_eq!(service_b.writes(), 0, "B 只读 view 不得发非 GET 请求");
        assert_no_business_writes(&f);
    }

    /// G1 · 同 SID 最后鲜窗退出：A 同 PID 换 boot 后，B 一度仍可用；随后 B 退出而
    /// 扫描尚未更新时，旧扫描代表卡不得以裸 SID 回板，旧详情也不得回落默认库。
    #[tokio::test]
    async fn live_invalidated_a_reboot_last_window_exit_never_resurfaces_bare_sid() {
        const BOOT_A: &str = "e1e1e1e1-e1e1-41e1-81e1-e1e1e1e1e1e1";
        const BOOT_A_REBOOTED: &str = "e2e2e2e2-e2e2-42e2-82e2-e2e2e2e2e2e2";
        const BOOT_B: &str = "e3e3e3e3-e3e3-43e3-83e3-e3e3e3e3e3e3";

        let scenario = SameSidScenario::start("ses-win-live-reboot-same-sid", BOOT_A, BOOT_B).await;

        let stale_a = scenario
            .f
            .freeze_old_representative(&scenario.sid, scenario.window_a.pid());
        // 阶段 1：A 同 PID 换 boot；旧 observer 仍报旧 boot，采集层必须废弃旧观察。
        rewrite_registration_boot(&scenario.home, scenario.window_a.pid(), BOOT_A_REBOOTED);
        collect_once_in_for_tests(&scenario.home).await;

        *scenario.f.retired_input.lock().unwrap() = Some(stale_a);
        let snapshot = sessions_snapshot(&scenario.f).await;
        let cards = opencode_cards(&snapshot, &scenario.sid);
        assert_eq!(
            cards.len(),
            1,
            "A 换 boot 后同 SID 只允许 B 的一张带身份卡，旧扫描不得补回裸 SID：{snapshot}"
        );
        assert_eq!(
            cards[0]["windowIdentity"].as_str(),
            Some(scenario.identity_b.as_str()),
            "同 SID 仅存的卡必须是 B 的窗口身份：{snapshot}"
        );
        assert_eq!(
            cards[0]["pid"].as_u64(),
            Some(u64::from(scenario.window_b.pid())),
            "同 SID 仅存的卡必须是 B 的真实 pid：{snapshot}"
        );

        // 同 SID 兄弟窗口 B 仍可用，且不触碰默认服务 A。
        let requests_a_before = scenario.service_a.requests();
        let view_b = view_until_ready_with_identity(
            &scenario.f,
            &scenario.home,
            &scenario.sid,
            &scenario.identity_b,
        )
        .await;
        assert_eq!(
            view_b["route"], "opencode_native",
            "同 SID 兄弟窗口 B 必须继续走原生只读：{view_b}"
        );
        assert!(
            body_contains(&view_b, SAME_SID_B_BODY),
            "B view 必须读到 B 自己的独立正文：{view_b}"
        );
        assert_eq!(
            scenario.service_a.requests(),
            requests_a_before,
            "读取 B 不得回落到默认服务 A：{:?}",
            scenario.service_a.paths()
        );

        // 阶段 2：最后一扇鲜窗 B 也退出（登记删除），扫描尚未更新——旧代表 A 卡
        // 仍在 session_source 中，但已没有任何新鲜窗口观察。
        remove_registration(&scenario.home, scenario.window_b.pid());
        collect_once_in_for_tests(&scenario.home).await;

        // 旧详情（B 的旧身份）必须失效，且不得读取 B 服务。
        let requests_b_before = scenario.service_b.requests();
        let (status, text) = call(
            &scenario.f.app,
            view_request_with_identity(&scenario.sid, &scenario.identity_b),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::CONFLICT,
            "最后鲜窗退出后 B 的旧详情必须受控拒绝：{text}"
        );
        assert!(
            json(&text)["reasonCode"].is_string(),
            "B 旧详情拒绝体必须带受控 reasonCode：{text}"
        );
        assert_eq!(
            scenario.service_b.requests(),
            requests_b_before,
            "B 旧详情不得读取已失效的 B 服务：{:?}",
            scenario.service_b.paths()
        );

        // 旧详情（A 的换 boot 前身份）与无身份旧请求都不得回落默认登记服务 A。
        let requests_a_before = scenario.service_a.requests();
        for (label, request) in [
            (
                "A 的旧窗口身份",
                view_request_with_identity(&scenario.sid, &scenario.identity_a),
            ),
            ("无窗口身份的旧请求", view_request(&scenario.sid)),
        ] {
            let (status, text) = call(&scenario.f.app, request).await;
            assert_eq!(
                status,
                StatusCode::CONFLICT,
                "{label} 必须受控拒绝，不得回落默认库：{text}"
            );
            assert!(
                json(&text)["reasonCode"].is_string(),
                "{label} 的拒绝体必须带受控 reasonCode：{text}"
            );
        }
        assert_eq!(
            scenario.service_a.requests(),
            requests_a_before,
            "失效详情不得读取默认登记服务 A：{:?}",
            scenario.service_a.paths()
        );

        // 最后断言看板：旧扫描代表卡不得以裸 SID 回板。
        let snapshot = sessions_snapshot(&scenario.f).await;
        let cards = opencode_cards(&snapshot, &scenario.sid);
        assert!(
            cards.is_empty(),
            "最后一扇鲜窗退出且扫描未更新时，旧扫描的裸 SID 代表卡不得重新上板：{snapshot}"
        );
        assert!(
            !snapshot
                .get("sessions")
                .and_then(serde_json::Value::as_array)
                .is_some_and(|sessions| sessions.iter().any(|session| {
                    session.get("agentType").and_then(serde_json::Value::as_str) == Some("opencode")
                        && session.get("windowIdentity").is_none()
                })),
            "Windows 看板不得保留任何无窗口身份的裸 OpenCode 卡：{snapshot}"
        );

        assert_eq!(scenario.service_a.writes(), 0);
        assert_eq!(scenario.service_b.writes(), 0);
        assert_no_business_writes(&scenario.f);
    }

    /// 同 SID 双窗原生 SSE 端到端：订阅参数必须同时对上 `/sessions` 产出的
    /// `windowIdentity` 与对应窗口 view 发布的 `bindingToken`。
    ///
    /// * 交叉组合（A 身份 + B 令牌、B 身份 + A 令牌）与无 `windowIdentity` 的
    ///   同 SID 歧义（`sid + token_a`）都在建立上游订阅之前 409；
    /// * 正确组合各自 200，首个修订等于各自已发布视图修订；
    /// * B 上游断流 + 正式记录增长只推进 B 的修订，A 的流保持打开且不收 B 的修订；
    /// * 重新拉取两窗视图：A 不被填 B 内容，B 补读到断流期间新增正文；
    /// * 全程零非 GET、账本零写、显示路径会话源零消费。
    #[tokio::test]
    async fn live_same_sid_events_reject_crossed_bindings_and_keep_streams_isolated() {
        const SAME_SID_B_APPENDED_BODY: &str = "同 SID 服务 B 断流期间新增的正文";

        let scenario = SameSidScenario::start(
            "ses-win-live-same-sid-events",
            "b1b1b1b1-b1b1-41b1-81b1-b1b1b1b1b1b1",
            "c2c2c2c2-c2c2-42c2-82c2-c2c2c2c2c2c2",
        )
        .await;

        let ordinary_scans_after_board = scenario.f.ordinary_scans();
        assert!(ordinary_scans_after_board > 0, "必须经产品看板取得窗口标识");
        // 两扇窗各自经 `/sessions` 的 `windowIdentity` 发布只读视图并取得绑定令牌。
        let view_a = view_until_ready_with_identity(
            &scenario.f,
            &scenario.home,
            &scenario.sid,
            &scenario.identity_a,
        )
        .await;
        let view_b = view_until_ready_with_identity(
            &scenario.f,
            &scenario.home,
            &scenario.sid,
            &scenario.identity_b,
        )
        .await;
        let token_a = view_a["bindingToken"]
            .as_str()
            .expect("同 SID 窗口 A view 必须带 bindingToken")
            .to_string();
        let token_b = view_b["bindingToken"]
            .as_str()
            .expect("同 SID 窗口 B view 必须带 bindingToken")
            .to_string();
        assert_ne!(token_a, token_b, "同 SID 两扇窗必须发布不同绑定");
        assert!(
            body_contains(&view_a, SAME_SID_A_BODY) && !body_contains(&view_a, SAME_SID_B_BODY),
            "前置：A view 只能读到 A 服务的正文：{view_a}"
        );
        assert!(
            body_contains(&view_b, SAME_SID_B_BODY) && !body_contains(&view_b, SAME_SID_A_BODY),
            "前置：B view 只能读到 B 服务的正文：{view_b}"
        );

        // 交叉组合与无 selector 歧义必须在任何上游读取/订阅之前拒绝。先刷新一次
        // 观察，让身份解析保持新鲜；拒绝体分别由窗口绑定槽与歧义门给出。
        collect_once_in_for_tests(&scenario.home).await;
        let requests_a_before = scenario.service_a.requests();
        let requests_b_before = scenario.service_b.requests();
        let event_connects_a_before = scenario.service_a.event_connects();
        let event_connects_b_before = scenario.service_b.event_connects();
        for (label, identity, token) in [
            (
                "A 身份 + B 令牌",
                scenario.identity_a.as_str(),
                token_b.as_str(),
            ),
            (
                "B 身份 + A 令牌",
                scenario.identity_b.as_str(),
                token_a.as_str(),
            ),
        ] {
            let body =
                crossed_sse_refusal(&scenario.f, &scenario.sid, identity, token, label).await;
            assert_eq!(
                body["reasonCode"], "OC_GENERATION_MISMATCH",
                "交叉组合必须由窗口绑定槽拒绝（{label}）：{body}"
            );
        }

        // 无 selector 的同 SID 歧义：即使令牌属于窗口 A，也不得只凭 token 选窗。
        let selectorless_body = selectorless_sse_refusal(
            &scenario.f,
            &scenario.sid,
            &token_a,
            "无 windowIdentity + A 令牌",
        )
        .await;
        assert_eq!(
            selectorless_body["reasonCode"], "OC_RUNTIME_UNVERIFIED",
            "无 selector 的同 SID 歧义必须 fail-closed：{selectorless_body}"
        );

        assert_eq!(
            scenario.service_a.requests(),
            requests_a_before,
            "交叉/无 selector 拒绝不得发起 A 上游读取：{:?}",
            scenario.service_a.paths()
        );
        assert_eq!(
            scenario.service_b.requests(),
            requests_b_before,
            "交叉/无 selector 拒绝不得发起 B 上游读取：{:?}",
            scenario.service_b.paths()
        );
        assert_eq!(
            scenario.service_a.event_connects(),
            event_connects_a_before,
            "交叉/无 selector 拒绝不得为 A 建立上游事件流"
        );
        assert_eq!(
            scenario.service_b.event_connects(),
            event_connects_b_before,
            "交叉/无 selector 拒绝不得为 B 建立上游事件流"
        );
        assert_eq!(
            scenario.service_a.writes(),
            0,
            "拒绝路径不得向 A 发非 GET 请求"
        );
        assert_eq!(
            scenario.service_b.writes(),
            0,
            "拒绝路径不得向 B 发非 GET 请求"
        );

        // events 流建立后仍要持续刷新观察快照（15s 新鲜窗），与生产 2s 采集同形。
        let collector = {
            let collector_home = scenario.home.clone();
            tokio::spawn(async move {
                loop {
                    collect_once_in_for_tests(&collector_home).await;
                    tokio::time::sleep(Duration::from_millis(500)).await;
                }
            })
        };

        let mut events_a = RevisionStream::open_with_identity(
            &scenario.f,
            &scenario.sid,
            &scenario.identity_a,
            &token_a,
        )
        .await;
        let mut events_b = RevisionStream::open_with_identity(
            &scenario.f,
            &scenario.sid,
            &scenario.identity_b,
            &token_b,
        )
        .await;
        let rev_a = await_revision(&mut events_a, "同 SID A 首修订").await;
        let rev_b = await_revision(&mut events_b, "同 SID B 首修订").await;
        assert_eq!(
            Some(rev_a),
            view_a["revision"].as_u64(),
            "A 的首个 revision 必须等于 A 已发布视图修订"
        );
        assert_eq!(
            Some(rev_b),
            view_b["revision"].as_u64(),
            "B 的首个 revision 必须等于 B 已发布视图修订"
        );

        // 两套服务的上游事件流与首轮补读都必须真实发生后再制造断流。
        wait_event_upstream(&scenario.service_a, "同 SID A", 1).await;
        wait_event_upstream(&scenario.service_b, "同 SID B", 1).await;
        wait_message_reads(&scenario.service_a, "同 SID A", &scenario.sid, 2).await;
        wait_message_reads(&scenario.service_b, "同 SID B", &scenario.sid, 2).await;
        tokio::time::sleep(Duration::from_millis(100)).await;

        // 只断开 B 的上游事件流，并在断流期间增长 B 的正式记录。
        scenario.service_b.disconnect_event_stream();
        scenario
            .service_b
            .append_user_message("msg-b-same-sid-2", SAME_SID_B_APPENDED_BODY);
        wait_event_upstream(&scenario.service_b, "同 SID B", 2).await;
        let rev_b_reconnected = await_revision(&mut events_b, "同 SID B 重连补读修订").await;
        assert!(
            rev_b_reconnected > rev_b,
            "B 重连补读必须推进 B 的修订：{rev_b} -> {rev_b_reconnected}"
        );

        // 未受影响的 A：流保持打开，且 B 的断流/重连不得为 A 发布新修订。
        match tokio::time::timeout(Duration::from_secs(2), events_a.next_revision()).await {
            Err(_) => {}
            Ok(Ok(revision)) => {
                panic!("B 的同 SID 断流重连不得为 A 发布新修订，实际收到 {revision}")
            }
            Ok(Err(error)) => panic!("A 的修订流在 B 断流/重连期间被关闭：{error}"),
        }

        // 重新拉两窗视图：A 不串 B、不被清空；B 补读到增长后的正式记录。
        let after_a = view_until_ready_with_identity(
            &scenario.f,
            &scenario.home,
            &scenario.sid,
            &scenario.identity_a,
        )
        .await;
        let after_b = view_until_ready_with_identity(
            &scenario.f,
            &scenario.home,
            &scenario.sid,
            &scenario.identity_b,
        )
        .await;
        assert_eq!(
            after_a["bindingToken"].as_str(),
            Some(token_a.as_str()),
            "A 的绑定不得因 B 的断流/重连而变化"
        );
        assert_eq!(
            after_b["bindingToken"].as_str(),
            Some(token_b.as_str()),
            "B 同代际重连不得更换绑定"
        );
        assert!(
            body_contains(&after_a, SAME_SID_A_BODY)
                && !body_contains(&after_a, SAME_SID_B_BODY)
                && !body_contains(&after_a, SAME_SID_B_APPENDED_BODY),
            "A 不得被填入 B 的任何正文：{after_a}"
        );
        assert!(
            body_contains(&after_b, SAME_SID_B_BODY)
                && body_contains(&after_b, SAME_SID_B_APPENDED_BODY)
                && !body_contains(&after_b, SAME_SID_A_BODY),
            "B 必须保留原正文并补读断流期间的新正文：{after_b}"
        );
        assert_eq!(
            after_a["revision"], view_a["revision"],
            "A 的修订不得因 B 的断流/重连推进"
        );
        assert!(
            after_b["revision"]
                .as_u64()
                .is_some_and(|revision| revision >= rev_b_reconnected),
            "B 的已发布修订不得回退：{} < {rev_b_reconnected}",
            after_b["revision"]
        );

        // 服务侧事实：A 的上游事件流只建一次；B 发生真实重连；两侧都只读。
        let paths_a = scenario.service_a.paths();
        let paths_b = scenario.service_b.paths();
        let message_path = format!("GET /api/session/{}/message", scenario.sid);
        assert!(
            paths_a.iter().any(|path| path == &message_path),
            "A 服务必须读出本 SID 会话消息：{paths_a:?}"
        );
        assert!(
            paths_b.iter().any(|path| path == &message_path),
            "B 服务必须读出本 SID 会话消息：{paths_b:?}"
        );
        assert_eq!(
            count_event_connects(&paths_a),
            1,
            "A 的上游事件流不得被 B 的同 SID 断流影响：{paths_a:?}"
        );
        assert!(
            count_event_connects(&paths_b) >= 2,
            "B 必须发生 /api/event 断线重连：{paths_b:?}"
        );
        assert_eq!(
            scenario.service_a.writes(),
            0,
            "同 SID events 不得向 A 发非 GET 请求"
        );
        assert_eq!(
            scenario.service_b.writes(),
            0,
            "同 SID events 不得向 B 发非 GET 请求"
        );
        assert_no_business_writes(&scenario.f);
        assert_eq!(
            scenario.f.ordinary_scans(),
            ordinary_scans_after_board,
            "取得窗口标识后，Windows 原生读不再消费看板会话源"
        );

        collector.abort();
        let _ = collector.await;
    }
}
