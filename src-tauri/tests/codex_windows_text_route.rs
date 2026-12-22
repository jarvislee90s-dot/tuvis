//! `GET /m/api/v1/session-send-info` 的 **D24 同口径申报**（Task 4 GET 侧）。
//!
//! 依据：`docs/MASTER-PLAN.md` D24（2026-12-09 用户裁决）与
//! `docs/engineering/decisions/2026-12-09-codex-native-task4-5-dev-routing-design.md` §3.2。
//!
//! 口径（与 POST `d24_native_absent_fallback_allowed` 同源，仅 (b) 换成 GET 形态）：
//!
//! * **只有 `ProvenAbsent`（本构建可正向证明未装配原生发送能力）** 且目标通道
//!   `desktop_ipc` 自身合格（同一官方实例、同一原线程、IPC 发送能力已证、共享写门
//!   通过、无未决屏障/fence、非 A-only 错目标、GET 不携带既有动作凭据）→ 申报
//!   `injectable:true` + `route/channels = desktop_ipc` + `textOnly:true` +
//!   `codexWindowsText.presentation = "ipc_compat"`。
//! * **`Unavailable`（reader 失败/超时/协议中断/线程未证/宿主漂移/忙/未决/正式记录
//!   不可证/账本失败/CLI 探测失败等任何未知或故障理由）** → `injectable:false` +
//!   `reasonCode = codex_send_route_changed` + `presentation = "thread_ineligible"`，
//!   **绝不**出现 `ipc_compat`。
//!
//! 零副作用纪律：真实 gate/router + 临时内存 SQLite；IPC 走 Tokio duplex
//! `ScriptedPeer` 假 Desktop（绝不连真实 Desktop，GET 也不建连）；`HOME` 重定向到
//! 临时目录；全程不 spawn CLI、不写真实账本、不操作桌面。

// 本套件只覆盖 Windows GET 侧 D24 判据（`native_sender_assembly()` 的分支形态
// 在非 Windows 编译期恒 `ProvenAbsent`，那里的断言无意义）。
#![cfg(all(windows, feature = "native-queue-reader-tests"))]

use multi_agents_manager_lib::remote::api::install_test_native_sender_assembly;
use multi_agents_manager_lib::remote::codex_ipc::CodexControlHub;
use multi_agents_manager_lib::remote::pairing::{persist_device, DeviceStore, NewDevice};
use multi_agents_manager_lib::remote::server::{router, RemoteState};
use multi_agents_manager_lib::services::codex_desktop_ipc::adapter::DesktopIpcAdapter;
use multi_agents_manager_lib::services::codex_desktop_ipc::profile::profile_for;
use multi_agents_manager_lib::session::{
    AgentType, ProcessForm, Session, SessionStatus, SessionsResponse,
};
use std::sync::{Arc, Mutex as StdMutex};
use tower::ServiceExt as _;

#[path = "support/codex_ipc_peer.rs"]
mod codex_ipc_peer;
use codex_ipc_peer::{ScriptedPeer, StaticConnector, TEST_BUILD};

const COOKIE: &str = "mam_device=dev-1";
const DEVICE: &str = "dev-1";
const THREAD: &str = "1a2b3c4d-1111-4222-8333-444455556666";

type SharedConn = Arc<StdMutex<rusqlite::Connection>>;

/// 进程级测试环境（一次性）：HOME/TUVIS_HOME 指向临时目录。
fn setup() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let temp = tempfile::tempdir().expect("temp");
        let home = temp.path().to_path_buf();
        std::env::set_var("HOME", &home);
        std::env::set_var("TUVIS_HOME", &home);
        std::fs::create_dir_all(home.join(".tuvis/skills")).expect("mkdir");
        multi_agents_manager_lib::database::init();
        std::mem::forget(temp);
    });
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// 用例私有内存库：真实 schema/migration + 一条已配对设备。
fn shared_conn() -> SharedConn {
    let conn = rusqlite::Connection::open_in_memory().expect("open memory db");
    multi_agents_manager_lib::database::schema::init(&conn).expect("schema");
    multi_agents_manager_lib::database::migration::migrate(&conn).expect("migrate");
    // 计划 §2 把「IPC 兼容**显式开启**」列为选 `desktop_ipc` 的必要条件，
    // 因此 D24 正例必须显式写这个设置；缺省或显式关闭都必须拒绝。
    //
    // 用直接 INSERT 而非 `dao::settings::set_setting_conn`：后者是 `pub(crate)`，
    // 集成测试（独立 crate）看不见；`set_setting` 又会自取全局 DB 锁，与本用例
    // 的私有内存库不是同一个连接。
    conn.execute(
        "INSERT INTO settings(key, value) VALUES(?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        (
            multi_agents_manager_lib::remote::KEY_CODEX_WINDOWS_IPC_TEXT_COMPAT,
            "true",
        ),
    )
    .expect("enable ipc text compat");
    persist_device(
        &conn,
        &NewDevice {
            id: DEVICE.to_string(),
            name: "iPhone".into(),
            ua: "ua-dev-1".into(),
            origin_ip: "127.0.0.1#dev-1".into(),
            via: "lan".into(),
            // 设备有效判据含 24h TTL（`device_valid`）——必须用当前时钟。
            paired_at: now_ms(),
        },
    )
    .expect("seed device");
    Arc::new(StdMutex::new(conn))
}

