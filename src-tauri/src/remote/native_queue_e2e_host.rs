//! 原生队列隔离回环宿主，只供 debug 联调使用。
#![cfg(all(windows, feature = "native-queue-e2e"))]

use super::{
    codex_native_queue::{
        self as nq, NativeQueueCliExecutor, NativeQueueCliOutcome, NativeQueueHostFacts,
    },
    codex_native_queue_delivery as delivery,
    pairing::DeviceStore,
    server::RemoteState,
};
use axum::{
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::{
    io::Write,
    net::{Ipv4Addr, SocketAddr},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex,
    },
};

const THREAD_A: &str = "01a17628-1111-7def-8123-000000000001";
struct Scripted {
    calls: Arc<AtomicUsize>,
    mode: Arc<AtomicUsize>,
}
impl NativeQueueCliExecutor for Scripted {
    fn exec_queue(&self, _: &Path, _: &str, _: &str, _: u64) -> NativeQueueCliOutcome {
        self.calls.fetch_add(1, Ordering::SeqCst);
        match self.mode.load(Ordering::SeqCst) {
            1 => NativeQueueCliOutcome::Timeout,
            2 => NativeQueueCliOutcome::Exited {
                code: 1,
                queue_id: None,
            },
            _ => NativeQueueCliOutcome::Exited {
                code: 0,
                queue_id: Some("qmsg_e2e".into()),
            },
        }
    }
}
struct Context {
    root: PathBuf,
    rollout: PathBuf,
    history: PathBuf,
    state: Arc<RemoteState>,
    calls: Arc<AtomicUsize>,
    mode: Arc<AtomicUsize>,
    lock: Mutex<()>,
}

