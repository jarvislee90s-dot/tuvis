//! Windows UIA 候选的**认证只读 / 回放入口**集成测试（Task 3）。
//!
//! # 为什么单列一个文件
//!
//! 现有 `codex_uia_send.rs::tests` 用 `FakeJournal`（内存）验证编排次序；
//! `codex_actions.rs::tests` 验证 DAO 级账本；IPC 代理的测试覆盖 IPC 路由。
//! 三者都没有覆盖「同一份**真实持久账本** + 已认证设备 + 已有动作」这条只读
//! 回放路径——即 `replay_existing_uia_send`。本文件只补这一缺口，不碰 IPC
//! 测试代理、不改 `connection.rs`、不触真机、不写 `~/.tuvis`。
//!
//! # 覆盖的行为（每条一个测试）
//!
//! 1. 正确归属：同设备 + 同线程 + 同载荷 → 只读回既有回执，零账本/阶段写入；
//! 2. 跨设备 / 跨线程 / 异载荷：任一项不符 → 409 action_conflict，绝不回放；
//! 3. 无活动宿主 / 候选关闭 / 重开数据库：回执与关闭前**逐字相同**（回放
//!    不依赖当前窗口在场或开关状态）；
//! 4. 零写入：不新增账本行、不改 phase、不改 receipt、不写审计；经 HTTP 入口
//!    回放命中后立即返回，零桌面编排；
//! 5. 真实 Axum router 的 POST /session-send 跨设备/线程/载荷回放（过 gate 与
//!    JSON 提取器），只读快照断言零持久写入；
//! 6. 真实 Axum router 的 GET /codex/action?action_id=&uia_thread_id= 属主 /
//!    其他配对设备 / 跨线程隔离（404 不给存在性预言机），重开文件库后回执逐字相同，
//!    只读快照断言零持久写入。
//! 7. **新动作 HTTP 在途断连**：真实 TcpListener + axum::serve 起监听，客户端在
//!    服务端已收到请求后直接断开 socket（真实 TCP 断连，不是 abort awaited
//!    task、不是 Body::from_stream 模拟 Err、不是预置回执冒充断连），随后同 ID
//!    重试只做只读回放 → 不重发、不改派、不入队、零账本/阶段/审计写入。
//!    在途动作由生产 `ActionStore::register_reserved` 写入（reserved、无回执），
//!    不手塞 receipt_json 伪装终态。
//! 8. **首个已认证 POST 自身登记并进入派发**（不预置动作）：真实 loopback HTTP
//!    过 gate 后走 Codex APP → `session_send_via_hub` → 生产
//!    `ActionStore::register_signed` → `reserve`；派发入口由既有
//!    `#[doc(hidden)] CodexControlHub::with_parts` 注入门控 `DesktopDispatch`
//!    假体（测试缝，生产零改动）。门控抵达即 reserved 行已落账；此时把整条
//!    TCP 双向 shutdown 并 drop，随后同 ID POST 重试 / GET 只读查询：
//!    dispatch 计数恒 1、队列无项、route 不变、UIA 阶段零行；关闭旧连接后从
//!    同一文件只读重开，终态回执与 routing 仍持久。本用例刻意走 desktop_ipc
//!    router，不触发真实 UIA 提供方，也不改生产 admission/UIA 行为。
//! 9. **desktop_uia 路由的首个 POST 自身登记并进入派发**：真开候选
//!    （`TUVIS_CODEX_UIA_SEND=1`），同一条 loopback TCP 在 UIA Journal 登记完成、
//!    假派发门控抵达后整体断开；放行后按「结果未知」结算（阶段
//!    submit_attempted、共享屏障保留）。同 ID POST/GET、跨设备/跨线程、队列、
//!    冷重开与候选关闭后的重放全部只读，派发计数恒 1。真实 UIA 提供方由
//!    `#[cfg(test)]` 注入缝替换（会触桌面，回归不能真跑）。
//!
//! # 夹具纪律
//!
//! * 用真实 SQLite **文件库**（`tempfile::TempDir`）+ `schema::init` +
//!   `migration::migrate`，与 `DeviceStore::Owned` 同构；关闭连接再打开同一路径
//!   模拟应用重启（内存库做不到）。
//! * 第 8 条的派发缝 = 既有 `CodexControlHub::with_parts` + 测试
//!   `DesktopDispatch` 假体（`TestConnector` 恒败，不建 IPC；零桌面访问）。
//! * 每台设备写一行 `remote_devices`（有效未吊销）供鉴权消费；`gate` 的
//!   `touch_device` 属心跳，不属于账本写入，直接调用回放入口的用例不经过 gate。
//! * 回执/阶段/路由全部通过 `ActionStore` 公共 API + DAO 落账，与生产同路径；
//!   夹具只直接写 phase 列（DAO 测试同款做法）以精确构造"可能已触及编辑区"档。

#![cfg(windows)]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use axum::http::{header::CACHE_CONTROL, StatusCode};
use http_body_util::BodyExt;
use rusqlite::{Connection, OptionalExtension};
use serde_json::Value;
use tokio::sync::Semaphore;
use tower::ServiceExt;

use crate::remote::codex_ipc::CodexControlHub;
use crate::remote::pairing::{persist_device, DeviceStore, NewDevice};
use crate::remote::server::{CreateTaskHub, RemoteState, SseRegistry};
use crate::services::codex_control::{
    BoxDispatchFut, DesktopDispatch, DispatchOutcome, PendingAction, SendGate, ThreadKey,
};
use crate::services::codex_desktop_ipc::adapter::{Connector, DesktopIpcAdapter};
use crate::services::codex_desktop_ipc::budget::Deadline;
use crate::services::codex_desktop_ipc::types::{
    ActionReceipt, ActionState, ControlRoute, Delivery, ProtocolError,
};

const THREAD_A: &str = "01a17628-1111-7def-8123-000000000001";
const THREAD_B: &str = "01a17628-1111-7def-8123-000000000002";
const DEVICE_A: &str = "dev-phone-a";
const DEVICE_B: &str = "dev-phone-b";
const ACTION: &str = "act-uia-replay-0001";
const TEXT: &str = "隔离测试：只读回放";
/// 首次 POST 自身登记并进入派发、随后真实 TCP 断连的动作（不预置账本行）。
const FIRST_POST_ACTION: &str = "act-ipc-first-post-disconnect-0001";

/// 与生产 `uia_payload_hash` 同口径的夹具哈希（不触碰生产私有函数）。
fn fixture_hash(text: &str) -> String {
    use sha2::Digest;
    sha2::Sha256::digest(text.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// 建一个真实文件库并初始化 schema/migration（与 `DeviceStore::memory` 同调用序）。
fn file_store(dir: &tempfile::TempDir, name: &str) -> (DeviceStore, std::path::PathBuf) {
    let path = dir.path().join(format!("{name}.sqlite"));
    let conn = Connection::open(&path).expect("建临时 SQLite 文件");
    crate::database::schema::init(&conn).expect("建表");
    crate::database::migration::migrate(&conn).expect("迁移");
    drop(conn);
    (
        DeviceStore::Owned(Arc::new(std::sync::Mutex::new(
            Connection::open(&path).expect("重开临时 SQLite 文件"),
        ))),
        path,
    )
}

/// 从同一路径重开（关闭旧连接 = 应用退出）；schema/migration 幂等。
fn reopen_store(path: &std::path::Path) -> DeviceStore {
    let conn = Connection::open(path).expect("重开同一 SQLite 文件");
    crate::database::schema::init(&conn).expect("建表幂等");
    crate::database::migration::migrate(&conn).expect("迁移幂等");
    DeviceStore::Owned(Arc::new(std::sync::Mutex::new(conn)))
}

/// 取文件库连接的弱引用：用来证明"重开"前旧连接的所有强引用都已释放
/// （即真正模拟应用退出，而不是在旧连接仍开着时再开一条连接）。
fn connection_weak(store: &DeviceStore) -> std::sync::Weak<std::sync::Mutex<Connection>> {
    match store {
        DeviceStore::Owned(conn) => Arc::downgrade(conn),
        DeviceStore::Global => panic!("文件库重开测试只使用自建文件库"),
    }
}

/// 断开 hub 装配产生的 adapter 自引用环：`with_parts_inner` 把
/// `write_right_claim` 源闭包注入 adapter，而该闭包捕获了 `adapter.clone()`
/// 与若干 `DeviceStore` 副本 —— 不清掉则 fixture 销毁后这些强引用仍泄漏，
/// 旧连接永远无法真正关闭（重开测试就不再是"应用退出"语义）。
fn release_adapter_cycle(hub: &CodexControlHub) {
    hub.adapter.set_write_right_claim_source(None);
}

/// 写一台有效设备（鉴权用；`device_valid` 的 TTL 足够长）。
fn pair(store: &DeviceStore, id: &str) {
    let now = chrono::Utc::now().timestamp_millis();
    store.with(|c| {
        persist_device(
            c,
            &NewDevice {
                id: id.into(),
                name: format!("测试设备-{id}"),
                ua: format!("ua-{id}"),
                origin_ip: "127.0.0.1".into(),
                via: String::new(),
                paired_at: now,
            },
        )
        .expect("配对设备落库")
    });
}

/// 回放经过的真实 `RemoteState`：与 `server::test_state` 同缝，仅替换 store 与 hub，
/// 并注入一条 Codex App 会话（使 `codex_app_form` 成立）。
fn replay_state(store: &DeviceStore) -> Arc<RemoteState> {
    replay_state_with_hub(store, CodexControlHub::disabled_with_store(store.clone()))
}

/// 同 [`replay_state`]，但由用例注入 hub（新动作首次 POST 的真实登记/派发回归用
/// 可门控 `DesktopDispatch` 缝；生产装配零改动）。
fn replay_state_with_hub(store: &DeviceStore, hub: CodexControlHub) -> Arc<RemoteState> {
    replay_state_with_hub_and_sessions(store, hub, vec![replay_session()])
}

/// 夹具里的 Codex App 会话（`codex_app_form` 成立用）。
fn replay_session() -> crate::session::Session {
    crate::session::Session {
        id: THREAD_A.into(),
        agent_type: crate::session::AgentType::Codex,
        project_name: "隔离测试".into(),
        project_path: "C:\\tmp\\tuvis-uia-replay".into(),
        title: None,
        git_branch: None,
        github_url: None,
        status: crate::session::SessionStatus::Idle,
        last_message: None,
        last_message_role: None,
        last_message_subagent_report: false,
        flap_from_subagent_activity: false,
        last_activity_at: "2026-11-30T00:00:00Z".into(),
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

/// 会话列表可控版本：`sessions` 为空即证明只读回放不依赖“会话仍在列表”。
fn replay_state_with_hub_and_sessions(
    store: &DeviceStore,
    hub: CodexControlHub,
    sessions: Vec<crate::session::Session>,
) -> Arc<RemoteState> {
    let hub = Arc::new(hub);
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
        codex_control: hub,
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

/// 登记一笔 UIA 动作并落到 `delivery` 指定的终态（均走生产 ActionStore API）。
///
/// `finish_conn` 对 UIA 的 Accepted 要求 phase 已到 `submit_attempted`；夹具按
/// 该前置写 phase（与 `SqliteUiaJournal::settle` 的调用时序一致）。
fn register_uia_action(store: &DeviceStore, device: &str, thread: &str, delivery: Delivery) {
    use crate::services::codex_control::{ActionContext, ActionKind};
    let hub = CodexControlHub::disabled_with_store(store.clone());
    let ctx = ActionContext {
        action_id: ACTION.into(),
        device_id: device.into(),
        device_name: format!("测试设备-{device}"),
        kind: ActionKind::Send,
        key: crate::services::codex_desktop_ipc::types::ThreadKey {
            host_id: "local".into(),
            thread_id: thread.into(),
        },
    };
    let registered = hub
        .router
        .store()
        .register_reserved(
            &ctx,
            ActionKind::Send,
            &fixture_hash(TEXT),
            ControlRoute::DesktopUia,
        )
        .expect("登记 UIA 动作");
    assert!(registered.is_some(), "动作必须登记成功");

    let phase = match delivery {
        Delivery::Accepted => "submit_attempted",
        // "可能改了编辑区、明确没提交"档：phase 已越过 filled 但未到提交前。
        Delivery::NotSent => "filled",
        Delivery::UnknownDelivery | Delivery::Rejected => "submit_attempted",
    };
    store.with(|c| {
        c.execute(
            "UPDATE codex_uia_action_phase SET phase=?2 WHERE action_id=?1",
            rusqlite::params![ACTION, phase],
        )
        .expect("推进夹具阶段")
    });

    let reason = match delivery {
        Delivery::NotSent => Some("uia_restart_editor_may_be_touched"),
        Delivery::Accepted => Some("uia_terminal"),
        Delivery::UnknownDelivery => Some("uia_delivery_unconfirmed"),
        Delivery::Rejected => Some("uia_terminal"),
    };
    let receipt = ActionReceipt {
        action_id: ACTION.into(),
        delivery,
        route: ControlRoute::DesktopUia,
        turn_id: None,
        envelope_id: None,
        reason_code: reason.map(str::to_string),
    };
    hub.router.store().finish(&receipt).expect("落账");
    // 断开 adapter 自引用环：否则本函数创建的 hub 会永久持有 store 副本，
    // 文件重开测试就无法证明"应用退出后旧连接已释放"。
    release_adapter_cycle(&hub);
}

/// 账本表的确定性快照（用于「零写入」对比；不含 remote_devices 的心跳列）。
fn ledger_snapshot(store: &DeviceStore) -> Vec<(String, String, String, String, String)> {
    store.with(|c| {
        let mut stmt = c
            .prepare(
                "SELECT action_id, device_id, thread_id, state, \
                 COALESCE(receipt_json, '') FROM codex_actions ORDER BY seq",
            )
            .expect("查账本快照");
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                ))
            })
            .expect("映射账本快照");
        rows.map(|r| r.expect("快照行")).collect()
    })
}

/// phase 表快照（回放不得改写阶段）。
fn phase_snapshot(store: &DeviceStore) -> Vec<(String, String)> {
    store.with(|c| {
        let mut stmt = c
            .prepare("SELECT action_id, phase FROM codex_uia_action_phase ORDER BY action_id")
            .expect("查 phase 快照");
        let rows = stmt
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
            .expect("映射 phase 快照");
        rows.map(|r| r.expect("快照行")).collect()
    })
}

fn audit_count(store: &DeviceStore) -> i64 {
    store.with(|c| {
        c.query_row("SELECT COUNT(*) FROM write_audit", [], |r| {
            r.get::<_, i64>(0)
        })
        .expect("查审计计数")
    })
}

/// 绕过缓存直接从磁盘文件重新打开连接取快照：验证的是**持久化事实**，
/// 不是某个内存连接看到的视图（对应真实应用的进程重启）。
fn file_ledger_snapshot(path: &std::path::Path) -> Vec<(String, String, String, String, String)> {
    let conn = Connection::open_with_flags(
        path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .expect("只读重开 SQLite 文件");
    let mut stmt = conn
        .prepare(
            "SELECT action_id, device_id, thread_id, state, COALESCE(receipt_json, '') \
             FROM codex_actions ORDER BY seq",
        )
        .expect("查文件账本快照");
    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
            ))
        })
        .expect("映射文件账本快照");
    rows.map(|r| r.expect("快照行")).collect()
}