fn codex_app_session() -> Session {
    Session {
        id: THREAD.into(),
        agent_type: AgentType::Codex,
        project_name: "proj".into(),
        project_path: "/tmp/proj".into(),
        title: None,
        git_branch: None,
        github_url: None,
        status: SessionStatus::Idle,
        last_message: None,
        last_message_role: None,
        last_message_subagent_report: false,
        flap_from_subagent_activity: false,
        last_activity_at: "2026-12-10T00:00:00Z".into(),
        pid: 4242,
        cpu_usage: 0.0,
        active_subagent_count: 0,
        form: ProcessForm::App,
        jump_supported: false,
        unread: false,
        unread_turned_green_at_ms: None,
        dsh_instance_id: None,
        dsh_subagent: None,
        pending_object_id: None,
        status_uncertain: None,
        status_reason: None,
        turn_termination: None,
    }
}

struct Fixture {
    state: Arc<RemoteState>,
    app: axum::Router,
}

/// 装配真实 gate/router；IPC adapter 注入 shipped 档基线（send=true），用于
/// 「通道自身合格」一侧。GET 不建连——能力读的是构造期基线快照。
fn fixture_with(session: Session, capable_hub: bool) -> Fixture {
    setup();
    let conn = shared_conn();
    let state = fixture_state(conn.clone(), vec![session], capable_hub);
    let app = router(state.clone());
    Fixture { state, app }
}

fn fixture() -> Fixture {
    fixture_with(codex_app_session(), true)
}