pub async fn run() -> Result<(), String> {
    for (name, _) in std::env::vars_os() {
        let name = name.to_string_lossy().to_ascii_uppercase();
        if name.starts_with("TUVIS_CODEX_UIA_")
            || name.starts_with("TUVIS_CODEX_NATIVE_QUEUE_")
            || matches!(
                name.as_str(),
                "TUVIS_WINDOWS_UIA_CANDIDATE_PORT"
                    | "TUVIS_WINDOWS_NATIVE_QUEUE_CANDIDATE_PORT"
                    | "TUVIS_CANDIDATE_ROOT"
                    | "TUVIS_CANDIDATE_RUN_ID"
                    | "TUVIS_CANDIDATE_APP"
            )
        {
            return Err(format!("candidate environment present: {name}"));
        }
    }
    let port = std::env::var("TUVIS_NQ_E2E_PORT")
        .unwrap_or_else(|_| "19530".into())
        .parse::<u16>()
        .map_err(|_| "invalid TUVIS_NQ_E2E_PORT")?;
    if matches!(port, 0 | 9420 | 19420 | 19430) {
        return Err(format!("forbidden port: {port}"));
    }
    let requested = std::env::var_os("TUVIS_HOME")
        .map(PathBuf::from)
        .ok_or("missing TUVIS_HOME")?;
    let parent =
        crate::candidate_guard::ensure_isolated_native_queue_e2e_root(&requested, dirs::home_dir())
            .map_err(str::to_string)?;
    let root = crate::candidate_guard::create_isolated_native_queue_e2e_run_root(&parent)
        .map_err(str::to_string)?;
    std::env::set_var("TUVIS_HOME", &root);
    std::env::set_var("TUVIS_CODEX_NATIVE_QUEUE_SEND", "1");
    std::env::set_var("TUVIS_CODEX_NATIVE_QUEUE_THREAD", THREAD_A);
    let tuvis = root.join(".tuvis");
    std::fs::create_dir_all(&tuvis).map_err(|e| e.to_string())?;
    let conn = Connection::open(tuvis.join("tuvis.db")).map_err(|e| e.to_string())?;
    crate::database::schema::init(&conn).map_err(|e| e.to_string())?;
    crate::database::migration::migrate(&conn)?;
    let store = DeviceStore::Owned(Arc::new(Mutex::new(conn)));
    let home = root.join("codex-home");
    let codex = home.join(".codex");
    let dir = codex.join("sessions/2026/12/06");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let rollout = dir.join(format!("rollout-2026-12-06-{THREAD_A}.jsonl"));
    let records = [
        json!({"ordinal":0,"type":"session_meta","payload":{"id":THREAD_A,"cwd":"C:/synthetic","originator":"Codex Desktop"}}),
        json!({"ordinal":1,"type":"event_msg","payload":{"type":"item_completed","thread_id":THREAD_A,"turn_id":"turn-a","item":{"id":"u1","type":"userMessage"}}}),
        json!({"ordinal":2,"type":"event_msg","payload":{"type":"item_completed","thread_id":THREAD_A,"turn_id":"turn-a","item":{"id":"a1","type":"agentMessage"}}}),
    ];
    let data = records.iter().map(|v| format!("{v}\n")).collect::<String>();
    std::fs::write(&rollout, &data).map_err(|e| e.to_string())?;
    let db = Connection::open(codex.join("state_5.sqlite")).map_err(|e| e.to_string())?;
    db.execute_batch("CREATE TABLE IF NOT EXISTS threads(id TEXT PRIMARY KEY, source TEXT, archived INTEGER, rollout_path TEXT NOT NULL); DELETE FROM threads;").map_err(|e| e.to_string())?;
    db.execute(
        "INSERT INTO threads VALUES(?1,'app',0,?2)",
        params![THREAD_A, rollout.to_string_lossy()],
    )
    .map_err(|e| e.to_string())?;
    // history 库必须先于定位器落盘并填充：P1-2 后启动时不存在 history = 未绑定，
    // 之后同路径出现的库不会被补用（read_formal_messages → ThreadMissing）。
    let history_path = codex.join("thread_history_1.sqlite");
    let history = Connection::open(&history_path).map_err(|e| e.to_string())?;
    history.execute_batch("CREATE TABLE IF NOT EXISTS thread_history_projection_state(thread_id TEXT PRIMARY KEY, next_rollout_byte_offset INTEGER, next_rollout_ordinal INTEGER); CREATE TABLE IF NOT EXISTS thread_items(thread_id TEXT, turn_id TEXT, item_id TEXT, rollout_ordinal INTEGER, updated_at_ordinal INTEGER, item_type TEXT, item_json TEXT, created_at_ms INTEGER); DELETE FROM thread_items; DELETE FROM thread_history_projection_state;").map_err(|e| e.to_string())?;
    history
        .execute(
            "INSERT INTO thread_history_projection_state VALUES(?1,?2,3)",
            params![THREAD_A, data.len() as i64],
        )
        .map_err(|e| e.to_string())?;
    for (id, ord, typ, item) in [
        (
            "u1",
            1,
            "userMessage",
            json!({"content":[{"type":"text","text":"E2E seed user"}]}),
        ),
        (
            "a1",
            2,
            "agentMessage",
            json!({"text":"E2E seed assistant"}),
        ),
    ] {
        history
            .execute(
                "INSERT INTO thread_items VALUES(?1,'turn-a',?2,?3,?3,?4,?5,0)",
                params![THREAD_A, id, ord, typ, item.to_string()],
            )
            .map_err(|e| e.to_string())?;
    }
    let locator =
        super::codex_native_queue_identity::NativeQueueAppThreadLocator::resolve_with_roots(
            root.clone(),
            codex.clone(),
            THREAD_A,
        )
        .map_err(|e| e.reason_code().to_string())?;
    super::codex_native_queue_identity::establish(
        crate::candidate_guard::NativeQueueStartupPermit::issue_loopback_test_permit(),
        super::codex_native_queue_identity::NativeQueueRuntime {
            locator,
            test_only: true,
        },
    )?;
    let messages = Arc::new(Mutex::new(vec![
        message(0, "user", "E2E seed user"),
        message(1, "assistant", "E2E seed assistant"),
    ]));
    let state = build_state(&store, home, messages.clone());
    nq::install_native_queue_e2e_host_facts(Some(NativeQueueHostFacts {
        host_unique: true,
        package_full_name: Some("OpenAI.Codex_26.1201.5006.0_x64__2p2nqsd0c76g0".into()),
        package_family_name: Some("OpenAI.Codex_2p2nqsd0c76g0".into()),
        install_root: Some("C:/synthetic/package".into()),
        host_exe: Some("C:/synthetic/package/app/ChatGPT.exe".into()),
        host_pid: Some(123),
        host_create_time: Some("42".into()),
        cli_path: Some("C:/synthetic/package/app/resources/codex.exe".into()),
        cli_sha256: Some("c1ef067ded4f73a84d01bef762949b2003e0d69a12d08397b362b343c199d20a".into()),
        cli_version: Some("0.174.0-alpha.17".into()),
        queue_help_ok: true,
        thread_idle: Some(false),
        formal_snapshot_complete: true,
        ipc_verified: false,
    }));
    let calls = Arc::new(AtomicUsize::new(0));
    let mode = Arc::new(AtomicUsize::new(0));
    delivery::install_native_queue_e2e_cli_executor(Some(Arc::new(Scripted {
        calls: calls.clone(),
        mode: mode.clone(),
    })));
    delivery::install_native_queue_e2e_formal_rollout(Some(rollout.clone()));
    let ctx = Arc::new(Context {
        root: root.clone(),
        rollout,
        history: history_path,
        state: state.clone(),
        calls,
        mode,
        lock: Mutex::new(()),
    });
    let app = super::server::e2e_candidate_router(state, None).merge(Router::new().route("/nq-e2e/health",get(|| async { Json(json!({"ok":true,"route":"desktop_native_queue","transport":"loopback-only","scaffold":false,"loopback":true})) })).route("/m/__e2e/nq/approve",get(approve)).route("/m/__e2e/nq/append-user",post(append_user)).route("/m/__e2e/nq/append-reply",post(append_reply)).route("/m/__e2e/nq/state",get(state_view)).route("/m/__e2e/nq/cli-mode",post(cli_mode)).route("/m/__e2e/nq/fail-next-settle",post(fail_next_settle)).with_state((ctx,messages)));
    let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, port))
        .await
        .map_err(|e| e.to_string())?;
    println!(
        "NQ_E2E_READY {}",
        json!({"port":port,"threadA":THREAD_A,"root":root.to_string_lossy(),"rootIsolated":true,"scaffold":false})
    );
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .await
    .map_err(|e| e.to_string())
}