/// 同文件的 phase 快照（只读重开）。
fn file_phase_snapshot(path: &std::path::Path) -> Vec<(String, String)> {
    let conn = Connection::open_with_flags(
        path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .expect("只读重开 SQLite 文件");
    let mut stmt = conn
        .prepare("SELECT action_id, phase FROM codex_uia_action_phase ORDER BY action_id")
        .expect("查文件 phase 快照");
    let rows = stmt
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
        .expect("映射文件 phase 快照");
    rows.map(|r| r.expect("快照行")).collect()
}

/// 同文件的审计计数（只读重开）。
fn file_audit_count(path: &std::path::Path) -> i64 {
    let conn = Connection::open_with_flags(
        path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .expect("只读重开 SQLite 文件");
    conn.query_row("SELECT COUNT(*) FROM write_audit", [], |r| {
        r.get::<_, i64>(0)
    })
    .expect("查文件审计计数")
}

fn lock_candidate_env() -> std::sync::MutexGuard<'static, ()> {
    super::tests::CANDIDATE_ENV_LOCK
        .lock()
        .unwrap_or_else(|err| err.into_inner())
}

fn cookie(device: &str) -> String {
    format!("{}={device}", crate::remote::gate::device_cookie_name())
}

async fn response_json(response: axum::response::Response) -> (StatusCode, Value) {
    let status = response.status();
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("读回执体")
        .to_bytes();
    let body = serde_json::from_slice(&bytes).expect("回执是 JSON");
    (status, body)
}

/// 经真实 router（含 gate + JSON 提取器 + no-store）发一笔 session-send。
async fn post_send(
    app: &axum::Router,
    device: &str,
    session_id: &str,
    text: &str,
    action_id: &str,
) -> (StatusCode, Value) {
    post_send_with_ticket(app, device, session_id, text, action_id, None).await
}

fn ticket_disposition(store: &DeviceStore, id: &str) -> Option<String> {
    store
        .with(|c| {
            c.query_row(
                "SELECT disposition FROM codex_uia_action_ticket WHERE action_id=?1",
                [id],
                |row| row.get::<_, Option<String>>(0),
            )
        })
        .expect("票据查询")
}

fn mint_ticket(store: &DeviceStore, id: &str, device: &str, thread: &str) -> String {
    let token = crate::remote::random_hex_16();
    let digest = crate::remote::codex_uia_scope::ticket_digest(&token);
    store
        .with(|c| {
            crate::database::dao::codex_actions::mint_uia_ticket_conn(
                c,
                &crate::database::dao::codex_actions::UiaTicketIdentity {
                    action_id: id,
                    digest: &digest,
                    device_id: device,
                    thread_id: thread,
                    host_id: "local",
                },
                crate::services::codex_control::queue::now_ms() + 120_000,
            )
        })
        .unwrap();
    token
}

async fn post_send_with_ticket(
    app: &axum::Router,
    device: &str,
    session_id: &str,
    text: &str,
    action_id: &str,
    ticket: Option<&str>,
) -> (StatusCode, Value) {
    let mut body = serde_json::json!({
        "sessionId": session_id,
        "text": text,
        "actionId": action_id,
        "codexRoute": "desktop_uia",
    });
    if let Some(ticket) = ticket {
        body["actionTicket"] = serde_json::json!(ticket);
    }
    let body = body.to_string();
    let request = axum::http::Request::builder()
        .method("POST")
        .uri("/m/api/v1/session-send")
        .header("content-type", "application/json")
        .header("cookie", cookie(device))
        .body(axum::body::Body::from(body))
        .expect("构造 POST 请求");
    let response = app.clone().oneshot(request).await.expect("router 响应");
    let cache = response
        .headers()
        .get(CACHE_CONTROL)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let (status, json) = response_json(response).await;
    assert_eq!(cache.as_deref(), Some("no-store"), "私有回执禁缓存");
    (status, json)
}

/// 经真实 router（含 gate + Query 提取器）查动作；`uia` 为 true 时附
/// `uia_thread_id`，走 UIA 专属只读投影分支。
async fn get_action(
    app: &axum::Router,
    device: &str,
    action_id: &str,
    thread: Option<&str>,
) -> (StatusCode, Value) {
    let mut uri = format!("/m/api/v1/codex/action?action_id={action_id}");
    if let Some(thread) = thread {
        uri.push_str(&format!("&uia_thread_id={thread}"));
    }
    let request = axum::http::Request::builder()
        .method("GET")
        .uri(uri)
        .header("cookie", cookie(device))
        .body(axum::body::Body::empty())
        .expect("构造 GET 请求");
    let response = app.clone().oneshot(request).await.expect("router 响应");
    let cache = response
        .headers()
        .get(CACHE_CONTROL)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let (status, json) = response_json(response).await;
    assert_eq!(cache.as_deref(), Some("no-store"), "动作状态是私有数据");
    (status, json)
}

/// 调用认证只读回放入口（纯 DB 读；无窗口、无候选开关依赖）。
async fn replay(
    st: &Arc<RemoteState>,
    device: &str,
    thread: &str,
    text: &str,
) -> (StatusCode, Value) {
    let response = crate::remote::codex_uia_send::replay_existing_uia_send(
        st, thread, device, text, ACTION, None,
    )
    .expect("已登记 UIA 动作必须命中回放");
    let (status, body) = response_json(response).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "回放是业务结果，HTTP 恒 200：{body}"
    );
    (status, body)
}