/// 用指定 hub 能力重建 state（同一库/同一会话夹具）：
/// `capable_hub = false` → `disabled_with_store`（`send_capability_proven() == false`）。
fn fixture_state(conn: SharedConn, sessions: Vec<Session>, capable_hub: bool) -> Arc<RemoteState> {
    let (io, _peer) = ScriptedPeer::new();
    let adapter = Arc::new(DesktopIpcAdapter::new(
        Arc::new(StaticConnector::new(io)),
        profile_for("windows", TEST_BUILD).expect("windows profile"),
    ));
    let hub = if capable_hub {
        Arc::new(CodexControlHub::with_adapter(
            DeviceStore::Owned(conn.clone()),
            adapter,
            true,
        ))
    } else {
        Arc::new(CodexControlHub::disabled_with_store(DeviceStore::Owned(
            conn.clone(),
        )))
    };
    Arc::new(RemoteState {
        ui_config_source: Box::new(|| None),
        subagent_source: std::collections::HashMap::new(),
        subagent_message_source: std::collections::HashMap::new(),
        capability_table: multi_agents_manager_lib::inject::capability::new_table(),
        session_source: {
            let sessions = sessions.clone();
            Box::new(move || SessionsResponse {
                sessions: sessions.clone(),
                total_count: sessions.len(),
                waiting_count: 0,
            })
        },
        board_snapshot_source: None,
        fresh_session_snapshot: {
            let sessions = sessions.clone();
            Box::new(
                move |_| multi_agents_manager_lib::adapter::scan_bus::FreshSnapshot {
                    data: SessionsResponse {
                        sessions: sessions.clone(),
                        total_count: sessions.len(),
                        waiting_count: 0,
                    },
                    epoch: 1,
                    degraded: false,
                    scanned_at: std::time::Instant::now(),
                    relay_observations: Vec::new(),
                    window_creations: Default::default(),
                    version: 1,
                },
            )
        },
        pairing_counter: Box::new(Vec::new),
        board_hidden_ids: Box::new(Vec::new),
        board_hidden_hide: Arc::new(|_| 0usize),
        board_hidden_unhide: Arc::new(|_| 0usize),
        unread_mark_read: Arc::new(|_, _, _| ()),
        session_close: Arc::new(|_| Ok(())),
        store: DeviceStore::Owned(conn.clone()),
        host_source: Box::new(|| serde_json::json!({ "host": { "name": "t" } })),
        confirm_source: Box::new(|_, _, _| Err("测试桩：未注入严格确认源".to_string())),
        message_source: Box::new(|_, _, _| Err("测试桩：无内容".to_string())),
        path_source: Box::new(|_, _, _| (Vec::new(), false)),
        watcher_tx: tokio::sync::broadcast::channel(64).0,
        sse_registry: Arc::new(multi_agents_manager_lib::remote::server::SseRegistry::default()),
        max_devices_source: Box::new(|| 3),
        pin_limiter: StdMutex::new(multi_agents_manager_lib::remote::pin::PinRateLimiter::new()),
        global_pin_limiter: StdMutex::new(
            multi_agents_manager_lib::remote::pin::PinRateLimiter::global(),
        ),
        pin_source: Box::new(|| Some("1234".to_string())),
        now_source: std::sync::Arc::new(|| chrono::Utc::now().timestamp_millis()),
        via_hosts_source: Box::new(|| None),
        rate_bucket_channels_source: Box::new(Vec::new),
        // 会话号本身是 UUID 形态 → `resolve_thread(None, sid)` 仍可解析出同 ID
        // （rollout 只在 state 库存在时提供文件名权威，测试不读真实 ~/.codex）。
        home_source: Box::new(|| None),
        injector: Arc::new(multi_agents_manager_lib::inject::engine::RealInjector),
        resume_spawner: Arc::new(|_: &multi_agents_manager_lib::inject::resume::SpawnSpec| Ok(())),
        create_hub: Arc::new(multi_agents_manager_lib::remote::server::CreateTaskHub::stub()),
        archive_source: Box::new(Vec::new),
        archive_delete: Arc::new(
            |_: Option<&multi_agents_manager_lib::database::ArchiveDeleteTarget>| 0usize,
        ),
        confirm_probe: Arc::new(|_, _, _| true),
        dialog_probe: Arc::new(|_, _| None),
        screen_probe: Arc::new(|_, _| None),
        codex_control: hub,
        dsh_control: multi_agents_manager_lib::services::dsh_control::disabled_arc(),
        dsh_console_mount: None,
        dsh_console_upstream_source: None,
        dsh_auto_adapt_source: Arc::new(|| true),
        desktop_language: Default::default(),
        opencode_native: Arc::new(
            multi_agents_manager_lib::services::opencode_native::NativeHub::new(
                DeviceStore::Owned(conn),
            ),
        ),
    })
}

async fn send_info(app: axum::Router, query: &str) -> (axum::http::StatusCode, serde_json::Value) {
    let r = app
        .oneshot(
            axum::http::Request::builder()
                .method("GET")
                .uri(format!("/m/api/v1/session-send-info?{query}"))
                .header("cookie", COOKIE)
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = r.status();
    let bytes = {
        use http_body_util::BodyExt as _;
        r.into_body().collect().await.unwrap().to_bytes()
    };
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null),
    )
}

fn presentation(v: &serde_json::Value) -> Option<&str> {
    v.get("codexWindowsText")?.get("presentation")?.as_str()
}

/// 显式请求原生队列的 GET（入口键与 POST `codexRoute` 同名同值）。
fn explicit_native_query() -> String {
    format!("session_id={THREAD}&codexRoute=desktop_native_queue")
}

/// 断言「D24 未成立」的统一不变量：不可注入、单码拒绝、绝无 `ipc_compat`。
fn assert_refused_without_compat(v: &serde_json::Value) {
    assert_eq!(v["injectable"], false, "{v}");
    assert_eq!(v["reasonCode"], "codex_send_route_changed", "{v}");
    assert_eq!(presentation(v), Some("thread_ineligible"), "{v}");
    assert_ne!(
        presentation(v),
        Some("ipc_compat"),
        "D24 未成立时绝不能给 ipc_compat: {v}"
    );
    assert!(
        v.get("actionId").is_none(),
        "拒绝时不得给出可用途径（actionId）: {v}"
    );
}

/// 装配判据覆写的 RAII 守卫：`ProvenAbsent` / `Unavailable`。Drop 保证断言失败
/// （panic）时也恢复真实判据，不会把覆写泄漏给同线程的下一条用例。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum AssemblyState {
    ProvenAbsent,
    Unavailable,
}