type Messages = Arc<Mutex<Vec<super::content::SessionMessage>>>;
type Ctx = (Arc<Context>, Messages);
async fn approve(State((ctx, _)): State<Ctx>) -> Response {
    let id = ctx.state.store.with(|conn| {
        conn.query_row(
            "SELECT id FROM remote_devices ORDER BY first_paired_at DESC, rowid DESC LIMIT 1",
            [],
            |r| r.get::<_, String>(0),
        )
    });
    match id.and_then(|id| {
        std::fs::write(
            ctx.root.join(".tuvis/codex-native-queue-approved-device"),
            id,
        )
        .map_err(|_| rusqlite::Error::InvalidQuery)
    }) {
        Ok(()) => Json(json!({"approved":true})).into_response(),
        Err(_) => StatusCode::CONFLICT.into_response(),
    }
}
async fn append_user(State(ctx): State<Ctx>, Json(body): Json<Value>) -> Response {
    append(ctx, body, "user")
}
async fn append_reply(State(ctx): State<Ctx>, Json(body): Json<Value>) -> Response {
    append(ctx, body, "assistant")
}
fn append((ctx, messages): Ctx, body: Value, role: &str) -> Response {
    let Some(text) = body
        .get("text")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
    else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let _guard = ctx.lock.lock().unwrap();
    let result = (|| -> Result<(), String> {
        let db = Connection::open(&ctx.history).map_err(|e| e.to_string())?;
        let ord: i64 = db.query_row("SELECT next_rollout_ordinal FROM thread_history_projection_state WHERE thread_id=?1",[THREAD_A],|r|r.get(0)).map_err(|e|e.to_string())?;
        let item_id = format!("e2e-{ord}");
        let typ = if role == "user" {
            "userMessage"
        } else {
            "agentMessage"
        };
        let item = if role == "user" {
            json!({"content":[{"type":"text","text":text}]})
        } else {
            json!({"text":text})
        };
        let content_type = if role == "user" { "input_text" } else { "text" };
        let records = if role == "user" {
            vec![
                json!({"ordinal":ord,"type":"event_msg","payload":{"type":"task_started","turn_id":"turn-a"}}),
                json!({"ordinal":ord+1,"type":"response_item","payload":{"type":"message","role":role,"content":[{"type":content_type,"text":text}]}}),
                json!({"ordinal":ord+2,"type":"event_msg","payload":{"type":"item_completed","thread_id":THREAD_A,"turn_id":"turn-a","item":{"id":item_id,"type":typ}}}),
            ]
        } else {
            vec![
                json!({"ordinal":ord,"type":"response_item","payload":{"type":"message","role":role,"content":[{"type":content_type,"text":text}]}}),
                json!({"ordinal":ord+1,"type":"event_msg","payload":{"type":"item_completed","thread_id":THREAD_A,"turn_id":"turn-a","item":{"id":item_id,"type":typ}}}),
                json!({"ordinal":ord+2,"type":"event_msg","payload":{"type":"task_complete","turn_id":"turn-a"}}),
            ]
        };
        let data = records.iter().map(|v| format!("{v}\n")).collect::<String>();
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&ctx.rollout)
            .map_err(|e| e.to_string())?;
        file.write_all(data.as_bytes()).map_err(|e| e.to_string())?;
        let len = file.metadata().map_err(|e| e.to_string())?.len();
        db.execute(
            "INSERT INTO thread_items VALUES(?1,'turn-a',?2,?3,?3,?4,?5,0)",
            params![
                THREAD_A,
                item_id,
                ord + if role == "user" { 2 } else { 1 },
                typ,
                item.to_string()
            ],
        )
        .map_err(|e| e.to_string())?;
        db.execute("UPDATE thread_history_projection_state SET next_rollout_byte_offset=?2,next_rollout_ordinal=?3 WHERE thread_id=?1",params![THREAD_A,len as i64,ord+records.len() as i64]).map_err(|e|e.to_string())?;
        let mut list = messages.lock().unwrap();
        let seq = list.len() as i64;
        list.push(message(seq, role, text));
        Ok(())
    })();
    match result {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error":e}))).into_response(),
    }
}
async fn cli_mode(State((ctx, _)): State<Ctx>, Json(body): Json<Value>) -> Response {
    let Some(mode) = body.get("mode").and_then(Value::as_str) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let value = match mode {
        "normal" => 0,
        "timeout" => 1,
        "nonzero" => 2,
        _ => return StatusCode::BAD_REQUEST.into_response(),
    };
    ctx.mode.store(value, Ordering::SeqCst);
    Json(json!({"mode":mode})).into_response()
}