#[tokio::test]
async fn tombstoned_accepted_replays_and_get_preserves_foreground_after_reopen() {
    let _env = lock_candidate_env();
    let dir = tempfile::tempdir().unwrap();
    let (store, path) = file_store(&dir, "foreground-tombstone");
    pair(&store, DEVICE_A);
    register_uia_action(&store, DEVICE_A, THREAD_A, Delivery::Accepted);
    store.with(|c| {
        c.execute(
            "INSERT INTO codex_uia_foreground_attempt(action_id, attempted_at) VALUES (?1, 1)",
            [ACTION],
        )
        .unwrap();
        let now = chrono::Utc::now().timestamp_millis() + 10_000;
        assert_eq!(
            crate::database::dao::codex_actions::tombstone_expired_terminal_conn(c, 0, now, 500)
                .unwrap(),
            1
        );
        assert!(
            crate::database::dao::codex_actions::uia_foreground_attempted_conn(c, ACTION).unwrap()
        );
    });
    drop(store);
    let store = reopen_store(&path);
    let state = replay_state(&store);
    let (_, body) = replay(&state, DEVICE_A, THREAD_A, TEXT).await;
    assert_eq!(body["status"], "desktop_uia_delivered");
    assert_eq!(body["route"], "desktop_uia");
    assert_eq!(body["reasonCode"], "uia_terminal");
    assert_eq!(body["desktopMayHaveBeenForegrounded"], true);
    release_adapter_cycle(&state.codex_control);
    let app = crate::remote::server::router(state);
    let (status, view) = get_action(&app, DEVICE_A, ACTION, Some(THREAD_A)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(view, body);
    assert_eq!(view["receipt"]["delivery"], "accepted");
}

/// 带证据档标记的墓碑：POST 与 GET 都必须给出 observed。
#[tokio::test]
async fn historical_accepted_without_retained_receipt_stays_unknown() {
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = file_store(&dir, "historical-no-receipt");
    pair(&store, DEVICE_A);
    register_uia_action(&store, DEVICE_A, THREAD_A, Delivery::Accepted);
    store.with(|c| {
        c.execute(
            "UPDATE codex_actions SET receipt_json=NULL WHERE action_id=?1",
            [ACTION],
        )
        .unwrap();
        c.execute(
            "DELETE FROM codex_uia_terminal_projection WHERE action_id=?1",
            [ACTION],
        )
        .unwrap();
    });
    let state = replay_state(&store);
    let (_, body) = replay(&state, DEVICE_A, THREAD_A, TEXT).await;
    assert_eq!(body["status"], "desktop_uia_maybe_submitted");
    assert_eq!(body["receipt"]["delivery"], "unknown_delivery");
    assert_eq!(body["reasonCode"], "receipt_missing");
}

#[tokio::test]
async fn tombstoned_observed_replays_and_get_agree_on_observed() {
    let _env = lock_candidate_env();
    let dir = tempfile::tempdir().unwrap();
    let (store, path) = file_store(&dir, "uia-observed-tombstone");
    pair(&store, DEVICE_A);
    // 先造一条真实的 observed 终态行，再触发保留期墓碑。
    register_uia_action(&store, DEVICE_A, THREAD_A, Delivery::Accepted);
    store
        .with(|c| {
            c.execute(
                "UPDATE codex_actions SET receipt_json = json_set(receipt_json, '$.reasonCode', 'desktop_uia_observed')                  WHERE action_id = ?1",
                [ACTION],
            )
            .unwrap();
            let now = crate::services::codex_control::queue::now_ms();
            crate::database::dao::codex_actions::tombstone_expired_terminal_conn(c, 0, now + 1, 100)
                .unwrap();
        });
    let row = store
        .with(|c| crate::database::dao::codex_actions::get_row(c, ACTION))
        .unwrap()
        .unwrap();
    assert!(row.receipt.is_none(), "墓碑必须已清回执");
    assert_eq!(
        row.compat_wire_hash.as_deref(),
        Some("uia_evidence:observed"),
        "证据档位必须被保留"
    );

    drop(store);
    let store = reopen_store(&path);
    let state = replay_state(&store);
    let (_, body) = replay(&state, DEVICE_A, THREAD_A, TEXT).await;
    assert_eq!(body["status"], "desktop_uia_observed");
    assert_eq!(body["reasonCode"], "desktop_uia_observed");
    release_adapter_cycle(&state.codex_control);
    let app = crate::remote::server::router(state);
    let (status, view) = get_action(&app, DEVICE_A, ACTION, Some(THREAD_A)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        view["receipt"]["reasonCode"], "desktop_uia_observed",
        "GET 必须与 POST 同源"
    );
}

#[tokio::test]
async fn tombstoned_not_sent_replays_phase_and_missing_phase_get_is_conservative() {
    let _env = lock_candidate_env();
    for (phase, preserve_receipt, status) in [
        (Some("registered"), true, "desktop_uia_not_touched"),
        (Some("filled"), true, "desktop_uia_touched_not_submitted"),
        (None, true, "desktop_uia_touched_not_submitted"),
        (None, false, "desktop_uia_maybe_submitted"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let (store, path) = file_store(&dir, "not-sent-tombstone");
        pair(&store, DEVICE_A);
        register_uia_action(&store, DEVICE_A, THREAD_A, Delivery::NotSent);
        store.with(|c| {
            if let Some(phase) = phase {
                c.execute(
                    "UPDATE codex_uia_action_phase SET phase=?2 WHERE action_id=?1",
                    rusqlite::params![ACTION, phase],
                )
                .unwrap();
            } else {
                c.execute(
                    "DELETE FROM codex_uia_action_phase WHERE action_id=?1",
                    [ACTION],
                )
                .unwrap();
            }
            assert_eq!(
                crate::database::dao::codex_actions::tombstone_expired_terminal_conn(
                    c,
                    0,
                    chrono::Utc::now().timestamp_millis() + 10_000,
                    500
                )
                .unwrap(),
                1
            );
            if !preserve_receipt {
                c.execute(
                    "DELETE FROM codex_uia_terminal_projection WHERE action_id=?1",
                    [ACTION],
                )
                .unwrap();
            }
        });
        drop(store);
        let store = reopen_store(&path);
        let state = replay_state(&store);
        let (_, body) = replay(&state, DEVICE_A, THREAD_A, TEXT).await;
        assert_eq!(body["status"], status);
        release_adapter_cycle(&state.codex_control);
        let app = crate::remote::server::router(state);
        let (code, view) = get_action(&app, DEVICE_A, ACTION, Some(THREAD_A)).await;
        assert_eq!(code, StatusCode::OK);
        assert_eq!(view, body, "GET 与同 ID POST 必须同档");
        if phase.is_none() {
            assert_eq!(view["uiaEditorMayHoldDraft"], true);
            assert_eq!(
                view["receipt"]["delivery"],
                if preserve_receipt {
                    "not_sent"
                } else {
                    "unknown_delivery"
                }
            );
        }
    }
}

/// 正确归属：同设备 + 同线程 + 同载荷 → 只读回既有结论，且账本/阶段/审计零写入。
#[tokio::test]
async fn replay_with_matching_device_thread_and_payload_returns_recorded_receipt_without_writes() {
    let dir = tempfile::tempdir().expect("临时目录");
    let (store, _) = file_store(&dir, "correct-attribution");
    pair(&store, DEVICE_A);
    pair(&store, DEVICE_B);
    register_uia_action(&store, DEVICE_A, THREAD_A, Delivery::Accepted);

    let st = replay_state(&store);
    let ledger_before = ledger_snapshot(&store);
    let phase_before = phase_snapshot(&store);
    let audit_before = audit_count(&store);

    let (_, body) = replay(&st, DEVICE_A, THREAD_A, TEXT).await;
    assert_eq!(body["status"], "desktop_uia_delivered");
    assert_eq!(body["route"], "desktop_uia");
    assert_eq!(body["actionId"], ACTION);
    assert_eq!(body["draftMayBeKept"], false);
    assert_eq!(body["reasonCode"], "uia_terminal");

    assert_eq!(ledger_snapshot(&store), ledger_before, "回放不得改账本行");
    assert_eq!(phase_snapshot(&store), phase_before, "回放不得改阶段行");
    assert_eq!(audit_count(&store), audit_before, "回放不写审计");
}

/// 跨设备 / 跨线程 / 异载荷：任一归属不符 → 409，绝不回放另一台设备或线程的结论。
#[tokio::test]
async fn replay_rejects_cross_device_cross_thread_and_payload_mismatch() {
    let dir = tempfile::tempdir().expect("临时目录");
    let (store, _) = file_store(&dir, "cross-attribution");
    pair(&store, DEVICE_A);
    pair(&store, DEVICE_B);
    register_uia_action(&store, DEVICE_A, THREAD_A, Delivery::Accepted);
    let st = replay_state(&store);
    let ledger_before = ledger_snapshot(&store);
    let phase_before = phase_snapshot(&store);
    let audit_before = audit_count(&store);

    for (device, thread, text, case) in [
        (DEVICE_B, THREAD_A, TEXT, "另一台设备"),
        (DEVICE_A, THREAD_B, TEXT, "另一条线程"),
        (DEVICE_A, THREAD_A, "换过的正文", "异载荷"),
    ] {
        let response = crate::remote::codex_uia_send::replay_existing_uia_send(
            &st, thread, device, text, ACTION, None,
        )
        .expect("命中既有动作即应由回放入口裁决");
        let (status, body) = response_json(response).await;
        assert_eq!(status, StatusCode::CONFLICT, "{case} 必须 409：{body}");
        assert_eq!(body["error"], "action_conflict", "{case}");
    }

    assert_eq!(ledger_snapshot(&store), ledger_before, "拒绝回放不得改账本");
    assert_eq!(phase_snapshot(&store), phase_before, "拒绝回放不得改阶段");
    assert_eq!(audit_count(&store), audit_before, "拒绝回放不写审计");
}

/// 无活动宿主 / 候选关闭 / 重开数据库：回执逐字相同。
///
/// 回放的权威源是**持久账本**，不是当前窗口采样或候选开关；因此即使
/// `candidate_enabled()` 为 false、且没有任何活动宿主窗口参与，回执仍须一致。
#[tokio::test]
async fn replay_is_identical_after_reopening_database_without_host_or_candidate() {
    let dir = tempfile::tempdir().expect("临时目录");
    let (store, path) = file_store(&dir, "reopen-replay");
    let old_conn = connection_weak(&store);
    pair(&store, DEVICE_A);
    register_uia_action(&store, DEVICE_A, THREAD_A, Delivery::NotSent);

    // 前置条件：候选开关在此测试全程关闭，且没有任何活动宿主窗口参与。
    // 与编排测试的 with_candidate 共用同一把锁——否则并发下环境变量互踩会 flake。
    let _env_guard = super::tests::CANDIDATE_ENV_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    std::env::remove_var("TUVIS_CODEX_UIA_SEND");
    assert!(!crate::remote::codex_uia_send::candidate_enabled());

    // 无活动宿主的具体判据：测试 hub 为 disabled（capable=false，closed profile），
    // 任何 IPC 写能力都不可用；回放仍须独立成立。
    let state_before = replay_state(&store);
    let state_before_weak = Arc::downgrade(&state_before);
    let router_before_weak = Arc::downgrade(&state_before.codex_control.router);
    assert!(
        !state_before.codex_control.send_available(),
        "夹具必须处于「无活动宿主」态：IPC send 不可用"
    );

    let before = replay(&state_before, DEVICE_A, THREAD_A, TEXT).await.1;
    assert_eq!(before["status"], "desktop_uia_touched_not_submitted");
    assert_eq!(before["draftMayBeKept"], true);

    // 关闭连接 = 应用退出：显式释放旧 Router / RemoteState / 所有 DeviceStore
    // 所有者，再重开同一路径 = 新进程读同一份持久账本。
    // 先断开 adapter 自引用环，否则 hub 内闭包仍强持有 store。
    release_adapter_cycle(&state_before.codex_control);
    drop(state_before);
    drop(store);
    assert!(
        router_before_weak.upgrade().is_none(),
        "旧 Router 必须已释放（否则不是真正的应用退出）"
    );
    assert!(
        state_before_weak.upgrade().is_none(),
        "旧 RemoteState 必须已释放"
    );
    assert!(
        old_conn.upgrade().is_none(),
        "旧 DeviceStore 连接必须已释放（所有所有者已显式断开）"
    );

    let reopened = reopen_store(&path);
    let ledger_before = ledger_snapshot(&reopened);
    let phase_before = phase_snapshot(&reopened);
    let state_after = replay_state(&reopened);
    assert!(!state_after.codex_control.send_available());
    let after = replay(&state_after, DEVICE_A, THREAD_A, TEXT).await.1;

    assert_eq!(
        before, after,
        "无宿主 + 候选关闭 + 重开数据库 → 回执逐字相同"
    );
    assert_eq!(
        ledger_snapshot(&reopened),
        ledger_before,
        "重开回放零账本写入"
    );
    assert_eq!(
        phase_snapshot(&reopened),
        phase_before,
        "重开回放零阶段写入"
    );
}

/// 未知动作 / 非 UIA 路由：回放入口返回 None（交由正常路由处理），且不写账本。
#[tokio::test]
async fn replay_ignores_unknown_or_non_uia_actions_without_writes() {
    let dir = tempfile::tempdir().expect("临时目录");
    let (store, _) = file_store(&dir, "no-replay");
    pair(&store, DEVICE_A);
    let st = replay_state(&store);

    // 未知 ID → None。
    assert!(crate::remote::codex_uia_send::replay_existing_uia_send(
        &st,
        THREAD_A,
        DEVICE_A,
        TEXT,
        "act-unknown",
        None,
    )
    .is_none());

    // 同 ID 但路由是 IPC → 不得被 UIA 回放接管。
    {
        use crate::services::codex_control::{ActionContext, ActionKind};
        let hub = CodexControlHub::disabled_with_store(store.clone());
        let ctx = ActionContext {
            action_id: ACTION.into(),
            device_id: DEVICE_A.into(),
            device_name: "测试设备".into(),
            kind: ActionKind::Send,
            key: crate::services::codex_desktop_ipc::types::ThreadKey {
                host_id: "local".into(),
                thread_id: THREAD_A.into(),
            },
        };
        hub.router
            .store()
            .register_reserved(
                &ctx,
                ActionKind::Send,
                &fixture_hash(TEXT),
                ControlRoute::DesktopIpc,
            )
            .expect("登记 IPC 动作");
    }
    let ledger_before = ledger_snapshot(&store);
    let audit_before = audit_count(&store);
    assert!(
        crate::remote::codex_uia_send::replay_existing_uia_send(
            &st, THREAD_A, DEVICE_A, TEXT, ACTION, None
        )
        .is_none(),
        "IPC 动作不得被 UIA 回放误认领"
    );
    assert_eq!(ledger_snapshot(&store), ledger_before);
    assert_eq!(audit_count(&store), audit_before);
}

/// 经真实 HTTP（带已认证 cookie）走 session-send 入口：回放命中后立即返回，
/// 不进入桌面编排；响应带 no-store。
#[tokio::test]
async fn authenticated_http_replay_hits_readonly_entry_and_never_touches_desktop() {
    let _env = lock_candidate_env();
    let dir = tempfile::tempdir().expect("临时目录");
    let (store, _) = file_store(&dir, "http-replay");
    pair(&store, DEVICE_A);
    register_uia_action(&store, DEVICE_A, THREAD_A, Delivery::Accepted);
    let st = replay_state(&store);
    let ledger_before = ledger_snapshot(&store);
    let app = crate::remote::server::router(st.clone());

    let body = serde_json::json!({
        "sessionId": THREAD_A,
        "text": TEXT,
        "actionId": ACTION,
        "codexRoute": "desktop_uia",
    })
    .to_string();
    let request = axum::http::Request::builder()
        .method("POST")
        .uri("/m/api/v1/session-send")
        .header("content-type", "application/json")
        .header("cookie", cookie(DEVICE_A))
        .body(axum::body::Body::from(body))
        .expect("构造请求");
    let response = app.oneshot(request).await.expect("router 响应");
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response
            .headers()
            .get(CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("no-store"),
        "发送回执是私有数据"
    );
    let (_, json) = response_json(response).await;
    assert_eq!(json["status"], "desktop_uia_delivered");
    assert_eq!(json["route"], "desktop_uia");
    assert_eq!(json["actionId"], ACTION);
    assert_eq!(
        ledger_snapshot(&store),
        ledger_before,
        "HTTP 回放零账本写入"
    );
}

/// 真实 router（gate + JSON 提取器 + no-store）的 POST 归属矩阵：只有本机配对设备
/// + 原线程 + 原载荷可回放；跨设备 / 跨线程 / 异载荷一律 409 action_conflict。
/// 断言取自**文件重开**的持久快照，证明任意一条请求都零持久写入。
#[tokio::test]
async fn router_post_replay_isolation_by_device_thread_and_payload() {
    let _env = lock_candidate_env();
    let dir = tempfile::tempdir().expect("临时目录");
    let (store, path) = file_store(&dir, "router-post-replay");
    pair(&store, DEVICE_A);
    pair(&store, DEVICE_B);
    register_uia_action(&store, DEVICE_A, THREAD_A, Delivery::Accepted);
    let st = replay_state(&store);
    let app = crate::remote::server::router(st.clone());

    let ledger_before = file_ledger_snapshot(&path);
    let phase_before = file_phase_snapshot(&path);
    let audit_before = file_audit_count(&path);

    // 正确归属：200 回放既有结论（不经桌面编排）。
    let (status, body) = post_send(&app, DEVICE_A, THREAD_A, TEXT, ACTION).await;
    assert_eq!(status, StatusCode::OK, "正确归属必须回放：{body}");
    assert_eq!(body["status"], "desktop_uia_delivered");
    assert_eq!(body["route"], "desktop_uia");
    assert_eq!(body["actionId"], ACTION);
    assert_eq!(body["draftMayBeKept"], false);

    // 三条越权/漂移请求：均须 409，不得回显他人结论（无 status/route 字段）。
    for (device, thread, text, case) in [
        (DEVICE_B, THREAD_A, TEXT, "另一台配对设备"),
        (DEVICE_A, THREAD_B, TEXT, "另一条线程"),
        (DEVICE_A, THREAD_A, "被替换的正文", "异载荷"),
    ] {
        let (status, body) = post_send(&app, device, thread, text, ACTION).await;
        assert_eq!(status, StatusCode::CONFLICT, "{case} 必须 409：{body}");
        assert_eq!(body["error"], "action_conflict", "{case}");
        assert!(body.get("status").is_none(), "{case} 不得回显回放结论");
        assert!(body.get("route").is_none(), "{case} 不得泄露路由信息");
    }

    assert_eq!(
        file_ledger_snapshot(&path),
        ledger_before,
        "router POST 回放零账本写入"
    );
    assert_eq!(
        file_phase_snapshot(&path),
        phase_before,
        "router POST 回放零阶段写入"
    );
    assert_eq!(
        file_audit_count(&path),
        audit_before,
        "router POST 回放零审计写入"
    );
}

/// 真实 router（gate + Query 提取器 + no-store）的 GET /codex/action?uia_thread_id=
/// 只读投影：属主拿回执；其他配对设备 / 另一条线程一律 404（不给存在性预言机）。
/// 关闭连接重开同一文件库后回执逐字相同，且全程零持久写入（file reopen 快照）。
#[tokio::test]
async fn router_get_action_uia_projection_is_device_and_thread_isolated_across_reopen() {
    let _env = lock_candidate_env();
    let dir = tempfile::tempdir().expect("临时目录");
    let (store, path) = file_store(&dir, "router-get-action");
    let old_conn = connection_weak(&store);
    pair(&store, DEVICE_A);
    pair(&store, DEVICE_B);
    register_uia_action(&store, DEVICE_A, THREAD_A, Delivery::Accepted);
    let state = replay_state(&store);
    let state_weak = Arc::downgrade(&state);
    let router_weak = Arc::downgrade(&state.codex_control.router);
    // 先断开 adapter 自引用环，否则 hub 内闭包仍强持有 store。
    release_adapter_cycle(&state.codex_control);
    let app = crate::remote::server::router(state);

    let ledger_before = file_ledger_snapshot(&path);
    let phase_before = file_phase_snapshot(&path);
    let audit_before = file_audit_count(&path);

    let (status, owner) = get_action(&app, DEVICE_A, ACTION, Some(THREAD_A)).await;
    assert_eq!(status, StatusCode::OK, "属主必须读到回执：{owner}");
    assert_eq!(owner["actionId"], ACTION);
    assert_eq!(owner["state"], "accepted");
    assert_eq!(owner["position"], Value::Null);
    assert_eq!(
        owner["uiaEditorMayHoldDraft"], true,
        "submit_attempted 后编辑区可能留有草稿"
    );
    assert_eq!(owner["uiaNavigationMayHaveOccurred"], false);
    assert_eq!(owner["receipt"]["actionId"], ACTION);
    assert_eq!(owner["receipt"]["delivery"], "accepted");
    assert_eq!(owner["receipt"]["route"], "desktop_uia");
    assert_eq!(owner["receipt"]["reasonCode"], "uia_terminal");

    for (device, thread, case) in [
        (DEVICE_B, THREAD_A, "其他配对设备"),
        (DEVICE_A, THREAD_B, "另一条线程"),
    ] {
        let (status, body) = get_action(&app, device, ACTION, Some(thread)).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{case} 必须 404：{body}");
        assert_eq!(body["error"], "no_action", "{case} 不得给存在性预言机");
        assert!(body.get("receipt").is_none(), "{case} 不得泄露回执");
    }

    assert_eq!(
        file_ledger_snapshot(&path),
        ledger_before,
        "router GET 回放零账本写入"
    );
    assert_eq!(
        file_phase_snapshot(&path),
        phase_before,
        "router GET 回放零阶段写入"
    );
    assert_eq!(
        file_audit_count(&path),
        audit_before,
        "router GET 回放零审计写入"
    );

    // 关闭旧连接 = 应用退出：显式释放旧 Router / RemoteState / 所有 DeviceStore
    // 所有者，再重开同一路径：与 POST 回放共享的持久权威源必须逐字一致。
    // `app` 持有 with_state 的 Arc<RemoteState>，须与 state/store 一并释放。
    drop(app);
    drop(store);
    assert!(
        router_weak.upgrade().is_none(),
        "旧 Router 必须已释放（否则不是真正的应用退出）"
    );
    assert!(state_weak.upgrade().is_none(), "旧 RemoteState 必须已释放");
    assert!(
        old_conn.upgrade().is_none(),
        "旧 DeviceStore 连接必须已释放（所有所有者已显式断开）"
    );

    let reopened = reopen_store(&path);
    let app_after = crate::remote::server::router(replay_state(&reopened));
    let (status, after) = get_action(&app_after, DEVICE_A, ACTION, Some(THREAD_A)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(after, owner, "重开文件库后 GET 投影必须逐字相同");
    assert_eq!(file_ledger_snapshot(&path), ledger_before);
    assert_eq!(file_phase_snapshot(&path), phase_before);
    assert_eq!(file_audit_count(&path), audit_before);
}

// ============================================================
// Task 3 剩余：新动作 HTTP 在途断连——原 ID 只读回放，不重发 / 不入队。
//
// 纪律：
// * 断连发生在**真实 HTTP 传输层**：TcpListener + axum::serve 真监听，客户端在
//   服务端确认已收到请求（探针命中）后直接 `shutdown()` socket。不是 abort
//   awaited task、不是 Body::from_stream 模拟 Err、不是给账本预置回执冒充
//   "已断连"；
// * 在途动作由生产 `ActionStore::register_reserved` 写入（reserved、无回执），
//   与 UIA 真正开始写入前登记的账本形态一致；
// * 断言取自文件重开的持久快照（不是同一连接的内存视图），覆盖账本 / 阶段 /
//   审计三个面，并明确同 ID 与换 ID 重试都不会产生第二条可派发项。
// ============================================================

const DISCONNECT_ACTION: &str = "act-uia-disconnect-inflight";

/// 安装一个中间件探针：每次 `/session-send` 请求**进入 handler 之前**唤醒一次
/// Notify。客户端据此确认"服务端已收到请求"，再断 socket——避免"请求还没到
/// 服务端就断开"的假断连（那种情况下服务端什么都没受理，测不到在途语义）。
fn disconnect_probe_router(
    state: Arc<RemoteState>,
    arrived: Arc<tokio::sync::Notify>,
) -> axum::Router {
    use axum::middleware::from_fn;

    async fn mark(
        arrived: axum::Extension<Arc<tokio::sync::Notify>>,
        req: axum::extract::Request,
        next: axum::middleware::Next,
    ) -> axum::response::Response {
        arrived.notify_one();
        next.run(req).await
    }

    crate::remote::server::router(state)
        .layer(from_fn(mark))
        .layer(axum::Extension(arrived))
}

/// 经真实 TCP 发送一笔 POST；在探针确认服务端已受理后**真断 socket**，不等响应。
async fn post_then_disconnect(port: u16, body: &str, arrived: &tokio::sync::Notify) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .expect("连接本地测试 HTTP 服务");
    let request = format!(
        "POST /m/api/v1/session-send HTTP/1.1\r\n\
         Host: 127.0.0.1:{port}\r\n\
         Cookie: {}\r\n\
         Content-Type: application/json\r\n\
         Content-Length: {}\r\n\
         Connection: close\r\n\r\n{}",
        cookie(DEVICE_A),
        body.len(),
        body
    );
    stream
        .write_all(request.as_bytes())
        .await
        .expect("写出 HTTP 请求");
    // 有界等待"服务端确实收到了请求"，否则本用例的断连发生在服务端受理之前。
    tokio::time::timeout(std::time::Duration::from_secs(10), arrived.notified())
        .await
        .expect("服务端必须收到请求后才允许断连");
    // 真实断连：直接关 socket（不等响应体）。校验服务端确实观察到了 EOF/断连。
    stream.shutdown().await.expect("关闭 socket");
    let mut discarded = Vec::new();
    let _ = stream.read_to_end(&mut discarded).await;
}

/// 登记一笔**在途**（reserved，无回执）的 UIA 动作，模拟真发送已落账、尚未结算。
///
/// 关键：必须经**已经装配好的 state 自己的 store** 登记。若先登记再建
/// `replay_state`，`ActionStore::new` 的启动恢复会把 reserved 行按 phase 结案，
/// 那就成了"预置终态回执"，不再是真在途——本用例明确禁止这种冒充。
fn register_inflight_uia_action(state: &Arc<RemoteState>) {
    use crate::services::codex_control::{ActionContext, ActionKind};
    let store = state.codex_control.router.store().clone();
    let ctx = ActionContext {
        action_id: DISCONNECT_ACTION.into(),
        device_id: DEVICE_A.into(),
        device_name: format!("测试设备-{DEVICE_A}"),
        kind: ActionKind::Send,
        key: crate::services::codex_desktop_ipc::types::ThreadKey {
            host_id: "local".into(),
            thread_id: THREAD_A.into(),
        },
    };
    let registered = store
        .register_reserved(
            &ctx,
            ActionKind::Send,
            &fixture_hash(TEXT),
            ControlRoute::DesktopUia,
        )
        .expect("在途动作登记");
    assert!(registered.is_some(), "reserved 行必须落账");
    let row = state
        .store
        .with(|c| crate::database::dao::codex_actions::get_row(c, DISCONNECT_ACTION))
        .expect("查在途动作")
        .expect("动作必须存在");
    assert_eq!(row.state, ActionState::Reserved, "在途 = 尚未结算");
    assert!(row.receipt.is_none(), "不得预置回执冒充已断连的终态");
    assert!(row.compat_outstanding, "在途必须留有共享屏障");
}

/// 读持久文件中原动作的权威事实：状态 / 回执。队列有无可派发项由
/// `ActionStore::next_queued` 在测试末尾单独断言（队列就是 codex_actions 的
/// `state='queued'` 行，没有独立的队列表）。
fn inflight_projection(path: &std::path::Path) -> (String, Option<String>) {
    let conn = Connection::open_with_flags(
        path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .expect("只读重开 SQLite 文件");
    conn.query_row(
        "SELECT state, receipt_json FROM codex_actions WHERE action_id = ?1",
        [DISCONNECT_ACTION],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
    .expect("读在途动作事实")
}

/// 在途断连后，同 ID 与换 ID 重试都只能得到只读回放/拒绝，不能产生新写动作。
#[tokio::test]
async fn inflight_disconnect_keeps_original_id_readonly_without_resend_or_enqueue() {
    let _env = lock_candidate_env();
    let dir = tempfile::tempdir().expect("临时目录");
    let (store, path) = file_store(&dir, "inflight-disconnect");
    pair(&store, DEVICE_A);
    pair(&store, DEVICE_B);

    // 先建 state（ActionStore::new 的启动恢复在空库上跑），再经它的 store 登记
    // 在途动作——保证 reserved 不会在装配时被恢复逻辑结案。
    let state = replay_state(&store);
    register_inflight_uia_action(&state);
    let arrived = Arc::new(tokio::sync::Notify::new());
    let app = disconnect_probe_router(state.clone(), arrived.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("绑定本地测试端口");
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let ledger_before = file_ledger_snapshot(&path);
    let phase_before = file_phase_snapshot(&path);
    let audit_before = file_audit_count(&path);
    let projected_before = inflight_projection(&path);

    // 真断连：客户端在服务端确认收到请求后关 socket。网络异常在客户端表现为
    // fetch 失败（手机据此把原动作标为结果未知），绝不因此生成新 actionId。
    let body = serde_json::json!({
        "sessionId": THREAD_A,
        "text": TEXT,
        "actionId": DISCONNECT_ACTION,
        "codexRoute": "desktop_uia",
    })
    .to_string();
    post_then_disconnect(port, &body, &arrived).await;

    // 服务端可能因断连放弃回执写出，但持久事实不能退化：原动作仍在册、未结算、
    // 无回执、不可派发。这里从文件重开读，避免同一连接的缓存/未提交视图假象。
    let projected_after_disconnect = inflight_projection(&path);
    assert_eq!(
        projected_after_disconnect, projected_before,
        "HTTP 断连不得改写原动作状态/回执/入队事实"
    );

    // 断连后的重试（同 ID + 同载荷）只走只读回放：返回既有结论，不写账本。
    let (status, replay_body) = post_send(
        &crate::remote::server::router(state.clone()),
        DEVICE_A,
        THREAD_A,
        TEXT,
        DISCONNECT_ACTION,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "回放按业务结果返回 200：{replay_body}"
    );
    assert_eq!(replay_body["actionId"], DISCONNECT_ACTION);
    assert_eq!(replay_body["route"], "desktop_uia");
    // 已登记但未跨提交边界：仍在途，保留原锚，不能推断已经提交或已结案。
    assert_eq!(replay_body["status"], "desktop_uia_in_progress");
    assert_eq!(replay_body["state"], "reserved");
    assert_eq!(replay_body["phase"], "registered");
    assert_eq!(replay_body["receipt"], Value::Null);
    assert_eq!(replay_body["draftMayBeKept"], true);

    // 换设备 / 换线程 / 换载荷重试一律 409：不得借新请求给原动作补发或改派。
    for (device, thread, text, case) in [
        (DEVICE_B, THREAD_A, TEXT, "另一台设备"),
        (DEVICE_A, THREAD_B, TEXT, "另一条线程"),
        (DEVICE_A, THREAD_A, "被替换的正文", "异载荷"),
    ] {
        let (status, rejected) = post_send(
            &crate::remote::server::router(state.clone()),
            device,
            thread,
            text,
            DISCONNECT_ACTION,
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "{case}：{rejected}");
        assert_eq!(rejected["error"], "action_conflict", "{case}");
    }

    // 零写入断言取自文件重开：断连 + 同 ID 只读回放 + 三条越权重试都不得改账本 /
    // 阶段 / 审计。必须在下面的"换 ID 拒绝登记"之前取——那一步正当地写一条
    // rejected 墓碑（不是重发、不是入队），不该被算作"零写入"违规。
    assert_eq!(file_ledger_snapshot(&path), ledger_before, "零持久账本写入");
    assert_eq!(file_phase_snapshot(&path), phase_before, "零阶段写入");
    assert_eq!(file_audit_count(&path), audit_before, "零审计写入");
    assert_eq!(
        inflight_projection(&path),
        projected_before,
        "原动作仍只读在途"
    );

    // 换 ID 重试：同 thread 仍有在途屏障 → register_signed 必须拒绝入队、零新动作。
    // 这里允许写一条 NotSent 墓碑（明确拒绝），但绝不产生可派发项。
    let hub_store = state.codex_control.router.store().clone();
    let new_ctx = crate::services::codex_control::ActionContext {
        action_id: "act-uia-disconnect-new-id".into(),
        device_id: DEVICE_A.into(),
        device_name: format!("测试设备-{DEVICE_A}"),
        kind: crate::services::codex_control::ActionKind::Send,
        key: crate::services::codex_desktop_ipc::types::ThreadKey {
            host_id: "local".into(),
            thread_id: THREAD_A.into(),
        },
    };
    let denied = hub_store
        .register_signed(
            &new_ctx,
            crate::services::codex_control::ActionKind::Send,
            None,
            None,
            &fixture_hash(TEXT),
            Some(TEXT),
            Some(true),
        )
        .expect("新 ID 登记裁决");
    assert_eq!(
        denied.state,
        ActionState::Rejected,
        "在途屏障下新 ID 不得入队"
    );
    assert!(denied.position.is_none());
    let receipt = denied.receipt.expect("拒绝必须带回执");
    assert_eq!(receipt.delivery, Delivery::NotSent);
    assert_eq!(
        receipt.reason_code.as_deref(),
        Some("uia_action_unresolved")
    );

    // 换 ID 的唯一持久痕迹 = 一条 NotSent 墓碑；原动作事实必须逐字不变。
    let after = file_ledger_snapshot(&path);
    assert_eq!(after.len(), ledger_before.len() + 1, "只新增一条拒绝墓碑");
    assert!(after[0] == ledger_before[0], "原在途动作行逐字不变");
    let tombstone = &after[1];
    assert_eq!(tombstone.0, "act-uia-disconnect-new-id");
    assert_eq!(tombstone.3, "rejected");
    assert!(
        tombstone.4.contains("uia_action_unresolved"),
        "拒绝原因必须落到持久回执"
    );
    assert_eq!(
        file_phase_snapshot(&path),
        phase_before,
        "拒绝不入队不改阶段"
    );
    assert_eq!(
        inflight_projection(&path),
        projected_before,
        "原动作仍只读在途"
    );
    assert!(
        hub_store
            .queued_action_by_id("act-uia-disconnect-new-id")
            .unwrap()
            .is_none(),
        "新 ID 不得进入派发队列"
    );
    assert!(
        hub_store
            .next_queued(&crate::services::codex_desktop_ipc::types::ThreadKey {
                host_id: "local".into(),
                thread_id: THREAD_A.into(),
            })
            .unwrap()
            .is_none(),
        "队列不得出现任何可派发项"
    );

    server.abort();
}

// ============================================================
// 首次 POST 自身完成登记 + 进入派发：真实 loopback TCP 在派发门控中断连，
// 同 ID 后续 HTTP 只读，不重发 / 不入队 / 不改路由；账本在文件重开后仍持久。
//
// 与上面 `inflight_disconnect_*` 的区别（复审指出"预置动作不够"）：
// * 本用例起步账本为空，动作由**首个已认证 POST 自己**经生产
//   `ActionStore::register_signed` 登记，并在生产 router 内进入派发；
// * 派发缝是既有 `#[doc(hidden)] CodexControlHub::with_parts` 注入的
//   `DesktopDispatch` 假体（测试代码，零生产改动）。门控在 `send_text`
//   入口，抵达时 reserved 行已落账，客户端此时关闭整条 TCP；
// * 生产 admission / UIA 路径零改动：本用例走 Codex APP → desktop_ipc router，
//   不触发真实 UIA 提供方、不碰桌面、不写 `~/.tuvis`。
// ============================================================

/// 恒败连接器：`CodexControlHub::with_parts` 需要 adapter，但本用例的派发由门控
/// 假体承担；adapter 仅提供 shipped profile 的静态发送门，不建立任何 IPC。
struct TestConnector;

impl Connector for TestConnector {
    fn connect(
        &self,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<
                    Output = Result<
                        crate::services::codex_desktop_ipc::transport::BoxIo,
                        ProtocolError,
                    >,
                > + Send
                + '_,
        >,
    > {
        Box::pin(async {
            Err(ProtocolError::Disconnected(
                "隔离测试：不连接桌面 IPC".into(),
            ))
        })
    }
}

/// 可门控派发假体：`send_text` 先发"已进入派发"信号，再等测试放行。
/// 派发调用次数是"零重发"的权威断言面。
struct GateDispatch {
    arrived: Arc<Semaphore>,
    release: Arc<Semaphore>,
    calls: AtomicUsize,
}

impl GateDispatch {
    fn new() -> Self {
        Self {
            arrived: Arc::new(Semaphore::new(0)),
            release: Arc::new(Semaphore::new(0)),
            calls: AtomicUsize::new(0),
        }
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

impl DesktopDispatch for GateDispatch {
    fn thread_busy(&self, _key: &ThreadKey) -> bool {
        false
    }

    fn send_gate(&self, _key: &ThreadKey) -> SendGate {
        SendGate::Clear
    }

    fn send_text(
        &self,
        _key: &ThreadKey,
        _action_id: &str,
        _composed_text: &str,
        _client_message_id: &str,
        _deadline: Deadline,
    ) -> BoxDispatchFut {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let arrived = self.arrived.clone();
        let release = self.release.clone();
        Box::pin(async move {
            arrived.add_permits(1);
            release.acquire().await.expect("派发门控未被关闭").forget();
            DispatchOutcome {
                delivery: Delivery::UnknownDelivery,
                envelope_id: None,
                turn_id: None,
                // 真实传输已被 TCP 断连切断，客户端无法知道是否已提交——按 unknown
                // 收尾是生产保守方向；reason 仅用于本测试证明回执来自该次派发。
                reason_code: Some("test_tcp_disconnect_while_gated".into()),
                revision: None,
            }
        })
    }

    fn respond(
        &self,
        _key: &ThreadKey,
        _request_key: &str,
        _context_token: &str,
        _action: &PendingAction,
        _action_id: &str,
    ) -> BoxDispatchFut {
        Box::pin(async {
            DispatchOutcome {
                delivery: Delivery::NotSent,
                envelope_id: None,
                turn_id: None,
                reason_code: Some("test_respond_unsupported".into()),
                revision: None,
            }
        })
    }
}

/// 已登记 Windows shipped build 的 profile：静态发送门 `Ok(())`，但不建连接
/// （`TestConnector` 恒败）。派发由门控假体承担。
fn ipc_test_hub(store: &DeviceStore, dispatch: Arc<GateDispatch>) -> CodexControlHub {
    let profile =
        crate::services::codex_desktop_ipc::profile::profile_for("windows", "26.1016.6573.0")
            .expect("Windows 26.1016.6573.0 必须已登记 send 能力");
    let adapter = Arc::new(DesktopIpcAdapter::new(Arc::new(TestConnector), profile));
    CodexControlHub::with_parts(store.clone(), adapter, dispatch, true)
}

/// 轮询到指定动作进入期望状态（派发自结算在独立 tokio task 内完成）。
async fn wait_for_action_state(
    store: &DeviceStore,
    action_id: &str,
    want: ActionState,
) -> crate::database::dao::codex_actions::ActionRow {
    for _ in 0..500 {
        let row = store
            .with(|c| crate::database::dao::codex_actions::get_row(c, action_id))
            .expect("读动作行")
            .expect("动作必须已在账本");
        if row.state == want {
            return row;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("动作 {action_id} 未在 5s 内到达期望状态 {want:?}");
}

/// 真实 loopback HTTP 请求（POST/GET），请求连接独立、`Connection: close`。
async fn http_json_request(
    port: u16,
    method: &str,
    uri: &str,
    device: &str,
    body: Option<&str>,
) -> (StatusCode, Value) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .expect("连接本地测试 HTTP 服务");
    let mut request = format!(
        "{method} {uri} HTTP/1.1\r\n\
         Host: 127.0.0.1:{port}\r\n\
         Cookie: {}\r\n\
         Accept: application/json\r\n\
         Connection: close\r\n",
        cookie(device)
    );
    if let Some(body) = body {
        request.push_str(&format!(
            "Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        ));
    } else {
        request.push_str("\r\n");
    }
    stream
        .write_all(request.as_bytes())
        .await
        .expect("写出 HTTP 请求");
    let mut bytes = Vec::new();
    tokio::time::timeout(Duration::from_secs(10), stream.read_to_end(&mut bytes))
        .await
        .expect("读 HTTP 响应超时")
        .expect("读 HTTP 响应");
    parse_http_json(&bytes)
}

/// 极简 HTTP/1.1 JSON 响应解析（测试只面对 axum 的 `Full` body：Content-Length）。
fn parse_http_json(bytes: &[u8]) -> (StatusCode, Value) {
    let split = bytes
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("HTTP 头结束标记");
    let head = std::str::from_utf8(&bytes[..split]).expect("HTTP 头是 ASCII");
    let mut lines = head.split("\r\n");
    let status: u16 = lines
        .next()
        .expect("HTTP 状态行")
        .split_whitespace()
        .nth(1)
        .expect("HTTP 状态码")
        .parse()
        .expect("HTTP 状态码是数字");
    let headers: Vec<String> = lines.map(|line| line.to_ascii_lowercase()).collect();
    assert!(
        !headers.iter().any(|line| line.contains("chunked")),
        "测试响应不应分块编码"
    );
    let raw_body = &bytes[split + 4..];
    let content_length = headers
        .iter()
        .find_map(|line| line.strip_prefix("content-length:"))
        .map(|value| {
            value
                .trim()
                .parse::<usize>()
                .expect("Content-Length 是数字")
        })
        .expect("JSON 响应必须有 Content-Length");
    let status = StatusCode::from_u16(status).expect("HTTP 状态码合法");
    assert_eq!(
        raw_body.len(),
        content_length,
        "HTTP {status} 响应体长度与 Content-Length 不符"
    );
    if raw_body.is_empty() {
        assert_eq!(
            status,
            StatusCode::FORBIDDEN,
            "仅配对 gate 的 403 允许空响应体"
        );
        return (status, Value::Null);
    }
    let body = serde_json::from_slice(raw_body)
        .unwrap_or_else(|error| panic!("HTTP {status} 响应体必须是 JSON: {error}"));
    (status, body)
}

/// 首个已认证 POST：写出完整请求；等派发门控确认"已登记且已进入派发"后，
/// **关闭整条 TCP 连接**（shutdown 双向 + drop），不等响应。
async fn first_post_then_close_entire_tcp(port: u16, body: &str, arrived: &Arc<Semaphore>) {
    use tokio::io::AsyncWriteExt;

    let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .expect("连接本地测试 HTTP 服务");
    let request = format!(
        "POST /m/api/v1/session-send HTTP/1.1\r\n\
         Host: 127.0.0.1:{port}\r\n\
         Cookie: {}\r\n\
         Content-Type: application/json\r\n\
         Content-Length: {}\r\n\
         Connection: close\r\n\r\n{}",
        cookie(DEVICE_A),
        body.len(),
        body
    );
    stream
        .write_all(request.as_bytes())
        .await
        .expect("写出 HTTP 请求");
    tokio::time::timeout(Duration::from_secs(10), arrived.acquire())
        .await
        .expect("首次 POST 必须在 10s 内到达登记后的派发门")
        .expect("派发门信号")
        .forget();
    // 不是只 shutdown 写半部：把 socket 转回 std 后 **Shutdown::Both** 再 drop，
    // 读写两个方向一起关闭，服务端看到整条连接消失（不是仍能回写响应的半开连接）。
    let std_stream = stream.into_std().expect("转为 std TcpStream");
    std_stream
        .shutdown(std::net::Shutdown::Both)
        .expect("关闭整条 TCP 连接");
    drop(std_stream);
}

/// 从持久文件读取单动作的 (route, state, receipt_json)（只读重开）。
fn file_action_facts(
    path: &std::path::Path,
    action_id: &str,
) -> Option<(String, String, Option<String>)> {
    let conn = Connection::open_with_flags(
        path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .expect("只读重开 SQLite 文件");
    conn.query_row(
        "SELECT route, state, receipt_json FROM codex_actions WHERE action_id = ?1",
        [action_id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )
    .optional()
    .expect("读持久动作事实")
}

/// 文件库中的 (动作行数, 可派发队列行数)。
fn file_action_and_queue_counts(path: &std::path::Path, action_id: &str) -> (i64, i64) {
    let conn = Connection::open_with_flags(
        path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .expect("只读重开 SQLite 文件");
    let actions: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM codex_actions WHERE action_id = ?1",
            [action_id],
            |r| r.get(0),
        )
        .expect("数动作行");
    let queued: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM codex_actions WHERE state = 'queued'",
            [],
            |r| r.get(0),
        )
        .expect("数队列行");
    (actions, queued)
}

/// 首次已认证 POST 自身登记并进入派发 → 整条 TCP 在门控中断连 → 同 ID 后续
/// HTTP（POST 重试 + GET 只读）不得重发、入队或改路由；文件重开后账本仍持久。
#[tokio::test]
async fn first_authenticated_post_registers_then_tcp_disconnect_stays_readonly_with_durable_ledger()
{
    let dir = tempfile::tempdir().expect("临时目录");
    let (store, path) = file_store(&dir, "first-post-disconnect");
    let old_conn = connection_weak(&store);
    pair(&store, DEVICE_A);

    // 回归前提（与旧 seeded 用例的差别）：动作在首个 POST 之前不存在。
    assert!(
        store
            .with(|c| crate::database::dao::codex_actions::get_row(c, FIRST_POST_ACTION))
            .expect("查起步账本")
            .is_none(),
        "首次 POST 前账本必须没有该动作（不是预置夹具）"
    );

    // 候选关闭：真实 router 稳定选 desktop_ipc；与编排测试共用同一把 env 锁。
    let _env_guard = super::tests::CANDIDATE_ENV_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    std::env::remove_var("TUVIS_CODEX_UIA_SEND");
    assert!(!crate::remote::codex_uia_send::candidate_enabled());

    let dispatch = Arc::new(GateDispatch::new());
    let state = replay_state_with_hub(&store, ipc_test_hub(&store, dispatch.clone()));
    let hub_store = state.codex_control.router.store().clone();
    let key = ThreadKey {
        host_id: "local".into(),
        thread_id: THREAD_A.into(),
    };

    let app = crate::remote::server::router(state.clone());
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .expect("绑定 loopback 端口");
    let port = listener.local_addr().expect("读取本地端口").port();
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.expect("loopback 服务运行");
    });

    let body = serde_json::json!({
        "sessionId": THREAD_A,
        "text": TEXT,
        "actionId": FIRST_POST_ACTION,
        "codexRoute": "desktop_ipc",
    })
    .to_string();
    first_post_then_close_entire_tcp(port, &body, &dispatch.arrived).await;

    // 门控抵达 = 首个 POST 的 handler 已经走完真实登记并进入派发。
    let inflight = store
        .with(|c| crate::database::dao::codex_actions::get_row(c, FIRST_POST_ACTION))
        .expect("读在途动作")
        .expect("首个 POST 自身必须登记动作");
    assert_eq!(
        inflight.state,
        ActionState::Reserved,
        "登记后已进入派发（reserved、尚无回执）"
    );
    assert_eq!(inflight.route, ControlRoute::DesktopIpc);
    assert!(inflight.receipt.is_none(), "在途不得预置终态回执");
    assert_eq!(dispatch.calls(), 1, "首个 POST 必须且只能进入派发一次");

    // 放行门控：模拟服务端在 TCP 连接消失后完成派发收尾（unknown）。
    dispatch.release.add_permits(1);
    let settled = wait_for_action_state(&store, FIRST_POST_ACTION, ActionState::Unknown).await;
    let receipt = settled.receipt.expect("unknown 终态必须带回执");
    assert_eq!(receipt.delivery, Delivery::UnknownDelivery);
    assert_eq!(receipt.route, ControlRoute::DesktopIpc);
    assert_eq!(
        receipt.reason_code.as_deref(),
        Some("test_tcp_disconnect_while_gated")
    );
    assert_eq!(dispatch.calls(), 1, "收尾不得二次派发");

    // 同 ID 后续 POST 重试：真实 loopback，只读既有结论，不重发 / 不入队。
    let (status, retry) = http_json_request(
        port,
        "POST",
        "/m/api/v1/session-send",
        DEVICE_A,
        Some(&body),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "同 ID 重试按业务结果 200：{retry}");
    assert_eq!(retry["status"], "desktop_ipc");
    assert_eq!(retry["receipt"]["actionId"], FIRST_POST_ACTION);
    assert_eq!(retry["receipt"]["delivery"], "unknown_delivery");
    assert_eq!(retry["receipt"]["route"], "desktop_ipc");
    assert_eq!(dispatch.calls(), 1, "同 ID HTTP 重试不得重发");

    // 只读动作查询：同 ID 可核对，且不触发派发。
    let (status, view) = http_json_request(
        port,
        "GET",
        &format!("/m/api/v1/codex/action?action_id={FIRST_POST_ACTION}"),
        DEVICE_A,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "只读状态查询必须 200：{view}");
    assert_eq!(view["actionId"], FIRST_POST_ACTION);
    assert_eq!(view["state"], "unknown");
    assert_eq!(view["position"], Value::Null);
    assert_eq!(view["receipt"]["route"], "desktop_ipc");
    assert_eq!(view["receipt"]["delivery"], "unknown_delivery");
    assert_eq!(dispatch.calls(), 1, "只读查询不得重发");

    // 零入队 / 零路由漂移：队列无项，动作不改派 UIA 阶段。
    assert!(
        hub_store.next_queued(&key).expect("查队首").is_none(),
        "不得出现可派发项"
    );
    assert!(
        hub_store
            .queued_action_by_id(FIRST_POST_ACTION)
            .expect("查队列动作")
            .is_none(),
        "原动作不得留在派发队列"
    );
    let final_row = store
        .with(|c| crate::database::dao::codex_actions::get_row(c, FIRST_POST_ACTION))
        .expect("读终态")
        .expect("动作必须在册");
    assert_eq!(final_row.route, ControlRoute::DesktopIpc, "路由不得变化");
    let uia_phase_rows: i64 = store.with(|c| {
        c.query_row(
            "SELECT COUNT(*) FROM codex_uia_action_phase WHERE action_id = ?1",
            [FIRST_POST_ACTION],
            |r| r.get(0),
        )
        .expect("查 UIA 阶段")
    });
    assert_eq!(uia_phase_rows, 0, "不得改派或借用 UIA 阶段");

    // 持久账本：释放所有旧连接后，从同一文件只读重开。
    drop(hub_store);
    server.abort();
    let _ = server.await;
    release_adapter_cycle(&state.codex_control);
    drop(state);
    drop(store);
    assert!(
        old_conn.upgrade().is_none(),
        "旧连接必须已释放（真正的进程级重开）"
    );

    let (route, state, receipt_json) =
        file_action_facts(&path, FIRST_POST_ACTION).expect("重开文件库必须仍有该动作");
    assert_eq!(route, "desktop_ipc", "持久路由不得变化");
    assert_eq!(state, "unknown", "持久终态必须是保守 unknown");
    let durable_receipt: ActionReceipt =
        serde_json::from_str(receipt_json.as_deref().expect("终态必须持久回执"))
            .expect("持久回执是 ActionReceipt JSON");
    assert_eq!(durable_receipt.action_id, FIRST_POST_ACTION);
    assert_eq!(durable_receipt.delivery, Delivery::UnknownDelivery);
    assert_eq!(durable_receipt.route, ControlRoute::DesktopIpc);
    assert_eq!(
        durable_receipt.reason_code.as_deref(),
        Some("test_tcp_disconnect_while_gated")
    );
    let (actions, queued) = file_action_and_queue_counts(&path, FIRST_POST_ACTION);
    assert_eq!(actions, 1, "账本恰一行：零重发/零改派不得产生第二条");
    assert_eq!(queued, 0, "持久队列必须为空");
}

// ============================================================
// desktop_uia 路由：首个 POST 自身登记 + 进入派发 → 真实 TCP 断连 → 只读回放。
//
// 与上面 desktop_ipc 用例的区别：
// * 本用例必须**真开候选**（`TUVIS_CODEX_UIA_SEND=1`）才会选中 `desktop_uia`；
// * 登记走 UIA 自己的 `SqliteUiaJournal::register`（`register_reserved`：动作行 +
//   `codex_uia_action_phase='registered'` + 共享写屏障同一事务）；
// * 真实 UIA 提供方会触桌面，回归里由 `#[cfg(test)]` 注入缝替换为门控假体
//   （`codex_uia_send::set_test_uia_runner`）；HTTP 入口、选路、Journal 全是真的。
// ============================================================

const FIRST_UIA_POST_ACTION: &str = "act-uia-first-post-disconnect-0001";

/// 候选开关的 RAII 守卫：持 env 锁 + 置位；panic 也复位，别污染同进程其它用例。
struct CandidateEnvGuard {
    _lock: std::sync::MutexGuard<'static, ()>,
    root: tempfile::TempDir,
    previous_home: Option<std::ffi::OsString>,
    previous_send: Option<std::ffi::OsString>,
    previous_threads: Option<std::ffi::OsString>,
}

impl CandidateEnvGuard {
    fn enabled() -> Self {
        let lock = super::tests::CANDIDATE_ENV_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let root = tempfile::tempdir().expect("创建隔离数据根");
        let previous_home = std::env::var_os("TUVIS_HOME");
        let previous_send = std::env::var_os("TUVIS_CODEX_UIA_SEND");
        let previous_threads = std::env::var_os("TUVIS_CODEX_UIA_THREADS");
        std::fs::create_dir(root.path().join(".tuvis")).unwrap();
        std::fs::write(
            root.path().join(".tuvis/codex-uia-approved-device"),
            DEVICE_A,
        )
        .unwrap();
        std::env::set_var("TUVIS_HOME", root.path());
        std::env::set_var("TUVIS_CODEX_UIA_SEND", "1");
        // 服务端作用域要求**恰好两条**批准线程；候选开关打开却没有作用域时
        // POST 会以 `uia_scope_invalid` 零写拒绝（这是刻意的 fail-closed）。
        // 因此候选用例必须同时给出 A/B。
        std::env::set_var("TUVIS_CODEX_UIA_THREADS", format!("{THREAD_A},{THREAD_B}"));
        let guard = Self {
            _lock: lock,
            root,
            previous_home,
            previous_send,
            previous_threads,
        };
        assert!(
            super::candidate_enabled(),
            "Windows 调试构建 + 显式开关是本用例的选路前提"
        );
        assert_eq!(
            crate::remote::codex_uia_scope::candidate_data_root_isolated(),
            Ok(())
        );
        crate::remote::codex_uia_scope::set_synthetic_http_proof(true);
        guard
    }
}

impl Drop for CandidateEnvGuard {
    fn drop(&mut self) {
        crate::remote::codex_uia_scope::set_synthetic_http_proof(false);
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
        // TempDir 在恢复环境变量后自动删除。
        let _ = &self.root;
    }
}

#[tokio::test]
async fn candidate_ipc_mismatched_resolved_rollout_is_rejected_before_registration() {
    let _scope = CandidateEnvGuard::enabled();
    let dir = tempfile::tempdir().unwrap();
    let (store, path) = file_store(&dir, "ipc-wrong-resolved-thread");
    pair(&store, DEVICE_A);
    let dispatch = Arc::new(GateDispatch::new());
    let mut state = replay_state_with_hub(&store, ipc_test_hub(&store, dispatch.clone()));
    let root = dir.path().join(".codex");
    std::fs::create_dir(&root).unwrap();
    let db = rusqlite::Connection::open(root.join("state.sqlite")).unwrap();
    db.execute(
        "CREATE TABLE threads(id TEXT PRIMARY KEY,rollout_path TEXT NOT NULL)",
        [],
    )
    .unwrap();
    db.execute(
        "INSERT INTO threads VALUES (?1,?2)",
        rusqlite::params![
            THREAD_A,
            format!("rollout-2026-12-02T00-00-00-{THREAD_B}.jsonl")
        ],
    )
    .unwrap();
    let home = dir.path().to_string_lossy().into_owned();
    Arc::get_mut(&mut state).unwrap().home_source = Box::new(move || Some(home.clone()));
    let app = crate::remote::server::router(state);
    let get = axum::http::Request::builder()
        .uri(format!("/m/api/v1/session-send-info?session_id={THREAD_A}"))
        .header("cookie", cookie(DEVICE_A))
        .body(axum::body::Body::empty())
        .unwrap();
    let (status, info) = response_json(app.clone().oneshot(get).await.unwrap()).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(info["injectable"], false);
    assert_eq!(info["reasonCode"], "codex_candidate_thread_mismatch");
    let action = "ipc-wrong-thread-action";
    let post = axum::http::Request::builder().method("POST").uri("/m/api/v1/session-send")
        .header("cookie",cookie(DEVICE_A)).header("content-type","application/json")
        .body(axum::body::Body::from(serde_json::json!({"sessionId":THREAD_A,"actionId":action,"codexRoute":"desktop_ipc","text":TEXT}).to_string())).unwrap();
    let (status, reply) = response_json(app.oneshot(post).await.unwrap()).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(reply["reasonCode"], info["reasonCode"]);
    assert!(file_action_facts(&path, action).is_none());
    assert_eq!(dispatch.calls(), 0);
}

#[tokio::test]
async fn candidate_ipc_first_dispatch_keeps_the_already_approved_key() {
    let _scope = CandidateEnvGuard::enabled();
    let dir = tempfile::tempdir().unwrap();
    let (store, path) = file_store(&dir, "ipc-frozen-key");
    pair(&store, DEVICE_A);
    let dispatch = Arc::new(GateDispatch::new());
    dispatch.release.add_permits(1);
    let mut state = replay_state_with_hub(&store, ipc_test_hub(&store, dispatch.clone()));
    let root = dir.path().join(".codex");
    std::fs::create_dir(&root).unwrap();
    let db = rusqlite::Connection::open(root.join("state.sqlite")).unwrap();
    db.execute(
        "CREATE TABLE threads(id TEXT PRIMARY KEY,rollout_path TEXT NOT NULL)",
        [],
    )
    .unwrap();
    let home = dir.path().to_string_lossy().into_owned();
    Arc::get_mut(&mut state).unwrap().home_source = Box::new(move || Some(home.clone()));
    let session = replay_session();
    let key = crate::remote::codex_ipc::resolve_candidate_send_key(&state, &session).unwrap();
    assert_eq!(key.thread_id, THREAD_A);
    // 资格已通过后改变映射。若首派重新解析，它会错误地写入 B。
    db.execute(
        "INSERT INTO threads VALUES (?1,?2)",
        rusqlite::params![
            THREAD_A,
            format!("rollout-2026-12-02T00-00-00-{THREAD_B}.jsonl")
        ],
    )
    .unwrap();
    let id = "ipc-frozen-key-action";
    let response = crate::remote::codex_ipc::session_send_via_hub(
        &state,
        &session,
        Some(key),
        DEVICE_A,
        "test device",
        TEXT,
        id,
        false,
        false,
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert!(file_action_facts(&path, id).is_some());
    let row = store
        .with(|c| crate::database::dao::codex_actions::get_row(c, id))
        .unwrap()
        .unwrap();
    assert_eq!(row.thread_id, THREAD_A);
    assert_eq!(dispatch.calls(), 1);
}

#[tokio::test]
async fn uia_pin_pairing_is_unique_and_cookie_namespaces_are_independent() {
    use axum::{body::Body, extract::ConnectInfo, http::header};
    async fn pair_pin(app: &axum::Router, port: u16) -> String {
        let req = axum::http::Request::builder()
            .method("POST")
            .uri(format!("http://127.0.0.1:{port}/m/api/v1/pair/pin"))
            .header(header::USER_AGENT, "same-browser-and-network")
            .header(header::CONTENT_TYPE, "application/json")
            .extension(ConnectInfo(
                "127.0.0.1:43210".parse::<std::net::SocketAddr>().unwrap(),
            ))
            .body(Body::from(r#"{"pin":"1234"}"#))
            .unwrap();
        let res = app.clone().oneshot(req).await.unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        res.headers()[header::SET_COOKIE]
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_string()
    }
    async fn fetch(app: &axum::Router, port: u16, jar: &str) -> StatusCode {
        let req = axum::http::Request::builder()
            .uri(format!(
                "http://127.0.0.1:{port}/m/api/v1/session-send-info?session_id={THREAD_A}"
            ))
            .header(header::COOKIE, jar)
            .body(Body::empty())
            .unwrap();
        app.clone().oneshot(req).await.unwrap().status()
    }
    let dir = tempfile::tempdir().unwrap();
    let (daily, _) = file_store(&dir, "daily-cookie");
    let (candidate, _) = file_store(&dir, "candidate-cookie");
    let (normal_app, daily_cookie) = {
        let _env = lock_candidate_env();
        let app = crate::remote::server::router(replay_state(&daily));
        let cookie = pair_pin(&app, 9420).await;
        (app, cookie)
    };
    assert!(daily_cookie.starts_with("mam_device="));
    let scope = CandidateEnvGuard::enabled();
    let app = crate::remote::server::router(replay_state(&candidate));
    let first = pair_pin(&app, 9421).await;
    let (_, approved_device) = first.split_once('=').unwrap();
    std::fs::write(
        scope.root.path().join(".tuvis/codex-uia-approved-device"),
        approved_device,
    )
    .unwrap();
    let second = pair_pin(&app, 9421).await;
    assert_ne!(
        first, second,
        "同 UA/IP 的独立 Cookie 容器不能继承已批准身份"
    );
    assert!(first.starts_with("mam_uia_candidate_device="));
    assert!(second.starts_with("mam_uia_candidate_device="));
    let jar = format!("{daily_cookie}; {first}");
    assert_eq!(fetch(&app, 9421, &jar).await, StatusCode::OK);
    assert_eq!(fetch(&app, 9421, &second).await, StatusCode::FORBIDDEN);
    assert_eq!(
        fetch(&app, 9421, &daily_cookie).await,
        StatusCode::FORBIDDEN
    );
    drop(scope);
    let _env = lock_candidate_env();
    assert_eq!(fetch(&normal_app, 9420, &jar).await, StatusCode::OK);
    assert_eq!(
        fetch(&normal_app, 9420, &first).await,
        StatusCode::FORBIDDEN
    );
}

#[tokio::test]
async fn uia_paired_but_unbound_device_and_disallowed_routes_never_touch_sources() {
    let env = CandidateEnvGuard::enabled();
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = file_store(&dir, "uia-route-fence");
    pair(&store, DEVICE_A);
    pair(&store, DEVICE_B);
    let mut state = replay_state(&store);
    let count = Arc::new(AtomicUsize::new(0));
    let st = Arc::get_mut(&mut state).unwrap();
    let archive_open = count.clone();
    st.archive_source = Box::new(move || {
        archive_open.fetch_add(1, Ordering::SeqCst);
        Vec::new()
    });
    let archive_delete = count.clone();
    st.archive_delete = Arc::new(move |_| {
        archive_delete.fetch_add(1, Ordering::SeqCst);
        0
    });
    let path_scan = count.clone();
    st.path_source = Box::new(move |_, _, _| {
        path_scan.fetch_add(1, Ordering::SeqCst);
        (Vec::new(), false)
    });
    let upload_root = count.clone();
    st.home_source = Box::new(move || {
        upload_root.fetch_add(1, Ordering::SeqCst);
        None
    });
    let file_open = count.clone();
    let app = crate::remote::server::router_with_file_roots(
        state.clone(),
        Arc::new(move || {
            file_open.fetch_add(1, Ordering::SeqCst);
            Ok(Vec::new())
        }),
    );
    let request = |method, path: String, device| {
        axum::http::Request::builder()
            .method(method)
            .uri(path)
            .header("cookie", cookie(device))
            .body(axum::body::Body::empty())
            .unwrap()
    };
    let info = format!("/m/api/v1/session-send-info?session_id={THREAD_A}");
    let marker = env.root.path().join(".tuvis/codex-uia-approved-device");
    std::fs::remove_file(&marker).unwrap();
    assert_eq!(
        app.clone()
            .oneshot(request("GET", info.clone(), DEVICE_A))
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    std::fs::write(&marker, DEVICE_A).unwrap();
    assert_eq!(
        app.clone()
            .oneshot(request("GET", info, DEVICE_B))
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    for (method, path) in [
        (
            "GET",
            format!("/m/api/v1/file?session_id={THREAD_A}&path=never-open"),
        ),
        (
            "GET",
            format!("/m/api/v1/session-files?session_id={THREAD_A}"),
        ),
        (
            "POST",
            format!("/m/api/v1/session-attachment?session_id={THREAD_A}"),
        ),
        ("GET", "/m/api/v1/sessions-archived".into()),
        (
            "DELETE",
            format!("/m/api/v1/sessions-archived?session_id={THREAD_A}"),
        ),
        (
            "DELETE",
            "/m/api/v1/sessions-archived?instanceId=foreign".into(),
        ),
        ("DELETE", "/m/api/v1/sessions-archived".into()),
        ("POST", "/m/api/v1/session-approve".into()),
    ] {
        assert_eq!(
            app.clone()
                .oneshot(request(method, path, DEVICE_A))
                .await
                .unwrap()
                .status(),
            StatusCode::FORBIDDEN
        );
    }
    assert_eq!(count.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn uia_get_seals_expired_ticket_and_late_post_does_not_register() {
    let _env = CandidateEnvGuard::enabled();
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = file_store(&dir, "expired-signed-ticket");
    pair(&store, DEVICE_A);
    let state = replay_state(&store);
    let app = crate::remote::server::router(state.clone());
    let id = "expired-original-action";
    let ticket = mint_ticket(&store, id, DEVICE_A, THREAD_A);
    store
        .with(|c| {
            c.execute(
                "UPDATE codex_uia_action_ticket SET expires_at=0 WHERE action_id=?1",
                [id],
            )
        })
        .unwrap();
    let query = |thread: &str, token: Option<&str>| {
        let suffix = token
            .map(|t| format!("&action_ticket={t}"))
            .unwrap_or_default();
        axum::http::Request::builder()
            .uri(format!(
                "/m/api/v1/codex/action?action_id={id}&uia_thread_id={thread}{suffix}"
            ))
            .header("cookie", cookie(DEVICE_A))
            .body(axum::body::Body::empty())
            .unwrap()
    };
    for (thread, token) in [
        (THREAD_A, None),
        (THREAD_B, Some(ticket.as_str())),
        (THREAD_A, Some("wrong")),
    ] {
        assert_eq!(
            app.clone()
                .oneshot(query(thread, token))
                .await
                .unwrap()
                .status(),
            StatusCode::NOT_FOUND
        );
    }
    let (status, before) = response_json(
        app.clone()
            .oneshot(query(THREAD_A, Some(&ticket)))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(before["status"], "desktop_uia_not_touched");
    assert_eq!(before["reasonCode"], "uia_action_never_registered");
    let (_, late) = post_send_with_ticket(&app, DEVICE_A, THREAD_A, TEXT, id, Some(&ticket)).await;
    // 迟到 POST 与 GET 统一终态：完全匹配的过期原票 + 事务内无行。
    assert_eq!(late["status"], "desktop_uia_not_touched");
    assert_eq!(late["reasonCode"], "uia_action_never_registered");
    assert_eq!(late["receipt"]["delivery"], "not_sent");
    let (_, after) =
        response_json(app.oneshot(query(THREAD_A, Some(&ticket))).await.unwrap()).await;
    assert_eq!(after, before);
    assert!(store
        .with(|c| crate::database::dao::codex_actions::get_row(c, id))
        .unwrap()
        .is_none());
}

/// 与上一条互逆：POST 先到也必须封印并返回 GET 同一终态。
#[tokio::test]
async fn uia_expired_ticket_late_post_first_seals_and_get_is_identical() {
    let _env = CandidateEnvGuard::enabled();
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = file_store(&dir, "expired-signed-ticket-post-first");
    pair(&store, DEVICE_A);
    let state = replay_state(&store);
    let app = crate::remote::server::router(state);
    let id = "expired-post-first-action";
    let ticket = mint_ticket(&store, id, DEVICE_A, THREAD_A);
    store
        .with(|c| {
            c.execute(
                "UPDATE codex_uia_action_ticket SET expires_at=0 WHERE action_id=?1",
                [id],
            )
        })
        .unwrap();
    let (status, post) =
        post_send_with_ticket(&app, DEVICE_A, THREAD_A, TEXT, id, Some(&ticket)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(post["status"], "desktop_uia_not_touched");
    assert_eq!(post["reasonCode"], "uia_action_never_registered");
    assert_eq!(post["state"], "rejected");
    assert_eq!(post["receipt"]["delivery"], "not_sent");
    let query = axum::http::Request::builder()
        .uri(format!(
            "/m/api/v1/codex/action?action_id={id}&uia_thread_id={THREAD_A}&action_ticket={ticket}"
        ))
        .header("cookie", cookie(DEVICE_A))
        .body(axum::body::Body::empty())
        .unwrap();
    let (status, get) = response_json(app.oneshot(query).await.unwrap()).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(get, post, "POST 先/GET 后必须逐字同形");
    assert!(store
        .with(|c| crate::database::dao::codex_actions::get_row(c, id))
        .unwrap()
        .is_none());
    let disposition = store
        .with(|c| {
            c.query_row(
                "SELECT disposition FROM codex_uia_action_ticket WHERE action_id=?1",
                [id],
                |row| row.get::<_, Option<String>>(0),
            )
        })
        .unwrap();
    assert_eq!(disposition.as_deref(), Some("expired"));
}

/// 占锁时同一过期原票：POST 必须仍先封印并返回 GET 同一终态，而不是 busy。
#[tokio::test]
async fn uia_expired_ticket_seals_before_single_flight_busy() {
    let _env = CandidateEnvGuard::enabled();
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = file_store(&dir, "expired-lock-held");
    pair(&store, DEVICE_A);
    let app = crate::remote::server::router(replay_state(&store));
    let id = "expired-lock-held-action";
    let ticket = mint_ticket(&store, id, DEVICE_A, THREAD_A);
    store
        .with(|c| {
            c.execute(
                "UPDATE codex_uia_action_ticket SET expires_at=0 WHERE action_id=?1",
                [id],
            )
        })
        .unwrap();
    let _held = super::uia_host_single_flight()
        .clone()
        .try_lock_owned()
        .expect("测试先占住单飞锁");
    let (status, post) =
        post_send_with_ticket(&app, DEVICE_A, THREAD_A, TEXT, id, Some(&ticket)).await;
    assert_eq!(status, StatusCode::OK, "{post}");
    assert_eq!(post["status"], "desktop_uia_not_touched");
    assert_eq!(post["reasonCode"], "uia_action_never_registered");
    drop(_held);
    let query = axum::http::Request::builder()
        .uri(format!(
            "/m/api/v1/codex/action?action_id={id}&uia_thread_id={THREAD_A}&action_ticket={ticket}"
        ))
        .header("cookie", cookie(DEVICE_A))
        .body(axum::body::Body::empty())
        .unwrap();
    let (status, get) = response_json(app.oneshot(query).await.unwrap()).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(get, post);
}

/// 生产写闸关闭时同一过期原票：POST 仍返回 GET 的封印终态，不早退成写闸拒绝。
#[tokio::test]
async fn uia_expired_ticket_seals_before_write_proof_gate() {
    let _env = CandidateEnvGuard::enabled();
    crate::remote::codex_uia_scope::set_synthetic_http_proof(false);
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = file_store(&dir, "expired-write-gate-off");
    pair(&store, DEVICE_A);
    let app = crate::remote::server::router(replay_state(&store));
    let id = "expired-write-gate-action";
    let ticket = mint_ticket(&store, id, DEVICE_A, THREAD_A);
    store
        .with(|c| {
            c.execute(
                "UPDATE codex_uia_action_ticket SET expires_at=0 WHERE action_id=?1",
                [id],
            )
        })
        .unwrap();
    let (status, post) =
        post_send_with_ticket(&app, DEVICE_A, THREAD_A, TEXT, id, Some(&ticket)).await;
    assert_eq!(status, StatusCode::OK, "{post}");
    assert_eq!(post["status"], "desktop_uia_not_touched");
    assert_eq!(post["reasonCode"], "uia_action_never_registered");
    let query = axum::http::Request::builder()
        .uri(format!(
            "/m/api/v1/codex/action?action_id={id}&uia_thread_id={THREAD_A}&action_ticket={ticket}"
        ))
        .header("cookie", cookie(DEVICE_A))
        .body(axum::body::Body::empty())
        .unwrap();
    let (status, get) = response_json(app.oneshot(query).await.unwrap()).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(get, post);
}

/// 候选范围变更后原线程移出批准名单：POST/GET 都必须被围栏拒绝，且不得封印票据。
#[tokio::test]
async fn uia_expired_ticket_scope_fence_prevents_seal() {
    let _env = CandidateEnvGuard::enabled();
    std::env::set_var(
        "TUVIS_CODEX_UIA_THREADS",
        format!("{THREAD_B},01a17628-1111-7def-8123-000000000099"),
    );
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = file_store(&dir, "expired-scope-fence");
    pair(&store, DEVICE_A);
    let app = crate::remote::server::router(replay_state(&store));
    let id = "expired-scope-fence-action";
    let ticket = mint_ticket(&store, id, DEVICE_A, THREAD_A);
    store
        .with(|c| {
            c.execute(
                "UPDATE codex_uia_action_ticket SET expires_at=0 WHERE action_id=?1",
                [id],
            )
        })
        .unwrap();
    let (status, post) =
        post_send_with_ticket(&app, DEVICE_A, THREAD_A, TEXT, id, Some(&ticket)).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{post}");
    assert_eq!(ticket_disposition(&store, id), None, "围栏拒绝不得封印票据");
    let query = axum::http::Request::builder()
        .uri(format!(
            "/m/api/v1/codex/action?action_id={id}&uia_thread_id={THREAD_A}&action_ticket={ticket}"
        ))
        .header("cookie", cookie(DEVICE_A))
        .body(axum::body::Body::empty())
        .unwrap();
    assert_eq!(
        app.oneshot(query).await.unwrap().status(),
        StatusCode::NOT_FOUND,
        "GET 同样被候选范围围栏拒绝"
    );
    assert_eq!(ticket_disposition(&store, id), None);
}

/// 非空 instanceId 的无效请求不得触发过期原票封印；随后合法 GET 才封印。
#[tokio::test]
async fn uia_expired_ticket_invalid_instance_does_not_seal() {
    let _env = CandidateEnvGuard::enabled();
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = file_store(&dir, "expired-invalid-instance");
    pair(&store, DEVICE_A);
    let app = crate::remote::server::router(replay_state(&store));
    let id = "expired-invalid-instance-action";
    let ticket = mint_ticket(&store, id, DEVICE_A, THREAD_A);
    store
        .with(|c| {
            c.execute(
                "UPDATE codex_uia_action_ticket SET expires_at=0 WHERE action_id=?1",
                [id],
            )
        })
        .unwrap();
    let body = serde_json::json!({
        "sessionId": THREAD_A,
        "text": TEXT,
        "actionId": id,
        "actionTicket": ticket,
        "codexRoute": "desktop_uia",
        "instanceId": "foreign-instance",
    })
    .to_string();
    let request = axum::http::Request::builder()
        .method("POST")
        .uri("/m/api/v1/session-send")
        .header("content-type", "application/json")
        .header("cookie", cookie(DEVICE_A))
        .body(axum::body::Body::from(body))
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        ticket_disposition(&store, id),
        None,
        "错误 instance 不得封印"
    );
    // 合法 GET 仍能封印并返回统一终态。
    let query = axum::http::Request::builder()
        .uri(format!(
            "/m/api/v1/codex/action?action_id={id}&uia_thread_id={THREAD_A}&action_ticket={ticket}"
        ))
        .header("cookie", cookie(DEVICE_A))
        .body(axum::body::Body::empty())
        .unwrap();
    let (status, get) = response_json(app.oneshot(query).await.unwrap()).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(get["reasonCode"], "uia_action_never_registered");
    assert_eq!(ticket_disposition(&store, id).as_deref(), Some("expired"));
}

#[tokio::test]
async fn uia_real_proof_unavailable_declines_new_ticket_and_post() {
    let _env = CandidateEnvGuard::enabled();
    crate::remote::codex_uia_scope::set_synthetic_http_proof(false);
    let dir = tempfile::tempdir().unwrap();
    let (store, path) = file_store(&dir, "uia-proof-unavailable");
    pair(&store, DEVICE_A);
    let state = replay_state(&store);
    let app = crate::remote::server::router(state);
    let request = axum::http::Request::builder()
        .uri(format!("/m/api/v1/session-send-info?session_id={THREAD_A}"))
        .header("cookie", cookie(DEVICE_A))
        .body(axum::body::Body::empty())
        .unwrap();
    let (status, info) = response_json(app.clone().oneshot(request).await.unwrap()).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(info["injectable"], false);
    assert_eq!(info["reasonCode"], "uia_thread_proof_unavailable");
    assert_eq!(info["route"], "desktop_uia");
    assert!(info.get("actionTicket").is_none());
    assert!(info.get("actionId").is_none());
    let before = file_ledger_snapshot(&path);
    let (status, body) = post_send(&app, DEVICE_A, THREAD_A, TEXT, "no-proof").await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["reasonCode"], "uia_thread_proof_unavailable");
    assert_eq!(file_ledger_snapshot(&path), before);
    assert_eq!(
        store
            .with(
                |c| c.query_row("SELECT COUNT(*) FROM codex_uia_action_ticket", [], |r| r
                    .get::<_, i64>(0))
            )
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn uia_send_info_allows_candidate_until_unresolved_barrier() {
    let _guard = CandidateEnvGuard::enabled();
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = file_store(&dir, "send-info-uia");
    pair(&store, DEVICE_A);
    let state = replay_state(&store);
    let app = crate::remote::server::router(state.clone());
    async fn get_info(app: &axum::Router) -> (StatusCode, Value) {
        let request = axum::http::Request::builder()
            .uri(format!("/m/api/v1/session-send-info?session_id={THREAD_A}"))
            .header("cookie", cookie(DEVICE_A))
            .body(axum::body::Body::empty())
            .unwrap();
        response_json(app.clone().oneshot(request).await.unwrap()).await
    }
    let (status, info) = get_info(&app).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(info["injectable"], true);
    assert_eq!(info["route"], "desktop_uia");
    assert_eq!(info["visibility"], "after_refresh");
    assert_eq!(info["channels"], serde_json::json!(["desktop_uia"]));
    let action_id = info["actionId"].as_str().expect("服务端签发 actionId");
    let token = info["actionTicket"].as_str().expect("服务端签发原票");
    let digest = crate::remote::codex_uia_scope::ticket_digest(token);
    assert_eq!(info["hostId"], "local");
    assert_eq!(
        info["pairingScope"],
        crate::remote::codex_uia_scope::pairing_scope(DEVICE_A)
    );
    assert_ne!(info["pairingScope"], DEVICE_A);
    use crate::database::dao::codex_actions as dao;
    assert_eq!(
        store
            .with(|c| dao::uia_ticket_status_conn(
                c,
                &dao::UiaTicketIdentity {
                    action_id,
                    digest: &digest,
                    device_id: DEVICE_A,
                    thread_id: THREAD_A,
                    host_id: "local",
                },
                crate::services::codex_control::queue::now_ms()
            ))
            .unwrap(),
        dao::UiaTicketStatus::Valid
    );
    let zero_write = serde_json::json!({
        "sessionId":THREAD_A,"text":TEXT,"actionId":action_id,
        "actionTicket":token,"codexRoute":"desktop_uia","queueOnly":true,
    });
    let request = axum::http::Request::builder()
        .method("POST")
        .uri("/m/api/v1/session-send")
        .header("cookie", cookie(DEVICE_A))
        .header("content-type", "application/json")
        .body(axum::body::Body::from(zero_write.to_string()))
        .unwrap();
    let (status, first) = response_json(app.clone().oneshot(request).await.unwrap()).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(first["status"], "desktop_uia_not_touched");
    let (status, replay) =
        post_send_with_ticket(&app, DEVICE_A, THREAD_A, TEXT, action_id, Some(token)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(first, replay, "同 ID 晚到 POST 不得接触桌面");
    let (_, checked) = get_action(&app, DEVICE_A, action_id, Some(THREAD_A)).await;
    assert_eq!(first, checked, "首包、回放与查询同投影");
    let (_, other_info) = get_info(&app).await;
    let (status, _) = post_send_with_ticket(
        &app,
        DEVICE_A,
        THREAD_A,
        TEXT,
        action_id,
        other_info["actionTicket"].as_str(),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "换票不得复用旧动作 ID");
    let (status, _) = get_action(&app, DEVICE_A, action_id, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "缺原线程不可走通用动作查询");
    let adapt = axum::http::Request::builder()
        .uri(format!("/m/api/v1/codex/adapt-status?sessionId={THREAD_A}"))
        .header("cookie", cookie(DEVICE_A))
        .body(axum::body::Body::empty())
        .unwrap();
    let (status, adapt) = response_json(app.clone().oneshot(adapt).await.unwrap()).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(adapt["sessionId"], THREAD_A);
    for query in [
        format!("sessionId={THREAD_A}&sessionId={THREAD_B}"),
        format!("sessionId={THREAD_A}&session_id={THREAD_B}"),
        "sessionId=outside".into(),
    ] {
        let request = axum::http::Request::builder()
            .uri(format!("/m/api/v1/codex/adapt-status?{query}"))
            .header("cookie", cookie(DEVICE_A))
            .body(axum::body::Body::empty())
            .unwrap();
        assert_eq!(
            app.clone().oneshot(request).await.unwrap().status(),
            StatusCode::FORBIDDEN
        );
    }
    register_inflight_uia_action(&state);
    let (status, blocked) = get_info(&app).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(blocked["injectable"], false);
    assert_eq!(blocked["route"], "desktop_uia");
    assert_eq!(blocked["reasonCode"], "uia_action_unresolved");
    assert_eq!(blocked["pairingScope"], info["pairingScope"]);
    assert_eq!(blocked["hostId"], info["hostId"]);
    assert!(blocked.get("actionTicket").is_none());
    release_adapter_cycle(&state.codex_control);
}

/// 注入缝的 RAII 守卫：panic 也要撤掉假派发器。
struct UiaRunnerGuard;

impl Drop for UiaRunnerGuard {
    fn drop(&mut self) {
        super::set_test_uia_runner(None);
    }
}

#[tokio::test]
async fn uia_http_settle_failure_returns_unknown_delivery() {
    use super::UiaJournal;
    let _env = CandidateEnvGuard::enabled();
    let _runner_guard = UiaRunnerGuard;
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = file_store(&dir, "settle-failure-http");
    pair(&store, DEVICE_A);
    let state = replay_state(&store);
    store.with(|c| c.execute_batch("CREATE TRIGGER reject_uia_terminal BEFORE UPDATE OF state ON codex_actions WHEN NEW.state = 'rejected' BEGIN SELECT RAISE(FAIL, 'test settle failure'); END;").unwrap());
    super::set_test_uia_runner(Some(Arc::new(|journal, _, text, action_id| {
        assert!(journal.register(action_id, &super::uia_payload_hash(text)));
        assert_eq!(journal.consume_ticket_after_register(action_id), Ok(()));
        assert!(!journal.settle(
            action_id,
            super::UiaSendVerdict::NotTouched,
            Some("uia_pending_request")
        ));
        super::UiaSendReport {
            verdict: super::UiaSendVerdict::NotTouched,
            phase: super::UiaPhase::Registered,
            refusal: Some(super::UiaSendRefusal::Observation("uia_pending_request")),
            navigation_attempted: false,
            foreground_attempts: 1,
            desktop_may_have_been_foregrounded: true,
            fill_calls: 0,
            submit_calls: 0,
            registered: true,
        }
    })));
    let app = crate::remote::server::router(state.clone());
    let ticket = mint_ticket(&store, "settle-failure-action", DEVICE_A, THREAD_A);
    let (status, body) = post_send_with_ticket(
        &app,
        DEVICE_A,
        THREAD_A,
        TEXT,
        "settle-failure-action",
        Some(&ticket),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["status"], "desktop_uia_in_progress");
    assert!(body["receipt"].is_null(), "未持久结算不能返回终态");
    release_adapter_cycle(&state.codex_control);
}

/// 门控 UIA 假体：真实 Journal 登记 → 通知已进入派发 → 等测试放行（断连后）→
/// 按「结果未知」推进阶段并结算。返回报告供 HTTP 响应体使用（连接已断，写不出去）。
fn gated_uia_runner(
    arrived: Arc<Semaphore>,
    release: std::sync::mpsc::Receiver<()>,
    calls: Arc<AtomicUsize>,
) -> Arc<super::TestUiaRunner> {
    use super::UiaJournal;
    let release = std::sync::Mutex::new(release);
    Arc::new(
        move |journal: &mut super::SqliteUiaJournal,
              _thread_id: &str,
              text: &str,
              action_id: &str| {
            calls.fetch_add(1, Ordering::SeqCst);
            let hash = super::uia_payload_hash(text);
            assert!(
                journal.register(action_id, &hash),
                "首个 POST 必须经生产 UIA Journal 真实登记"
            );
            assert_eq!(journal.consume_ticket_after_register(action_id), Ok(()));
            arrived.add_permits(1);
            release
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .recv()
                .expect("等待测试放行（断连之后）");
            for phase in [super::UiaPhase::AboutToFill, super::UiaPhase::Filled] {
                assert!(journal.advance(action_id, phase), "UIA 阶段推进必须成功");
            }
            assert!(journal.begin_submit(action_id, Some(r#"{"fixture":"replay-only"}"#)));
            assert!(journal.advance(action_id, super::UiaPhase::SubmitAttempted));
            assert!(
                journal.settle(
                    action_id,
                    super::UiaSendVerdict::MaybeSubmitted,
                    Some("uia_delivery_unconfirmed"),
                ),
                "unknown 终态必须真实落账"
            );
            super::UiaSendReport {
                verdict: super::UiaSendVerdict::MaybeSubmitted,
                phase: super::UiaPhase::SubmitAttempted,
                refusal: Some(super::UiaSendRefusal::DeliveryUnconfirmed),
                navigation_attempted: false,
                foreground_attempts: 0,
                desktop_may_have_been_foregrounded: false,
                fill_calls: 0,
                submit_calls: 0,
                registered: true,
            }
        },
    )
}

/// desktop_uia 路由的首次已认证 POST 自身登记并进入派发 → 整条 TCP 断连 →
/// 同 ID 后续 HTTP（POST 重试 + GET 只读）不重发 / 不入队 / 不改路由；
/// 候选关闭后重开同一文件库仍能只读核对，未知档保持未知并保留屏障。
#[tokio::test]
async fn first_authenticated_uia_post_registers_then_tcp_disconnect_stays_readonly_with_durable_ledger(
) {
    let env = CandidateEnvGuard::enabled();

    let dir = tempfile::tempdir().expect("临时目录");
    let (store, path) = file_store(&dir, "first-uia-post-disconnect");
    let old_conn = connection_weak(&store);
    pair(&store, DEVICE_A);
    pair(&store, DEVICE_B);

    // 回归前提：动作在首个 POST 之前不存在（不是预置夹具）。
    assert!(
        store
            .with(|c| crate::database::dao::codex_actions::get_row(c, FIRST_UIA_POST_ACTION))
            .expect("查起步账本")
            .is_none(),
        "首次 UIA POST 前账本必须没有该动作（不是预置夹具）"
    );

    let state = replay_state(&store);
    let arrived = Arc::new(Semaphore::new(0));
    let calls = Arc::new(AtomicUsize::new(0));
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    super::set_test_uia_runner(Some(gated_uia_runner(
        arrived.clone(),
        release_rx,
        calls.clone(),
    )));
    let _runner_guard = UiaRunnerGuard;

    let app = crate::remote::server::router(state.clone());
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .expect("绑定 loopback 端口");
    let port = listener.local_addr().expect("读取本地端口").port();
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.expect("loopback 服务运行");
    });

    let body = serde_json::json!({
        "sessionId": THREAD_A,
        "text": TEXT,
        "actionId": FIRST_UIA_POST_ACTION,
        "codexRoute": "desktop_uia",
        "actionTicket": mint_ticket(&store, FIRST_UIA_POST_ACTION, DEVICE_A, THREAD_A),
    })
    .to_string();
    first_post_then_close_entire_tcp(port, &body, &arrived).await;
    // 派发器已被在途请求捕获；立刻撤掉全局槽，缩小测试隔离窗口。
    super::set_test_uia_runner(None);

    // 门控抵达 = 首个 POST 已走完真实选路与真实 UIA 登记（reserved + 屏障）。
    let inflight = store
        .with(|c| crate::database::dao::codex_actions::get_row(c, FIRST_UIA_POST_ACTION))
        .expect("读在途动作")
        .expect("首个 POST 自身必须登记动作");
    assert_eq!(inflight.state, ActionState::Reserved, "登记后已进入派发");
    assert_eq!(inflight.route, ControlRoute::DesktopUia);
    assert!(inflight.receipt.is_none(), "在途不得预置终态回执");
    assert!(inflight.compat_outstanding, "UIA 在途必须武装共享写屏障");
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "首个 POST 必须且只能进入派发一次"
    );

    // 同 ID 在途并发（尚未结算）：只读回放，不得二次派发，也不得改写原行。
    let (status, concurrent) = http_json_request(
        port,
        "POST",
        "/m/api/v1/session-send",
        DEVICE_A,
        Some(&body),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "在途同 ID 必须只读回放：{concurrent}"
    );
    assert_eq!(concurrent["status"], "desktop_uia_in_progress");
    assert_eq!(concurrent["actionId"], FIRST_UIA_POST_ACTION);
    assert_eq!(calls.load(Ordering::SeqCst), 1, "在途同 ID 不得二次派发");
    let still_inflight = store
        .with(|c| crate::database::dao::codex_actions::get_row(c, FIRST_UIA_POST_ACTION))
        .expect("读在途动作")
        .expect("动作仍在册");
    assert_eq!(
        still_inflight.state,
        ActionState::Reserved,
        "在途行不得被回放改写"
    );

    // 放行：断连后的派发收尾按「结果未知」结算（UIA 无动作级归因，不得报送达）。
    release_tx.send(()).expect("释放派发门");
    let settled = wait_for_action_state(&store, FIRST_UIA_POST_ACTION, ActionState::Unknown).await;
    let receipt = settled.receipt.expect("unknown 终态必须带回执");
    assert_eq!(receipt.delivery, Delivery::UnknownDelivery);
    assert_eq!(receipt.route, ControlRoute::DesktopUia);
    assert_eq!(
        receipt.reason_code.as_deref(),
        Some("uia_delivery_unconfirmed")
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1, "收尾不得二次派发");

    // 后续全部只读：账本 / 阶段 / 审计逐次快照必须不变。
    let ledger_after_settle = file_ledger_snapshot(&path);
    let phase_after_settle = file_phase_snapshot(&path);
    let audit_after_settle = file_audit_count(&path);

    // 同 ID 重试（真实 loopback POST）：早期只读回放，不再经过选路/派发。
    let (status, retry) = http_json_request(
        port,
        "POST",
        "/m/api/v1/session-send",
        DEVICE_A,
        Some(&body),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "同 ID 重试按业务结果 200：{retry}");
    assert_eq!(retry["status"], "desktop_uia_maybe_submitted");
    assert_eq!(retry["actionId"], FIRST_UIA_POST_ACTION);
    assert_eq!(retry["route"], "desktop_uia");
    assert_eq!(retry["draftMayBeKept"], true);
    assert_eq!(calls.load(Ordering::SeqCst), 1, "同 ID HTTP 重试不得重发");

    // 只读 GET（设备 + 线程）：unknown 档可核对，且不触发派发。
    let (status, view) = http_json_request(
        port,
        "GET",
        &format!(
            "/m/api/v1/codex/action?action_id={FIRST_UIA_POST_ACTION}&uia_thread_id={THREAD_A}"
        ),
        DEVICE_A,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "只读状态查询必须 200：{view}");
    assert_eq!(view["actionId"], FIRST_UIA_POST_ACTION);
    assert_eq!(view["state"], "unknown");
    assert_eq!(view["receipt"]["route"], "desktop_uia");
    assert_eq!(view["receipt"]["delivery"], "unknown_delivery");
    assert_eq!(view["uiaEditorMayHoldDraft"], true);
    assert_eq!(calls.load(Ordering::SeqCst), 1, "只读查询不得重发");

    // 跨设备 / 跨线程：409，不得借新请求给原动作补发或改派。
    for (device, thread, case) in [
        (DEVICE_B, THREAD_A, "另一台设备"),
        (DEVICE_A, THREAD_B, "另一条线程"),
    ] {
        let other = serde_json::json!({
            "sessionId": thread,
            "text": TEXT,
            "actionId": FIRST_UIA_POST_ACTION,
            "codexRoute": "desktop_uia",
        })
        .to_string();
        let (status, rejected) =
            http_json_request(port, "POST", "/m/api/v1/session-send", device, Some(&other)).await;
        if device == DEVICE_B {
            assert_eq!(status, StatusCode::FORBIDDEN, "{case}：{rejected}");
            // T1 1.1：已配对但桌面本机未批准的候选设备得到稳定“待本机批准”
            // 错误码；仍是 gate 级拒绝，不带动作 ID / 回执 / 存在性提示。
            assert_eq!(
                rejected["error"], "uia_device_pending_approval",
                "{case}：{rejected}"
            );
            assert!(rejected.get("actionId").is_none(), "{case}：{rejected}");
            assert!(rejected.get("receipt").is_none(), "{case}：{rejected}");
        } else {
            assert_eq!(status, StatusCode::CONFLICT, "{case}：{rejected}");
            assert_eq!(rejected["error"], "action_conflict", "{case}");
        }
    }
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    // 同 ID POST/GET 与跨设备/线程 409 都不得写账本 / 阶段 / 审计。
    assert_eq!(
        file_ledger_snapshot(&path),
        ledger_after_settle,
        "只读重放零账本写入"
    );
    assert_eq!(
        file_phase_snapshot(&path),
        phase_after_settle,
        "只读重放零阶段写入"
    );
    assert_eq!(
        file_audit_count(&path),
        audit_after_settle,
        "只读重放零审计写入"
    );

    // 零入队 / 零改派：队列无项，路由不变，阶段停在 submit_attempted。
    let hub_store = state.codex_control.router.store().clone();
    let key = ThreadKey {
        host_id: "local".into(),
        thread_id: THREAD_A.into(),
    };
    assert!(
        hub_store.next_queued(&key).expect("查队首").is_none(),
        "不得出现可派发项"
    );
    assert!(
        hub_store
            .queued_action_by_id(FIRST_UIA_POST_ACTION)
            .expect("查队列动作")
            .is_none(),
        "原动作不得留在派发队列"
    );
    let final_row = store
        .with(|c| crate::database::dao::codex_actions::get_row(c, FIRST_UIA_POST_ACTION))
        .expect("读终态")
        .expect("动作必须在册");
    assert_eq!(final_row.route, ControlRoute::DesktopUia, "路由不得变化");
    let phase: String = store.with(|c| {
        c.query_row(
            "SELECT phase FROM codex_uia_action_phase WHERE action_id = ?1",
            [FIRST_UIA_POST_ACTION],
            |r| r.get(0),
        )
        .expect("查 UIA 阶段")
    });
    assert_eq!(phase, "submit_attempted", "阶段必须如实停在提交尝试后");
    assert!(
        !hub_store
            .armed_barriers_for_thread(THREAD_A)
            .expect("查屏障")
            .is_empty(),
        "结果未知必须保留共享写屏障（真实未知保持未知）"
    );

    // 冷重开前先关候选（同一场景验证重放不依赖写开关），并撤掉测试缝。
    drop(_runner_guard);
    drop(env);
    let _ordinary_env = lock_candidate_env();

    // 持久账本：释放所有旧连接后从同一文件只读重开。
    drop(hub_store);
    server.abort();
    let _ = server.await;
    release_adapter_cycle(&state.codex_control);
    drop(state);
    drop(store);
    assert!(
        old_conn.upgrade().is_none(),
        "旧连接必须已释放（真正的进程级重开）"
    );

    let (route, durable_state, receipt_json) =
        file_action_facts(&path, FIRST_UIA_POST_ACTION).expect("重开文件库必须仍有该动作");
    assert_eq!(route, "desktop_uia", "持久路由不得变化");
    assert_eq!(durable_state, "unknown", "持久终态必须是保守 unknown");
    let durable_receipt: ActionReceipt =
        serde_json::from_str(receipt_json.as_deref().expect("终态必须持久回执"))
            .expect("持久回执是 ActionReceipt JSON");
    assert_eq!(durable_receipt.delivery, Delivery::UnknownDelivery);
    assert_eq!(durable_receipt.route, ControlRoute::DesktopUia);
    assert_eq!(
        durable_receipt.reason_code.as_deref(),
        Some("uia_delivery_unconfirmed")
    );
    let (actions, queued) = file_action_and_queue_counts(&path, FIRST_UIA_POST_ACTION);
    assert_eq!(actions, 1, "账本恰一行：零重发/零改派不得产生第二条");
    assert_eq!(queued, 0, "持久队列必须为空");

    // 重开后的真实 router：同 ID 仍只回放，GET 仍可核对，零派发。
    let reopened = reopen_store(&path);
    let reopened_app = crate::remote::server::router(replay_state(&reopened));
    let (status, replay) = post_send(
        &reopened_app,
        DEVICE_A,
        THREAD_A,
        TEXT,
        FIRST_UIA_POST_ACTION,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "重放仍按业务结果 200：{replay}");
    assert_eq!(replay["status"], "desktop_uia_maybe_submitted");
    assert_eq!(replay["route"], "desktop_uia");
    let (status, view) = get_action(
        &reopened_app,
        DEVICE_A,
        FIRST_UIA_POST_ACTION,
        Some(THREAD_A),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(view["state"], "unknown");
    assert_eq!(view["receipt"]["route"], "desktop_uia");
    assert_eq!(calls.load(Ordering::SeqCst), 1, "重开后仍不得重发");
}

/// 四档重放不许把 `NotSent` 一律翻成“已触及”：持久阶段是唯一判据。
///
/// `registered` / `navigated` = 可证明未触碰桌面 → `desktop_uia_not_touched`；
/// `filled` 及以后 = 编辑区可能已被本次动作改动 → `desktop_uia_touched_not_submitted`。
/// 回放本身只读，不得改写阶段。
#[tokio::test]
async fn replay_preserves_not_touched_versus_touched_not_submitted_by_phase() {
    let _env = lock_candidate_env();
    let dir = tempfile::tempdir().expect("临时目录");
    let (store, _) = file_store(&dir, "not-sent-tiers");
    pair(&store, DEVICE_A);
    // 夹具先按 filled 落一笔 NotSent，再按用例把阶段退回/推进。
    register_uia_action(&store, DEVICE_A, THREAD_A, Delivery::NotSent);
    let state = replay_state(&store);

    let set_phase = |phase: &str| {
        store.with(|c| {
            c.execute(
                "UPDATE codex_uia_action_phase SET phase=?2 WHERE action_id=?1",
                rusqlite::params![ACTION, phase],
            )
            .expect("夹具推进阶段")
        });
    };

    // filled → 已触及（明确未提交）。
    let (_, body) = replay(&state, DEVICE_A, THREAD_A, TEXT).await;
    assert_eq!(body["status"], "desktop_uia_touched_not_submitted");
    assert_eq!(body["draftMayBeKept"], true);

    // registered → 未触及。
    set_phase("registered");
    let (_, body) = replay(&state, DEVICE_A, THREAD_A, TEXT).await;
    assert_eq!(body["status"], "desktop_uia_not_touched");
    assert_eq!(body["draftMayBeKept"], true);
    assert_eq!(
        phase_snapshot(&store),
        vec![(ACTION.to_string(), "registered".to_string())],
        "只读回放不得改写阶段"
    );

    // navigated → 仍未触及编辑区（桌面视图可能已变，但不算改稿）。
    set_phase("navigated");
    let (_, body) = replay(&state, DEVICE_A, THREAD_A, TEXT).await;
    assert_eq!(body["status"], "desktop_uia_not_touched");
    assert_eq!(
        phase_snapshot(&store),
        vec![(ACTION.to_string(), "navigated".to_string())],
        "只读回放不得改写阶段"
    );
}

/// 只读回放不依赖“会话仍在列表”：会话列表为空 + 候选关闭时，已认证 POST
/// 仍按持久账本返回原回执；跨设备不泄露。
#[tokio::test]
async fn http_replay_works_without_session_in_list_and_without_candidate() {
    let dir = tempfile::tempdir().expect("临时目录");
    let (store, _) = file_store(&dir, "replay-no-session");
    pair(&store, DEVICE_A);
    pair(&store, DEVICE_B);
    register_uia_action(&store, DEVICE_A, THREAD_A, Delivery::Accepted);

    // 候选关闭 + 空会话列表 + 无活动宿主（disabled hub）。
    let _env_guard = super::tests::CANDIDATE_ENV_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    std::env::remove_var("TUVIS_CODEX_UIA_SEND");
    assert!(!super::candidate_enabled());

    let st = replay_state_with_hub_and_sessions(
        &store,
        CodexControlHub::disabled_with_store(store.clone()),
        Vec::new(),
    );
    let app = crate::remote::server::router(st.clone());
    let (status, body) = post_send(&app, DEVICE_A, THREAD_A, TEXT, ACTION).await;
    assert_eq!(status, StatusCode::OK, "回放不依赖会话列表：{body}");
    assert_eq!(body["status"], "desktop_uia_delivered");
    assert_eq!(body["actionId"], ACTION);
    assert_eq!(body["route"], "desktop_uia");
    assert_eq!(body["draftMayBeKept"], false);

    // 跨设备仍 409：空会话列表不是放宽归属校验的理由。
    let (status, rejected) = post_send(&app, DEVICE_B, THREAD_A, TEXT, ACTION).await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "另一台设备必须 409：{rejected}"
    );
    assert_eq!(rejected["error"], "action_conflict");

    release_adapter_cycle(&st.codex_control);
}

/// 单飞争用且**同 ID 已登记**：不得落 NotSent 墓碑。
///
/// 复审 T1-Important：同一 action_id 的并发请求可能正是持锁者。旧实现无条件
/// 落墓碑，会让 B 报"未触及"而 A 随后报"可能已提交"——同 ID 得出相反结论。
/// 现在必须先只读回放既有行。
#[tokio::test]
async fn uia_single_flight_contention_replays_existing_row_instead_of_tombstone() {
    use crate::services::codex_control::{ActionContext, ActionKind};

    const RACED: &str = "act-uia-contention-existing-row-0001";
    let _env = CandidateEnvGuard::enabled();
    let dir = tempfile::tempdir().expect("临时目录");
    let (store, _path) = file_store(&dir, "uia-contention-existing");
    pair(&store, DEVICE_A);
    let state = replay_state(&store);

    // 先真实登记同 ID（模拟另一路并发请求已越过登记、仍在编排中）。
    let hub_store = state.codex_control.router.store().clone();
    let ctx = ActionContext {
        action_id: RACED.into(),
        device_id: DEVICE_A.into(),
        device_name: format!("测试设备-{DEVICE_A}"),
        kind: ActionKind::Send,
        key: ThreadKey {
            host_id: "local".into(),
            thread_id: THREAD_A.into(),
        },
    };
    assert!(hub_store
        .register_reserved(
            &ctx,
            ActionKind::Send,
            &fixture_hash(TEXT),
            ControlRoute::DesktopUia
        )
        .expect("登记")
        .is_some());

    // 占住宿主单飞锁再发同 ID：必须回放既有 reserved，而不是写墓碑。
    let held = super::uia_host_single_flight().clone().lock_owned().await;
    let app = crate::remote::server::router(state.clone());
    let (status, body) = post_send(&app, DEVICE_A, THREAD_A, TEXT, RACED).await;
    assert_eq!(status, StatusCode::OK, "争用按业务结果 200：{body}");
    assert_eq!(
        body["status"], "desktop_uia_in_progress",
        "同 ID 必须保持原在途事实：{body}"
    );
    assert_eq!(body["phase"], "registered");
    assert_eq!(body["receipt"], Value::Null);

    let row = store
        .with(|c| crate::database::dao::codex_actions::get_row(c, RACED))
        .expect("查行")
        .expect("行必须仍在");
    assert_eq!(
        row.state,
        ActionState::Reserved,
        "既有在途状态不得被墓碑改写"
    );
    assert!(row.receipt.is_none(), "不得预置终态回执");
    assert!(row.compat_outstanding, "原动作的共享写屏障仍在");

    drop(held);
    drop(hub_store);
    release_adapter_cycle(&state.codex_control);
}

/// 假提供方遵循真实编排的登记、核销和结算次序，不访问桌面。
fn installing_recording_runner(calls: Arc<AtomicUsize>) -> UiaRunnerGuard {
    use super::UiaJournal;
    super::set_test_uia_runner(Some(Arc::new(move |journal, _, text, action_id| {
        calls.fetch_add(1, Ordering::SeqCst);
        assert!(journal.register(action_id, &super::uia_payload_hash(text)));
        assert_eq!(journal.consume_ticket_after_register(action_id), Ok(()));
        assert!(journal.settle(
            action_id,
            super::UiaSendVerdict::NotTouched,
            Some("uia_pending_request")
        ));
        super::UiaSendReport {
            verdict: super::UiaSendVerdict::NotTouched,
            phase: super::UiaPhase::Registered,
            refusal: Some(super::UiaSendRefusal::Observation("uia_pending_request")),
            navigation_attempted: false,
            foreground_attempts: 0,
            desktop_may_have_been_foregrounded: false,
            fill_calls: 0,
            submit_calls: 0,
            registered: true,
        }
    })));
    UiaRunnerGuard
}

#[tokio::test]
async fn uia_new_action_without_ticket_is_refused_zero_write() {
    let _env = CandidateEnvGuard::enabled();
    let calls = Arc::new(AtomicUsize::new(0));
    let _runner = installing_recording_runner(calls.clone());
    let dir = tempfile::tempdir().unwrap();
    let (store, path) = file_store(&dir, "missing-ticket");
    pair(&store, DEVICE_A);
    let state = replay_state(&store);
    let app = crate::remote::server::router(state.clone());
    let before = file_ledger_snapshot(&path);
    let phases = file_phase_snapshot(&path);
    let audit = file_audit_count(&path);
    let (status, body) = post_send(&app, DEVICE_A, THREAD_A, TEXT, "missing-ticket-action").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["status"], "desktop_uia_in_progress");
    assert_eq!(body["reasonCode"], "uia_action_ticket_invalid");
    assert_eq!(file_ledger_snapshot(&path), before);
    assert_eq!(file_phase_snapshot(&path), phases);
    assert_eq!(file_audit_count(&path), audit);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    release_adapter_cycle(&state.codex_control);
}

#[tokio::test]
async fn uia_ticket_single_use_across_two_action_ids() {
    let _env = CandidateEnvGuard::enabled();
    let calls = Arc::new(AtomicUsize::new(0));
    let _runner = installing_recording_runner(calls.clone());
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = file_store(&dir, "ticket-single-use");
    pair(&store, DEVICE_A);
    let state = replay_state(&store);
    let app = crate::remote::server::router(state.clone());
    let ticket = mint_ticket(&store, "ticket-action-a", DEVICE_A, THREAD_A);
    let (status, first) = post_send_with_ticket(
        &app,
        DEVICE_A,
        THREAD_A,
        TEXT,
        "ticket-action-a",
        Some(&ticket),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(first["status"], "desktop_uia_not_touched");
    assert_eq!(first["reasonCode"], "uia_pending_request");
    assert!(store
        .with(|c| crate::database::dao::codex_actions::get_row(c, "ticket-action-a"))
        .unwrap()
        .is_some());
    let before = ledger_snapshot(&store);
    let (status, second) = post_send_with_ticket(
        &app,
        DEVICE_A,
        THREAD_A,
        TEXT,
        "ticket-action-b",
        Some(&ticket),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(second["status"], "desktop_uia_in_progress");
    assert_eq!(second["reasonCode"], "uia_action_ticket_invalid");
    assert!(store
        .with(|c| crate::database::dao::codex_actions::get_row(c, "ticket-action-b"))
        .unwrap()
        .is_none());
    assert_eq!(ledger_snapshot(&store), before);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    release_adapter_cycle(&state.codex_control);
}

#[tokio::test]
async fn uia_replay_of_existing_action_needs_no_ticket() {
    let _env = CandidateEnvGuard::enabled();
    let calls = Arc::new(AtomicUsize::new(0));
    let _runner = installing_recording_runner(calls.clone());
    let dir = tempfile::tempdir().unwrap();
    let (store, path) = file_store(&dir, "ticketless-replay");
    pair(&store, DEVICE_A);
    let state = replay_state(&store);
    let app = crate::remote::server::router(state.clone());
    let ticket = mint_ticket(&store, "ticket-replay-action", DEVICE_A, THREAD_A);
    let (status, first) = post_send_with_ticket(
        &app,
        DEVICE_A,
        THREAD_A,
        TEXT,
        "ticket-replay-action",
        Some(&ticket),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(first["reasonCode"], "uia_pending_request");
    let ledger = file_ledger_snapshot(&path);
    let phases = file_phase_snapshot(&path);
    let (status, replay) = post_send(&app, DEVICE_A, THREAD_A, TEXT, "ticket-replay-action").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(replay["status"], first["status"]);
    assert_eq!(replay["reasonCode"], first["reasonCode"]);
    assert_eq!(replay["actionId"], first["actionId"]);
    assert_eq!(file_ledger_snapshot(&path), ledger);
    assert_eq!(file_phase_snapshot(&path), phases);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    release_adapter_cycle(&state.codex_control);
}

/// 争锁且无行仅返回非终态，不落墓碑，不核销票据，也不访问桌面。
#[tokio::test]
async fn uia_contention_leaves_no_tombstone_and_no_ticket_burn() {
    const CONTENTION_ACTION: &str = "act-uia-contention-no-tombstone";
    let _env = CandidateEnvGuard::enabled();
    let calls = Arc::new(AtomicUsize::new(0));
    let _runner = installing_recording_runner(calls.clone());
    let dir = tempfile::tempdir().unwrap();
    let (store, path) = file_store(&dir, "uia-contention");
    pair(&store, DEVICE_A);
    let state = replay_state(&store);
    let held = super::uia_host_single_flight().clone().lock_owned().await;
    let app = crate::remote::server::router(state.clone());
    let ticket = mint_ticket(&store, CONTENTION_ACTION, DEVICE_A, THREAD_A);
    let ledger = file_ledger_snapshot(&path);
    let phases = file_phase_snapshot(&path);
    let audit = file_audit_count(&path);
    let (status, body) = post_send_with_ticket(
        &app,
        DEVICE_A,
        THREAD_A,
        TEXT,
        CONTENTION_ACTION,
        Some(&ticket),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["status"], "desktop_uia_in_progress");
    assert_eq!(body["reasonCode"], "uia_session_busy");
    assert_eq!(body["actionId"], CONTENTION_ACTION);
    assert_eq!(body["route"], "desktop_uia");
    assert_eq!(body["draftMayBeKept"], true);
    assert!(store
        .with(|c| crate::database::dao::codex_actions::get_row(c, CONTENTION_ACTION))
        .unwrap()
        .is_none());
    assert_eq!(file_ledger_snapshot(&path), ledger);
    assert_eq!(file_phase_snapshot(&path), phases);
    assert_eq!(file_audit_count(&path), audit);
    let digest = crate::remote::codex_uia_scope::ticket_digest(&ticket);
    use crate::database::dao::codex_actions as dao;
    assert_eq!(
        store
            .with(|c| dao::uia_ticket_status_conn(
                c,
                &dao::UiaTicketIdentity {
                    action_id: CONTENTION_ACTION,
                    digest: &digest,
                    device_id: DEVICE_A,
                    thread_id: THREAD_A,
                    host_id: "local",
                },
                crate::services::codex_control::queue::now_ms()
            ))
            .unwrap(),
        dao::UiaTicketStatus::Valid
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    let hub_store = state.codex_control.router.store().clone();
    let key = ThreadKey {
        host_id: "local".into(),
        thread_id: THREAD_A.into(),
    };
    assert!(hub_store.next_queued(&key).unwrap().is_none());
    assert!(hub_store
        .queued_action_by_id(CONTENTION_ACTION)
        .unwrap()
        .is_none());
    drop(held);
    drop(hub_store);
    release_adapter_cycle(&state.codex_control);
}