struct AssemblyOverride;

impl AssemblyState {
    fn install(self) -> AssemblyOverride {
        install_test_native_sender_assembly(Some(self == AssemblyState::ProvenAbsent));
        AssemblyOverride
    }
}

impl AssemblyOverride {
    fn proven_absent() -> Self {
        AssemblyState::ProvenAbsent.install()
    }

    fn unavailable() -> Self {
        AssemblyState::Unavailable.install()
    }
}

impl Drop for AssemblyOverride {
    fn drop(&mut self) {
        install_test_native_sender_assembly(None);
    }
}

/// 往 `codex_actions` 落一条指定状态的行（模拟持久动作事实/屏障）。
fn insert_action(state: &RemoteState, action_id: &str, action_state: &str, compat: bool) {
    state.store.with(|c| {
        c.execute(
            "INSERT INTO codex_actions (action_id, device_id, device_name, thread_id, kind, \
                 payload_hash, client_message_id, state, route, created_at, updated_at, \
                 compat_outstanding) \
             VALUES (?1, ?2, 'iPhone', ?3, 'send', 'h', 'cmid', ?4, 'desktop_ipc', 1, 2, ?5)",
            rusqlite::params![action_id, DEVICE, THREAD, action_state, i64::from(compat)],
        )
        .unwrap();
    });
}

// ============================================================
// 正例：ProvenAbsent + 通道合格 → ipc_compat
// ============================================================

/// D24(a) 成立（测试缝注入 `ProvenAbsent`）且 `desktop_ipc` 自身合格
/// （shipped 档 send=true、同实例键可解析、写门开、无屏障）→ 申报兼容路由。
#[tokio::test]
async fn proven_absent_reports_ipc_compat_with_server_action_id() {
    let f = fixture();
    let _guard = AssemblyOverride::proven_absent();
    let (status, v) = send_info(f.app, &explicit_native_query()).await;

    assert_eq!(status, 200, "{v}");
    assert_eq!(v["injectable"], true, "{v}");
    assert_eq!(v["route"], "desktop_ipc", "{v}");
    assert_eq!(v["channels"], serde_json::json!(["desktop_ipc"]), "{v}");
    assert_eq!(v["visibility"], "realtime", "{v}");
    assert_eq!(v["textOnly"], true, "{v}");
    assert_eq!(presentation(&v), Some("ipc_compat"), "{v}");
    assert_eq!(
        v["codexWindowsText"]["environment"], "scoped_without_native",
        "{v}"
    );
    // 服务端签发 actionId（客户端不本地造幂等键）。
    assert!(
        v["actionId"]
            .as_str()
            .is_some_and(|id| !id.trim().is_empty()),
        "必须下发服务端 actionId: {v}"
    );
    // GET 只读：两张票据表都零行（不签票、不登记动作）。
    let tickets: i64 = f
        .state
        .store
        .with(|c| {
            c.query_row("SELECT COUNT(*) FROM codex_native_queue_ticket", [], |r| {
                r.get(0)
            })
        })
        .unwrap();
    assert_eq!(tickets, 0, "GET 不签原生队列票（零写）");
    let uia: i64 = f
        .state
        .store
        .with(|c| {
            c.query_row("SELECT COUNT(*) FROM codex_uia_action_ticket", [], |r| {
                r.get(0)
            })
        })
        .unwrap();
    assert_eq!(uia, 0, "GET 不签 UIA 票（零写）");
    let actions: i64 = f
        .state
        .store
        .with(|c| c.query_row("SELECT COUNT(*) FROM codex_actions", [], |r| r.get(0)))
        .unwrap();
    assert_eq!(actions, 0, "GET 不登记动作（零写）");
}

/// 未显式请求原生队列时本投影完全不介入（普通 GET 行为零漂移）。
#[tokio::test]
async fn without_explicit_native_route_no_codex_windows_text_projection() {
    let f = fixture();
    let _guard = AssemblyOverride::proven_absent();
    let (status, v) = send_info(f.app, &format!("session_id={THREAD}")).await;

    assert_eq!(status, 200, "{v}");
    assert!(
        v.get("codexWindowsText").is_none(),
        "未显式请求原生队列 → 不做 M2 投影: {v}"
    );
}

// ============================================================
// 核心边界：Unavailable / 故障理由矩阵 → 绝不出 ipc_compat
// ============================================================