async fn fail_next_settle() -> Json<Value> {
    delivery::fail_next_settle();
    Json(json!({"ok":true}))
}

async fn state_view(State((ctx, _)): State<Ctx>) -> Json<Value> {
    let action = ctx.state.store.with(|conn| {
        conn.query_row(
            "SELECT action_id,state FROM codex_actions ORDER BY seq DESC LIMIT 1",
            [],
            |r| Ok(json!({"id":r.get::<_,String>(0)?,"state":r.get::<_,String>(1)?})),
        )
        .ok()
    });
    let phase = ctx.state.store.with(|conn| {
        conn.query_row(
            "SELECT phase FROM codex_native_queue_actions ORDER BY rowid DESC LIMIT 1",
            [],
            |r| r.get::<_, String>(0),
        )
        .ok()
    });
    let counts = ctx.state.store.with(|conn| {
        let tickets: i64 =
            conn.query_row("SELECT COUNT(*) FROM codex_native_queue_ticket", [], |r| {
                r.get(0)
            })?;
        let actions: i64 =
            conn.query_row("SELECT COUNT(*) FROM codex_actions", [], |r| r.get(0))?;
        Ok::<_, rusqlite::Error>((tickets, actions))
    });
    match counts {
        Ok((tickets, actions)) => Json(
            json!({"phase":phase,"cliCount":ctx.calls.load(Ordering::SeqCst),"lastAction":action,"ticketCount":tickets,"actionCount":actions}),
        ),
        Err(_) => Json(
            json!({"phase":phase,"cliCount":ctx.calls.load(Ordering::SeqCst),"lastAction":action,"ticketCount":null,"actionCount":null}),
        ),
    }
}
fn message(seq: i64, role: &str, text: &str) -> super::content::SessionMessage {
    super::content::SessionMessage {
        seq,
        role: role.into(),
        kind: role.into(),
        content: text.into(),
        ts: Some(chrono::Utc::now().timestamp_millis()),
        event_id: None,
        tool_name: None,
        tool_args: None,
        collapsed: false,
        media: Vec::new(),
        blocks: Vec::new(),
    }
}

use super::codex_ipc::CodexControlHub;
use super::server::{CreateTaskHub, SseRegistry};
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
fn build_state(store: &DeviceStore, home: PathBuf, messages: Messages) -> Arc<RemoteState> {
    let sessions = vec![session()];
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
        confirm_source: Box::new(|_, _, _| Err("native_queue_e2e_confirm_source_disabled".into())),
        board_snapshot_source: None,
        fresh_session_snapshot: Box::new(move |_| crate::adapter::scan_bus::FreshSnapshot {
            data: crate::session::SessionsResponse {
                sessions: sessions.clone(),
                total_count: sessions.len(),
                waiting_count: 0,
            },
            window_creations: Default::default(),
            version: 0,
            epoch: 0,
            degraded: false,
            scanned_at: std::time::Instant::now(),
            relay_observations: Vec::new(),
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
        message_source: Box::new(move |agent, sid, limit| {
            if agent != "codex" || sid != THREAD_A {
                return Err("unknown session".into());
            }
            let list = messages.lock().map_err(|e| e.to_string())?;
            let start = list.len().saturating_sub(limit.max(1));
            Ok(super::content::MessagesPage {
                messages: list[start..].to_vec(),
                truncated: start > 0,
                cwd: Some("C:/synthetic".into()),
                older_before: None,
                dsh_model_summary: None,
                codex_saved_source: Some(super::content::CodexSavedSource::Rollout),
                pending_cards: Vec::new(),
            })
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
        pin_limiter: std::sync::Mutex::new(crate::remote::pin::PinRateLimiter::new()),
        global_pin_limiter: std::sync::Mutex::new(crate::remote::pin::PinRateLimiter::global()),
        pin_source: Box::new(|| Some("1234".to_string())),
        now_source: std::sync::Arc::new(|| chrono::Utc::now().timestamp_millis()),
        via_hosts_source: Box::new(|| None),
        rate_bucket_channels_source: Box::new(Vec::new),
        home_source: Box::new(move || Some(home.to_string_lossy().into_owned())),
        pairing_counter: Box::new(Vec::new),
        codex_control: Arc::new(hub),
        dsh_control: crate::services::dsh_control::disabled_arc(),
        dsh_auto_adapt_source: Arc::new(|| false),
        desktop_language: Default::default(),
        opencode_native: Arc::new(crate::services::opencode_native::NativeHub::new(
            store.clone(),
        )),
        dsh_console_mount: None,
        dsh_console_upstream_source: None,
    })
}