/// **本文件最关键的一条**：`Unavailable` 绝不产生 `ipc_compat`。
///
/// 测试缝 `install_test_native_sender_assembly(Some(false))` 即
/// `NativeSenderAssembly::Unavailable`——按 `native_sender_assembly()` 的既有契约，
/// **reader 传输失败/超时/协议中断、线程未证、宿主代际漂移、忙/未决、正式记录不可证、
/// 账本不可用、CLI 探测失败**等全部运行态未知/故障理由都只落到这一态，绝不生成
/// `ProvenAbsent`。本条与下条「无覆写真实判据」共同钉住该语义：GET 侧只看
/// (a) 的最终结论，故障理由既不能冒充未装配，也不能换来 `ipc_compat`。
#[tokio::test]
async fn unavailable_never_reports_ipc_compat() {
    let f = fixture();
    let _guard = AssemblyOverride::unavailable();
    let (status, v) = send_info(f.app, &explicit_native_query()).await;

    assert_eq!(status, 200, "GET 资格拒绝仍 200: {v}");
    assert_refused_without_compat(&v);
}

/// 不装任何测试覆写时，本测试构建（编入 reader-tests、未编 dev-scope、无已建立
/// 运行态）的真实判据是 `Unavailable`**而不是** `ProvenAbsent` ——
/// 这正是「reader/资料/CLI 不可证」不被当成「正向未装配」的编译期证明。
#[tokio::test]
async fn no_override_in_reader_tests_build_is_unavailable_not_proven_absent() {
    let f = fixture();
    let (_status, v) = send_info(f.app, &explicit_native_query()).await;

    assert_refused_without_compat(&v);
    // 环境投影按编译事实：dev-scope 未编入 → inactive（不是承认未装配的
    // scoped_without_native 形态）。
    assert_eq!(
        v["codexWindowsText"]["environment"], "inactive",
        "无 dev-scope 的构建不得自报 scoped_without_native: {v}"
    );
}

/// **故障理由矩阵（每条理由 × 两种装配态）**：D24(a) 的核心边界是「任何未知或
/// 故障理由都不能充当正向未装配」。因此每条运行态故障理由都必须在**两种装配态**
/// 下都不产生 `ipc_compat`：
///
/// * `Unavailable`（真实装配判据对故障理由的结论）；
/// * `ProvenAbsent`（人为把 (a) 置真，强制判据走到后续条件）——证明故障事实本身
///   也独立地阻止豁免（D24(b)(d)(e) 的第二道闸）。
///
/// 覆盖理由：① reader 传输失败/超时/协议中断（装配态本身）；
/// ② 线程未证/正式记录不可证（`queued` 屏障）；③ 宿主代际漂移（兼容 fence）；
/// ④ 账本不可用（fence 即账本事实）；⑤ 忙/未决（`reserved` 未结算）；
/// ⑥ CLI 探测失败（IPC 发送能力未证）。
#[tokio::test]
async fn fault_reasons_never_report_ipc_compat_in_either_assembly_state() {
    // ① reader 传输失败/超时/协议中断：装配判据落 Unavailable（无任何附加事实）。
    for assembly in [AssemblyState::Unavailable, AssemblyState::ProvenAbsent] {
        let f = fixture();
        let _guard = assembly.install();
        let (_s, v) = send_info(f.app, &explicit_native_query()).await;
        if assembly == AssemblyState::Unavailable {
            assert_refused_without_compat(&v);
        } else {
            // (a) 人为成立 → 本条无故障事实，豁免应成立（对照臂，证明双重覆盖
            // 的「ProvenAbsent 臂」不是恒拒绝的空断言）。
            assert_eq!(presentation(&v), Some("ipc_compat"), "{v}");
        }
    }
    // ② 线程未证 / 正式记录不可证：`queued` 行构成同线程屏障。
    for assembly in [AssemblyState::Unavailable, AssemblyState::ProvenAbsent] {
        let f = fixture();
        insert_action(&f.state, "act-reader-unproven", "queued", false);
        let _guard = assembly.install();
        let (_s, v) = send_info(f.app, &explicit_native_query()).await;
        assert_refused_without_compat(&v);
    }
    // ③ 宿主代际漂移 / ④ 账本不可用：兼容 fence（`compat_outstanding=1`+unknown）。
    for assembly in [AssemblyState::Unavailable, AssemblyState::ProvenAbsent] {
        let f = fixture();
        insert_action(&f.state, "act-host-drift", "unknown", true);
        let _guard = assembly.install();
        let (_s, v) = send_info(f.app, &explicit_native_query()).await;
        assert_refused_without_compat(&v);
    }
    // ⑤ 忙 / 未决：`reserved`（已占用未结算）同样构成屏障。
    for assembly in [AssemblyState::Unavailable, AssemblyState::ProvenAbsent] {
        let f = fixture();
        insert_action(&f.state, "act-busy", "reserved", false);
        let _guard = assembly.install();
        let (_s, v) = send_info(f.app, &explicit_native_query()).await;
        assert_refused_without_compat(&v);
    }
    // ⑥ CLI 探测失败 / IPC 投影未证（disabled hub），两种装配态都拒绝。
    for assembly in [AssemblyState::Unavailable, AssemblyState::ProvenAbsent] {
        let f = fixture_with(codex_app_session(), false);
        let _guard = assembly.install();
        let (_s, v) = send_info(f.app, &explicit_native_query()).await;
        assert_refused_without_compat(&v);
    }
}

/// `Unavailable` + 兼容偏好**显式开启**：偏好不构成豁免理由（D24(a) 与偏好正交）。
#[tokio::test]
async fn unavailable_with_compat_preference_on_still_refuses() {
    let f = fixture();
    f.state.store.with(|c| {
        c.execute(
            "INSERT OR REPLACE INTO settings (key, value) VALUES (?1, 'true')",
            [multi_agents_manager_lib::remote::KEY_CODEX_WINDOWS_IPC_TEXT_COMPAT],
        )
        .unwrap();
    });
    let _guard = AssemblyOverride::unavailable();
    let (_s, v) = send_info(f.app, &explicit_native_query()).await;

    assert_refused_without_compat(&v);
    // 偏好仍如实投影（信息性），但不影响资格结论。
    assert_eq!(
        v["codexWindowsText"]["preferences"]["ipcTextCompat"]["explicit"], true,
        "{v}"
    );
}

// ============================================================
// ProvenAbsent（(a) 成立）但其余 D24 条件不成立 → 同样绝不出 ipc_compat
// ============================================================

/// D24(b) GET 形态：显式携带 `action_id`（既有动作核对）→ 拒绝。
#[tokio::test]
async fn proven_absent_with_explicit_action_id_refuses() {
    let f = fixture();
    let _guard = AssemblyOverride::proven_absent();
    let (_s, v) = send_info(
        f.app,
        &format!("session_id={THREAD}&codexRoute=desktop_native_queue&action_id=srv-1"),
    )
    .await;
    assert_refused_without_compat(&v);
}

/// D24(b) GET 形态：显式携带 `action_ticket`（票据即「存在别处票据」线索）→ 拒绝。
#[tokio::test]
async fn proven_absent_with_explicit_action_ticket_refuses() {
    let f = fixture();
    let _guard = AssemblyOverride::proven_absent();
    let (_s, v) = send_info(
        f.app,
        &format!("session_id={THREAD}&codexRoute=desktop_native_queue&action_ticket=deadbeef"),
    )
    .await;
    assert_refused_without_compat(&v);
}

/// D24(d)：`ProvenAbsent` 但 IPC 发送能力**未证**（disabled hub）→ 拒绝。
#[tokio::test]
async fn proven_absent_but_ipc_unverified_never_reports_ipc_compat() {
    let f = fixture_with(codex_app_session(), false);
    let _guard = AssemblyOverride::proven_absent();
    let (_s, v) = send_info(f.app, &explicit_native_query()).await;
    assert_refused_without_compat(&v);
}

/// D24(d)(e)：`ProvenAbsent` 但线程有未决屏障（`reserved`）→ 拒绝。
#[tokio::test]
async fn proven_absent_with_thread_barrier_refuses() {
    let f = fixture();
    insert_action(&f.state, "act-pending", "reserved", false);
    let _guard = AssemblyOverride::proven_absent();
    let (_s, v) = send_info(f.app, &explicit_native_query()).await;
    assert_refused_without_compat(&v);
}

/// D24(d)：`ProvenAbsent` 但目标会话不是 Codex App 形态 → 拒绝。
#[tokio::test]
async fn proven_absent_on_non_app_session_refuses() {
    let mut session = codex_app_session();
    session.form = ProcessForm::Cli;
    let f = fixture_with(session, true);
    let _guard = AssemblyOverride::proven_absent();
    let (_s, v) = send_info(f.app, &explicit_native_query()).await;
    assert_refused_without_compat(&v);
}
