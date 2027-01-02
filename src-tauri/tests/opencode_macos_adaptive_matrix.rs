#![cfg(all(target_os = "macos", feature = "opencode-coordinator-tests"))]
//! macOS 逐操作契约变异与模拟回声门回归。
//!
//! 全部请求通过进程内 `remote::server::router`，使用内存 SQLite、隔离回环模拟
//! 上游和 `per-op-full.json`。不启动 Tuvis HTTP 服务。夹具为进程和服务注入
//! 历史 2.2.5 的 H02 锚，模拟上游自报 2.6.6 或测试指定版本。这里只验证受控
//! 回声门下的产品逻辑，不能证明真实显式窗口命中 `h02_legacy`，也不经过
//! 普通原窗的 `physical_v2` 归属链。
//!
//! 物理链的对应回归见 `macos_window_scope_tests.rs` 的
//! `r3_operation_evidence_physical_contract_*`。同树监听与真实 CLI 验收另见
//! `remote/opencode_r3`。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex as StdMutex};

use axum::body::Body;
use axum::http::{Request, StatusCode};
use multi_agents_manager_lib::inject::engine::Injector;
use multi_agents_manager_lib::remote::pairing::{
    persist_device, revoke_device, DeviceStore, NewDevice,
};
use multi_agents_manager_lib::remote::server::{router, CreateTaskHub, RemoteState, SseRegistry};
use multi_agents_manager_lib::services::opencode_native::{
    attribution_evidence, DiscoveryInput, LockedWindow, NativeHub, NativeOperationId,
};
use multi_agents_manager_lib::session::{
    AgentType, ProcessForm, Session, SessionStatus, SessionsResponse,
};
use serde_json::{json, Value};
use tower::ServiceExt as _;

const PEER_SERVICE_ID: &str = "svc-m4-matrix";
const PEER_PID: u32 = 8421;
const PEER_STARTED_AT_MS: i64 = 1_000;
const GATE_LOCKED_PID: u32 = 6150;
const GATE_STARTED_AT_MS: i64 = 2_000;
const GATE_BOOT: &str = "boot-m4-matrix";
const DEV_ID: &str = "dev-m4-1";
const COOKIE: &str = "mam_device=dev-m4-1";
const DEV2_ID: &str = "dev-m4-2";
const HOST_ID: &str = "m4-matrix-host";
const SESSION_ID: &str = "ses-m4";

fn load_full_contract() -> Value {
    let path = format!(
        "{}/tests/fixtures/opencode-native/per-op-full.json",
        env!("CARGO_MANIFEST_DIR")
    );
    serde_json::from_str(&std::fs::read_to_string(path).expect("read per-op-full.json"))
        .expect("parse per-op-full.json")
}

struct MockShared {
    directory: String,
    endpoint: String,
    version: StdMutex<String>,
    contract: StdMutex<Value>,
    info_pid: AtomicUsize,
    requests: AtomicUsize,
    writes: AtomicUsize,
    probe_creates: AtomicUsize,
    probe_challenges: AtomicUsize,
    busy: AtomicBool,
    prompt_refuse: AtomicBool,
    prompts: StdMutex<Vec<Value>>,
    turn_events: StdMutex<Vec<Value>>,
    inbox: StdMutex<Vec<Value>>,
    current_agent: StdMutex<String>,
    agents: StdMutex<Vec<Value>>,
    forms: StdMutex<Vec<Value>>,
    permissions: StdMutex<Vec<Value>>,
    saved_permissions: StdMutex<Vec<Value>>,
    interrupts: AtomicUsize,
    // H02 回声探针（仅用于模拟上游需要写门时的受控夹具）
    probe_id: String,
    probe_title: StdMutex<String>,
    gate_ack_pid: AtomicUsize,
}

struct MockPeer {
    endpoint: String,
    shared: Arc<MockShared>,
}

impl MockPeer {
    async fn start(directory: &Path) -> Self {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("bind mock peer");
        let port = listener.local_addr().unwrap().port();
        let endpoint = format!("http://127.0.0.1:{port}");
        let shared = Arc::new(MockShared {
            directory: directory.to_string_lossy().into_owned(),
            endpoint: endpoint.clone(),
            version: StdMutex::new("2.6.6".to_owned()),
            contract: StdMutex::new(load_full_contract()),
            info_pid: AtomicUsize::new(PEER_PID as usize),
            requests: AtomicUsize::new(0),
            writes: AtomicUsize::new(0),
            probe_creates: AtomicUsize::new(0),
            probe_challenges: AtomicUsize::new(0),
            busy: AtomicBool::new(false),
            prompt_refuse: AtomicBool::new(false),
            prompts: StdMutex::new(Vec::new()),
            turn_events: StdMutex::new(Vec::new()),
            inbox: StdMutex::new(Vec::new()),
            current_agent: StdMutex::new("build".to_owned()),
            agents: StdMutex::new(vec![
                json!({ "id": "build", "name": "Build", "mode": "primary", "hidden": false }),
                json!({ "id": "plan", "name": "Plan", "mode": "primary", "hidden": false }),
            ]),
            forms: StdMutex::new(Vec::new()),
            permissions: StdMutex::new(Vec::new()),
            saved_permissions: StdMutex::new(Vec::new()),
            interrupts: AtomicUsize::new(0),
            probe_id: "ses-probe-m4".to_owned(),
            probe_title: StdMutex::new("probe:tuvis".to_owned()),
            gate_ack_pid: AtomicUsize::new(GATE_LOCKED_PID as usize),
        });
        let accepted = Arc::clone(&shared);
        tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    break;
                };
                let s = Arc::clone(&accepted);
                tokio::spawn(async move { serve_conn(stream, s).await });
            }
        });
        Self { endpoint, shared }
    }

    fn set_contract(&self, doc: Value) {
        *self.shared.contract.lock().unwrap() = doc;
    }

    fn set_version(&self, ver: &str) {
        *self.shared.version.lock().unwrap() = ver.to_owned();
    }

    fn set_info_pid(&self, pid: u32) {
        self.shared.info_pid.store(pid as usize, Ordering::SeqCst);
    }

    fn set_busy(&self, busy: bool) {
        self.shared.busy.store(busy, Ordering::SeqCst);
    }

    fn finish_busy_turn_naturally(&self) {
        self.shared.busy.store(false, Ordering::SeqCst);
        let mut events = self.shared.turn_events.lock().unwrap();
        events.push(json!({
            "id": "asst_busy_end",
            "type": "assistant",
            "parentID": "msg_busy_turn",
            "time": { "created": 1_793_289_224_910i64, "completed": 1_793_289_224_950i64 },
            "finish": "stop"
        }));
        events.push(json!({
            "id": "idle_busy_end",
            "type": "idle",
            "outcome": "succeeded",
            "time": { "created": 1_793_289_224_960i64 }
        }));
    }

    fn prompt_count(&self) -> usize {
        self.shared.prompts.lock().unwrap().len()
    }

    fn writes(&self) -> usize {
        self.shared.writes.load(Ordering::SeqCst)
    }

    fn assert_only_echo_probe(&self) {
        // H02 在业务契约拒绝前会创建探针并 PATCH 挑战标题。其它非 GET 一律不允许。
        assert_eq!(self.shared.probe_creates.load(Ordering::SeqCst), 1);
        assert_eq!(self.shared.probe_challenges.load(Ordering::SeqCst), 1);
        assert_eq!(self.writes(), 2);
        assert_eq!(self.prompt_count(), 0);
    }

    fn interrupt_count(&self) -> usize {
        self.shared.interrupts.load(Ordering::SeqCst)
    }

    fn set_inbox(&self, items: Vec<Value>) {
        *self.shared.inbox.lock().unwrap() = items;
    }

    fn set_forms(&self, items: Vec<Value>) {
        *self.shared.forms.lock().unwrap() = items;
    }

    fn set_permissions(&self, items: Vec<Value>) {
        *self.shared.permissions.lock().unwrap() = items;
    }

    fn saved_permissions(&self) -> Vec<Value> {
        self.shared.saved_permissions.lock().unwrap().clone()
    }

    fn current_agent(&self) -> String {
        self.shared.current_agent.lock().unwrap().clone()
    }
}

async fn serve_conn(mut stream: tokio::net::TcpStream, shared: Arc<MockShared>) {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let head_end = loop {
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos;
        }
        match stream.read(&mut chunk).await {
            Ok(0) | Err(_) => return,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    };
    let head = String::from_utf8_lossy(&buf[..head_end]).into_owned();
    let mut line = head.split("\r\n").next().unwrap_or("").split_whitespace();
    let method = line.next().unwrap_or("").to_owned();
    let target = line.next().unwrap_or("").to_owned();
    let path = target.split('?').next().unwrap_or("").to_owned();
    let mut body_len = 0usize;
    for h in head.split("\r\n").skip(1) {
        if let Some((k, v)) = h.split_once(':') {
            if k.trim().eq_ignore_ascii_case("content-length") {
                body_len = v.trim().parse().unwrap_or(0);
            }
        }
    }
    let body_start = head_end + 4;
    let body_end = body_start + body_len;
    while buf.len() < body_end {
        match stream.read(&mut chunk).await {
            Ok(0) | Err(_) => return,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    }
    let body_text = String::from_utf8_lossy(&buf[body_start..body_end]).into_owned();
    shared.requests.fetch_add(1, Ordering::SeqCst);
    if method != "GET" {
        shared.writes.fetch_add(1, Ordering::SeqCst);
    }

    if path == "/api/event" {
        let _ = stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\n")
            .await;
        let _ = stream.flush().await;
        let mut sink = [0u8; 128];
        while matches!(stream.read(&mut sink).await, Ok(n) if n > 0) {}
        return;
    }

    let (status, resp_body) = mock_reply(&shared, &method, &path, &body_text);
    let reply = format!(
        "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp_body}",
        resp_body.len()
    );
    let _ = stream.write_all(reply.as_bytes()).await;
    let _ = stream.flush().await;
}

fn mock_reply(shared: &MockShared, method: &str, path: &str, body_text: &str) -> (u16, String) {
    if path == "/openapi.json" {
        return (200, shared.contract.lock().unwrap().to_string());
    }
    if path == "/api/info" {
        return (
            200,
            json!({
                "version": shared.version.lock().unwrap().clone(),
                "pid": shared.info_pid.load(Ordering::SeqCst),
                "urls": [shared.endpoint],
            })
            .to_string(),
        );
    }
    if path == "/api/agent" && method == "GET" {
        return (
            200,
            json!({
                "location": { "directory": shared.directory },
                "data": shared.agents.lock().unwrap().clone(),
            })
            .to_string(),
        );
    }
    if path == "/api/permission/saved" && method == "GET" {
        return (
            200,
            json!({
                "data": shared.saved_permissions.lock().unwrap().clone(),
            })
            .to_string(),
        );
    }
    if path == "/api/permission/request" && method == "GET" {
        return (
            200,
            json!({
                "location": { "directory": shared.directory },
                "data": shared.permissions.lock().unwrap().clone(),
            })
            .to_string(),
        );
    }
    if let Some(rid) = path
        .strip_prefix("/api/permission/")
        .and_then(|s| s.strip_suffix("/reply"))
    {
        if method == "POST" {
            let body: Value = serde_json::from_str(body_text).unwrap_or_default();
            let decision = body["decision"].as_str().unwrap_or("");
            let mut perms = shared.permissions.lock().unwrap();
            if let Some(idx) = perms.iter().position(|p| p["id"].as_str() == Some(rid)) {
                let req = perms.remove(idx);
                if decision == "always" {
                    let action = req["action"].clone();
                    let project_id = req["projectID"].clone();
                    for res in req["save"].as_array().into_iter().flatten() {
                        shared.saved_permissions.lock().unwrap().push(json!({
                            "id": format!("saved_{rid}"),
                            "projectID": project_id,
                            "action": action,
                            "resource": res,
                        }));
                    }
                }
                return (204, String::new());
            }
            return (404, "{}".to_owned());
        }
    }
    // H02 探针会话（供夹具走真实写门路由）
    if path == "/api/session" && method == "POST" {
        shared.probe_creates.fetch_add(1, Ordering::SeqCst);
        *shared.probe_title.lock().unwrap() = "probe:tuvis".to_owned();
        return (
            200,
            json!({ "data": { "id": shared.probe_id } }).to_string(),
        );
    }
    if path == format!("/api/session/{}", shared.probe_id) {
        if method == "PATCH" {
            let body: Value = serde_json::from_str(body_text).unwrap_or_default();
            let title = body["title"].as_str().unwrap_or("");
            let mut slot = shared.probe_title.lock().unwrap();
            *slot = title.to_owned();
            let ack_pid = shared.gate_ack_pid.load(Ordering::SeqCst);
            if title.starts_with("chal:") && ack_pid != 0 {
                shared.probe_challenges.fetch_add(1, Ordering::SeqCst);
                if let Some(nonce) = title.split(':').nth(1) {
                    let now = chrono::Utc::now().timestamp_millis();
                    *slot = format!("ack:{nonce}:{ack_pid}:{now}");
                }
            }
            return (204, String::new());
        }
        return (
            200,
            json!({
                "data": {
                    "id": shared.probe_id,
                    "title": shared.probe_title.lock().unwrap().clone(),
                    "agent": shared.current_agent.lock().unwrap().clone(),
                    "location": { "directory": shared.directory },
                }
            })
            .to_string(),
        );
    }

    let Some(rest) = path.strip_prefix("/api/session/") else {
        return (404, "{}".to_owned());
    };
    let mut segs = rest.split('/');
    let sid = segs.next().unwrap_or("");
    let is_busy = shared.busy.load(Ordering::SeqCst);
    match segs.next() {
        None if method == "GET" => {
            let time = if is_busy {
                json!({ "busy": 1_793_289_224_900i64 })
            } else if !shared.turn_events.lock().unwrap().is_empty() {
                json!({ "busy": 1_793_289_224_900i64, "idle": 1_793_289_224_960i64 })
            } else {
                json!({ "idle": 1_793_289_224_800i64 })
            };
            (
                200,
                json!({
                    "id": sid,
                    "projectID": "proj-m4",
                    "agent": shared.current_agent.lock().unwrap().clone(),
                    "location": { "directory": shared.directory },
                    "time": time,
                })
                .to_string(),
            )
        }
        Some("agent") if method == "POST" => {
            let body: Value = serde_json::from_str(body_text).unwrap_or_default();
            if let Some(ag) = body["agent"].as_str() {
                *shared.current_agent.lock().unwrap() = ag.to_owned();
                (204, String::new())
            } else {
                (400, "{}".to_owned())
            }
        }
        Some("interrupt") if method == "POST" => {
            shared.interrupts.fetch_add(1, Ordering::SeqCst);
            shared.busy.store(false, Ordering::SeqCst);
            (200, json!({ "interrupted": true }).to_string())
        }
        Some("message") if method == "GET" => {
            let mut data = Vec::new();
            if is_busy {
                data.push(json!({
                    "type": "user",
                    "id": "msg_busy_turn",
                    "text": "busy-turn",
                    "time": { "created": 1_793_289_224_900i64 },
                }));
            } else {
                let events = shared.turn_events.lock().unwrap();
                if !events.is_empty() {
                    data.push(json!({
                        "type": "user",
                        "id": "msg_busy_turn",
                        "text": "busy-turn",
                        "time": { "created": 1_793_289_224_900i64 },
                    }));
                    data.extend(events.iter().cloned());
                }
            }
            data.extend(shared.prompts.lock().unwrap().iter().cloned());
            (
                200,
                json!({ "data": data, "cursor": { "previous": null, "next": null } }).to_string(),
            )
        }
        Some("prompt") if method == "POST" => {
            if shared.prompt_refuse.load(Ordering::SeqCst) {
                return (409, "{}".to_owned());
            }
            let body: Value = serde_json::from_str(body_text).unwrap_or_default();
            let Some(id) = body["id"].as_str() else {
                return (400, "{}".to_owned());
            };
            let text = body["text"].as_str().unwrap_or("").to_owned();
            shared.prompts.lock().unwrap().push(json!({
                "type": "user",
                "id": id,
                "text": text,
                "time": { "created": chrono::Utc::now().timestamp_millis() },
            }));
            (200, json!({ "id": id }).to_string())
        }
        Some("form") => match segs.next() {
            None if method == "GET" => (
                200,
                json!({ "data": shared.forms.lock().unwrap().clone() }).to_string(),
            ),
            Some(fid) => match segs.next() {
                None if method == "GET" => {
                    let forms = shared.forms.lock().unwrap();
                    match forms.iter().find(|f| f["id"].as_str() == Some(fid)) {
                        Some(f) => (200, json!({ "data": f }).to_string()),
                        None => (404, "{}".to_owned()),
                    }
                }
                Some("reply") if method == "POST" => {
                    let body: Value = serde_json::from_str(body_text).unwrap_or_default();
                    let mut forms = shared.forms.lock().unwrap();
                    if let Some(f) = forms.iter_mut().find(|f| f["id"].as_str() == Some(fid)) {
                        f["state"] = json!({
                            "status": "answered",
                            "answer": body["answer"].clone(),
                        });
                        (204, String::new())
                    } else {
                        (404, "{}".to_owned())
                    }
                }
                _ => (404, "{}".to_owned()),
            },
            _ => (404, "{}".to_owned()),
        },
        Some("permission") => match segs.next() {
            None if method == "GET" => (
                200,
                json!({ "data": shared.permissions.lock().unwrap().clone() }).to_string(),
            ),
            Some(rid) => match segs.next() {
                None if method == "GET" => {
                    let perms = shared.permissions.lock().unwrap();
                    match perms.iter().find(|p| p["id"].as_str() == Some(rid)) {
                        Some(p) => (200, json!({ "data": p }).to_string()),
                        None => (404, "{}".to_owned()),
                    }
                }
                Some("reply") if method == "POST" => {
                    let body: Value = serde_json::from_str(body_text).unwrap_or_default();
                    let decision = body["decision"].as_str().unwrap_or("");
                    let mut perms = shared.permissions.lock().unwrap();
                    let pos = perms.iter().position(|p| p["id"].as_str() == Some(rid));
                    if let Some(idx) = pos {
                        let req = perms.remove(idx);
                        if decision == "always" {
                            let action = req["action"].clone();
                            let project_id = req["projectID"].clone();
                            for res in req["save"].as_array().into_iter().flatten() {
                                shared.saved_permissions.lock().unwrap().push(json!({
                                    "id": format!("saved_{rid}"),
                                    "projectID": project_id,
                                    "action": action,
                                    "resource": res,
                                }));
                            }
                        }
                        (204, String::new())
                    } else {
                        (404, "{}".to_owned())
                    }
                }
                _ => (404, "{}".to_owned()),
            },
            _ => (404, "{}".to_owned()),
        },
        Some("inbox") => match segs.next() {
            None if method == "GET" => (
                200,
                json!({ "data": shared.inbox.lock().unwrap().clone() }).to_string(),
            ),
            Some(item_id) if method == "DELETE" => {
                let mut inbox = shared.inbox.lock().unwrap();
                let before = inbox.len();
                inbox.retain(|item| item["id"].as_str() != Some(item_id));
                if inbox.len() < before {
                    (204, String::new())
                } else {
                    (404, "{}".to_owned())
                }
            }
            _ => (404, "{}".to_owned()),
        },
        _ => (404, "{}".to_owned()),
    }
}

#[derive(Default)]
struct NoopInjector;

impl Injector for NoopInjector {
    fn name(&self) -> &'static str {
        "m4-matrix-noop"
    }
    fn locate_and_inject(&self, _pid: u32, _text: &str) -> Result<(), String> {
        Err("terminal injection forbidden".into())
    }
    fn locate_and_send_key_inner(&self, _pid: u32, _key: &str) -> Result<(), String> {
        Err("terminal key injection forbidden".into())
    }
}

struct MatrixFixture {
    peer: MockPeer,
    store: DeviceStore,
    state: Arc<RemoteState>,
    app: axum::Router,
    dir: PathBuf,
    state_file: PathBuf,
    _temp: tempfile::TempDir,
}

impl MatrixFixture {
    fn set_service_version(&self, ver: &str) {
        self.peer.set_version(ver);
        std::fs::write(
            &self.state_file,
            json!({
                "id": PEER_SERVICE_ID,
                "version": ver,
                "url": self.peer.endpoint,
                "pid": PEER_PID,
                "password": "pw-matrix",
            })
            .to_string(),
        )
        .unwrap();
    }

    async fn with_h02_fixture() -> Self {
        let temp = tempfile::TempDir::new().expect("tempdir");
        let dir = temp.path().join("proj");
        std::fs::create_dir_all(&dir).unwrap();
        let dir = dir.canonicalize().unwrap();
        let peer = MockPeer::start(&dir).await;
        let state_file = temp.path().join("service.json");
        std::fs::write(
            &state_file,
            json!({
                "id": PEER_SERVICE_ID,
                "version": "2.6.6",
                "url": peer.endpoint,
                "pid": PEER_PID,
                "password": "pw-matrix",
            })
            .to_string(),
        )
        .unwrap();

        let conn = rusqlite::Connection::open_in_memory().expect("memory sqlite");
        multi_agents_manager_lib::database::schema::init(&conn).unwrap();
        multi_agents_manager_lib::database::migration::migrate(&conn).unwrap();
        let shared_conn = Arc::new(StdMutex::new(conn));
        let store = DeviceStore::Owned(shared_conn);
        store.with(|c| {
            for (id, name) in [(DEV_ID, "iPhone"), (DEV2_ID, "iPad")] {
                persist_device(
                    c,
                    &NewDevice {
                        id: id.into(),
                        name: name.into(),
                        ua: format!("ua-{id}"),
                        origin_ip: format!("127.0.0.1#{id}"),
                        via: "lan".into(),
                        paired_at: chrono::Utc::now().timestamp_millis(),
                    },
                )
                .unwrap();
            }
            c.execute(
                "INSERT OR REPLACE INTO settings (key, value) VALUES ('remote.opencode_native_enabled', 'true')",
                [],
            )
            .unwrap();
            c.execute(
                "INSERT OR REPLACE INTO settings (key, value) VALUES ('remote.opencode_interaction_policy', 'legacy_compatible')",
                [],
            )
            .unwrap();
        });

        let mut hub = NativeHub::with_sources(
            store.clone(),
            DiscoveryInput {
                state_file: state_file.clone(),
                home: temp.path().to_path_buf(),
            },
            Arc::new(|_| Some(PEER_STARTED_AT_MS)),
            Some(Arc::new(|_| false)),
            None,
        );
        let gate_home = temp.path().join("gate-home");
        std::fs::create_dir_all(&gate_home).unwrap();
        hub.arm_binding_gate_for_tests(
            Arc::new(|sid| {
                (sid == SESSION_ID).then(|| LockedWindow {
                    pid: GATE_LOCKED_PID,
                    started_at_ms: GATE_STARTED_AT_MS,
                    boot: Some(GATE_BOOT.to_owned()),
                })
            }),
            Arc::new(|pid| (pid == GATE_LOCKED_PID).then_some(GATE_STARTED_AT_MS)),
            Arc::new(|_| Some(attribution_evidence::H02_ANCHOR_SHA256.to_owned())),
            Arc::new(|_| Some(attribution_evidence::H02_ANCHOR_SHA256.to_owned())),
            500,
            5,
            gate_home,
        );
        let hub = Arc::new(hub);
        let dir_for_s1 = dir.clone();
        let dir_for_s2 = dir.clone();
        let make_ses = move |d: &Path| Session {
            turn_termination: multi_agents_manager_lib::session::TurnTermination::Unknown,
            dsh_instance_id: None,
            dsh_subagent: None,
            id: SESSION_ID.to_owned(),
            agent_type: AgentType::OpenCode,
            project_name: "m4".to_owned(),
            project_path: d.to_string_lossy().into_owned(),
            title: None,
            git_branch: None,
            github_url: None,
            status: SessionStatus::Waiting,
            last_message: None,
            last_message_role: None,
            last_message_subagent_report: false,
            flap_from_subagent_activity: false,
            last_activity_at: String::new(),
            pid: PEER_PID,
            cpu_usage: 0.0,
            active_subagent_count: 0,
            form: ProcessForm::Cli,
            jump_supported: false,
            unread: false,
            unread_turned_green_at_ms: None,
        };
        let state = Arc::new(RemoteState {
            confirm_source: Box::new(|_, _, _| Err("unused".into())),
            board_snapshot_source: None,
            dsh_control: multi_agents_manager_lib::services::dsh_control::disabled_arc(),
            dsh_auto_adapt_source: Arc::new(|| true),
            dsh_console_mount: None,
            dsh_console_upstream_source: None,
            ui_config_source: Box::new(|| None),
            subagent_source: HashMap::new(),
            subagent_message_source: HashMap::new(),
            capability_table: multi_agents_manager_lib::inject::capability::new_table(),
            session_source: Box::new(move || {
                let s = make_ses(&dir_for_s1);
                SessionsResponse {
                    sessions: vec![s],
                    total_count: 1,
                    waiting_count: 0,
                }
            }),
            fresh_session_snapshot: Box::new(move |_| {
                let s = make_ses(&dir_for_s2);
                multi_agents_manager_lib::adapter::scan_bus::FreshSnapshot {
                    data: SessionsResponse {
                        sessions: vec![s],
                        total_count: 1,
                        waiting_count: 0,
                    },
                    window_creations: Default::default(),
                    version: 1,
                    epoch: 1,
                    degraded: false,
                    scanned_at: std::time::Instant::now(),
                    relay_observations: Vec::new(),
                }
            }),
            pairing_counter: Box::new(Vec::new),
            board_hidden_ids: Box::new(Vec::new),
            board_hidden_hide: Arc::new(|_| 0usize),
            board_hidden_unhide: Arc::new(|_| 0usize),
            unread_mark_read: Arc::new(|_, _, _| ()),
            session_close: Arc::new(|_| Ok(())),
            store: store.clone(),
            host_source: Box::new(|| json!({ "host": { "name": "m4", "hostId": HOST_ID } })),
            message_source: Box::new(|_, _, _| Err("unused".into())),
            path_source: Box::new(|_, _, _| (Vec::new(), false)),
            watcher_tx: tokio::sync::broadcast::channel(64).0,
            sse_registry: Arc::new(SseRegistry::default()),
            max_devices_source: Box::new(|| 3),
            pin_limiter: StdMutex::new(multi_agents_manager_lib::remote::pin::PinRateLimiter::new()),
            global_pin_limiter: StdMutex::new(
                multi_agents_manager_lib::remote::pin::PinRateLimiter::global(),
            ),
            pin_source: Box::new(|| Some("1234".into())),
            now_source: Arc::new(|| chrono::Utc::now().timestamp_millis()),
            via_hosts_source: Box::new(|| None),
            rate_bucket_channels_source: Box::new(Vec::new),
            home_source: Box::new(|| None),
            injector: Arc::new(NoopInjector),
            resume_spawner: Arc::new(|_| Err("disabled".into())),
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
            peer,
            store,
            state,
            app,
            dir,
            state_file,
            _temp: temp,
        }
    }

    fn session(&self) -> Session {
        Session {
            turn_termination: multi_agents_manager_lib::session::TurnTermination::Unknown,
            dsh_instance_id: None,
            dsh_subagent: None,
            id: SESSION_ID.to_owned(),
            agent_type: AgentType::OpenCode,
            project_name: "m4".to_owned(),
            project_path: self.dir.to_string_lossy().into_owned(),
            title: None,
            git_branch: None,
            github_url: None,
            status: SessionStatus::Waiting,
            last_message: None,
            last_message_role: None,
            last_message_subagent_report: false,
            flap_from_subagent_activity: false,
            last_activity_at: String::new(),
            pid: PEER_PID,
            cpu_usage: 0.0,
            active_subagent_count: 0,
            form: ProcessForm::Cli,
            jump_supported: false,
            unread: false,
            unread_turned_green_at_ms: None,
        }
    }

    async fn view(&self) -> (StatusCode, Value) {
        let req = Request::builder()
            .method("GET")
            .uri(format!("/m/api/v1/opencode/view?session_id={SESSION_ID}"))
            .header("cookie", COOKIE)
            .body(Body::empty())
            .unwrap();
        let resp = self.app.clone().oneshot(req).await.unwrap();
        let st = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), 8 * 1024 * 1024)
            .await
            .unwrap();
        let val = serde_json::from_slice(&bytes).unwrap_or_default();
        (st, val)
    }

    async fn action(
        &self,
        body: Value,
        cap_rev: Option<&str>,
        obj_rev: Option<&str>,
        row_rev: Option<&str>,
    ) -> (StatusCode, Value) {
        let mut b = Request::builder()
            .method("POST")
            .uri("/m/api/v1/opencode/actions")
            .header("cookie", COOKIE)
            .header("content-type", "application/json");
        if let Some(v) = cap_rev {
            b = b.header("x-opencode-capability-revision", v);
        }
        if let Some(v) = obj_rev {
            b = b.header("x-opencode-object-revision", v);
        }
        if let Some(v) = row_rev {
            b = b.header("x-opencode-outbox-row-revision", v);
        }
        let resp = self
            .app
            .clone()
            .oneshot(b.body(Body::from(body.to_string())).unwrap())
            .await
            .unwrap();
        let st = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), 8 * 1024 * 1024)
            .await
            .unwrap();
        let val = serde_json::from_slice(&bytes).unwrap_or_default();
        (st, val)
    }
}

// ============================================================================
// 第一部分：零模型调用真机无法触达的操作与反例补齐（模拟上游产品链集成）
// ============================================================================

fn assert_blocked(status: StatusCode, body: &Value, code: &str) {
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["error"], code);
    assert_eq!(body["reasonCode"], code);
    let stage = &body["connectivityStages"][7];
    assert_eq!(stage["id"], "S8");
    assert_eq!(stage["status"], "fail");
    assert_eq!(stage["reasonCode"], "preflight_blocked");
}

fn send_body(action_id: &str, token: &str, text: &str) -> Value {
    json!({
        "actionId": action_id,
        "sessionId": SESSION_ID,
        "bindingToken": token,
        "operation": {
            "kind": "send",
            "text": text,
            "delivery": "queue",
            "attachmentPaths": [],
            "clientMessageId": format!("msg_{action_id}"),
        }
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mock_busy_queue_two_items_dispatches_only_head_on_natural_idle() {
    let f = MatrixFixture::with_h02_fixture().await;
    f.peer.set_busy(true);
    let (st, view) = f.view().await;
    assert_eq!(st, StatusCode::OK, "{view}");
    let token = view["bindingToken"].as_str().unwrap().to_owned();
    let cap = view["capabilityRevision"].as_str().unwrap().to_owned();

    for (aid, text) in [("act_bq_1", "head-msg"), ("act_bq_2", "second-msg")] {
        let (s, r) = f
            .action(send_body(aid, &token, text), Some(&cap), None, None)
            .await;
        assert_eq!(s, StatusCode::OK, "{aid}: {r}");
        assert_eq!(r["state"], "queued", "{aid}: {r}");
    }
    assert_eq!(f.peer.prompt_count(), 0, "忙态入队期间上游必须零写入");

    // 回合自然结束后执行一次 flush_outbox：必须恰续派队首 1 条，第 2 条留 queued。
    f.peer.finish_busy_turn_naturally();
    f.state
        .opencode_native
        .flush_outbox(&f.session())
        .await
        .unwrap();
    let states: Vec<(String, String, Option<String>)> = f.store.with(|c| {
        let mut stmt = c
            .prepare("SELECT action_id, state, reason_code FROM opencode_native_actions WHERE action_id IN ('act_bq_1','act_bq_2') ORDER BY action_id")
            .unwrap();
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .map(|r| r.unwrap())
            .collect()
    });
    assert_eq!(
        f.peer.prompt_count(),
        1,
        "自然结束后必须恰续派队首 1 条; states={states:?}"
    );
    assert_eq!(
        states
            .iter()
            .map(|(a, s, _)| (a.as_str(), s.as_str()))
            .collect::<Vec<_>>(),
        vec![("act_bq_1", "confirmed"), ("act_bq_2", "queued")]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mock_stop_answer_permissions_retract_and_agent_switch() {
    let f = MatrixFixture::with_h02_fixture().await;
    f.peer.set_busy(true);
    let (st, v_busy) = f.view().await;
    assert_eq!(st, StatusCode::OK);
    let token = v_busy["bindingToken"].as_str().unwrap().to_owned();
    let cap_busy = v_busy["capabilityRevision"].as_str().unwrap().to_owned();
    let obj_busy = v_busy["objectRevision"].as_str().unwrap().to_owned();

    // 1. StopSession（仅中断原忙回合）
    let (s_stop, r_stop) = f
        .action(
            json!({
                "actionId": "act_m4_stop",
                "sessionId": SESSION_ID,
                "bindingToken": token,
                "operation": { "kind": "stop_session" }
            }),
            Some(&cap_busy),
            Some(&obj_busy),
            None,
        )
        .await;
    assert_eq!(s_stop, StatusCode::OK, "stop failed: {r_stop}");
    assert_eq!(f.peer.interrupt_count(), 1);

    // 2. AnswerGroup（整组答题 + 正式答案回读）
    f.peer.set_forms(vec![json!({
        "id": "frm-m4",
        "sessionID": SESSION_ID,
        "title": "M4 Form",
        "fields": [{
            "key": "q0",
            "title": "Color",
            "type": "string",
            "required": true,
            "options": [
                { "value": "red", "label": "Red" },
                { "value": "blue", "label": "Blue" }
            ],
            "custom": false
        }],
        "state": { "status": "pending" }
    })]);
    // 3. PermissionOnce / PermissionReject / PermissionAlways（含 projectID 保存规则回读）
    f.peer.set_permissions(vec![
        json!({ "id": "perm-once", "sessionID": SESSION_ID, "projectID": "proj-m4", "action": "bash", "resources": ["echo 1"], "save": ["echo *"], "metadata": {} }),
        json!({ "id": "perm-rej", "sessionID": SESSION_ID, "projectID": "proj-m4", "action": "bash", "resources": ["rm -rf"], "save": ["rm *"], "metadata": {} }),
        json!({ "id": "perm-all", "sessionID": SESSION_ID, "projectID": "proj-m4", "action": "read", "resources": ["README.md"], "save": ["*.md"], "metadata": {} }),
    ]);
    // 4. Retract 原生 inbox
    f.peer.set_inbox(vec![json!({
        "id": "ibx-m4",
        "type": "user",
        "payload": { "text": "to retract" },
        "delivery": "queue"
    })]);

    let (_, view) = f.view().await;
    let cap = view["capabilityRevision"].as_str().unwrap().to_owned();
    let form_pending = view["pending"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == "frm-m4")
        .expect("frm-m4 in pending");
    let form_ctx = form_pending["context_token"].as_str().unwrap().to_owned();
    let form_rev = form_pending["objectRevision"].as_str().map(str::to_owned);
    let (s_ans, r_ans) = f
        .action(
            json!({
                "actionId": "act_m4_answer",
                "sessionId": SESSION_ID,
                "bindingToken": token,
                "operation": {
                    "kind": "answer",
                    "formId": "frm-m4",
                    "contextToken": form_ctx,
                    "answers": { "q0": { "kind": "text", "value": "blue" } }
                }
            }),
            Some(&cap),
            form_rev.as_deref(),
            None,
        )
        .await;
    assert_eq!(s_ans, StatusCode::OK, "answer failed: {r_ans}");
    assert_eq!(r_ans["state"], "confirmed", "{r_ans}");
    assert_eq!(r_ans["nativeId"], "frm-m4", "{r_ans}");

    for (aid, rid, decision) in [
        ("act_m4_p_once", "perm-once", "once"),
        ("act_m4_p_rej", "perm-rej", "reject"),
        ("act_m4_p_all", "perm-all", "always"),
    ] {
        let p = view["pending"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["id"] == rid)
            .unwrap_or_else(|| panic!("{rid} missing in pending: {view}"));
        let p_ctx = p["context_token"].as_str().unwrap().to_owned();
        let p_rev = p["objectRevision"].as_str().map(str::to_owned);
        let (sp, rp) = f
            .action(
                json!({
                    "actionId": aid,
                    "sessionId": SESSION_ID,
                    "bindingToken": token,
                    "operation": {
                        "kind": "decide",
                        "requestId": rid,
                        "contextToken": p_ctx,
                        "decision": decision
                    }
                }),
                Some(&cap),
                p_rev.as_deref(),
                None,
            )
            .await;
        assert_eq!(sp, StatusCode::OK, "{aid} failed: {rp}");
        // 旧单槽替身没有已验逐连接的正式事件，204 与待办消失只能证明受理。
        assert_eq!(rp["state"], "acknowledged", "{aid}: {rp}");
        assert!(rp["nativeId"].is_null(), "{aid}: {rp}");
        let before = f.peer.shared.permissions.lock().unwrap().clone();
        assert!(!before.iter().any(|p| p["id"] == rid));
        for endpoint in ["verify", "abandon-unconfirmed"] {
            let response = f
                .app
                .clone()
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri(format!("/m/api/v1/opencode/actions/{aid}/{endpoint}"))
                        .header("cookie", COOKIE)
                        .header("content-type", "application/json")
                        .body(Body::from("{}"))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            let result: Value = serde_json::from_slice(
                &axum::body::to_bytes(response.into_body(), 65536)
                    .await
                    .unwrap(),
            )
            .unwrap();
            assert_eq!(result["state"], "acknowledged", "{result}");
            if endpoint == "abandon-unconfirmed" {
                assert_eq!(result["reasonCode"], "user_abandoned");
            }
            assert_eq!(*f.peer.shared.permissions.lock().unwrap(), before);
        }
    }
    let saved = f.peer.saved_permissions();
    assert_eq!(saved.len(), 1, "always must persist 1 saved permission");
    assert_eq!(saved[0]["projectID"], "proj-m4");

    let ibx_rev = view["inbox"][0]["objectRevision"]
        .as_str()
        .map(str::to_owned);
    let (s_ret, r_ret) = f
        .action(
            json!({
                "actionId": "act_m4_retract",
                "sessionId": SESSION_ID,
                "bindingToken": token,
                "operation": { "kind": "retract", "itemId": "ibx-m4" }
            }),
            Some(&cap),
            ibx_rev.as_deref(),
            None,
        )
        .await;
    assert_eq!(s_ret, StatusCode::OK, "retract failed: {r_ret}");
    assert!(
        f.peer.shared.inbox.lock().unwrap().is_empty(),
        "上游 inbox 应已收到 DELETE 并移除 ibx-m4"
    );
    // 无 SSE `inbox_cancelled` 证据时，回读仅见列表为空须诚实保持 unconfirmed(native_id_absent)。
    assert_eq!(r_ret["state"], "unconfirmed", "{r_ret}");
    assert_eq!(r_ret["reasonCode"], "native_id_absent", "{r_ret}");
    // 清理该未决动作以不阻断后续 SetAgent（模拟用户确认/放弃后继续操作）。
    let _ = f
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/m/api/v1/opencode/actions/act_m4_retract/abandon-unconfirmed")
                .header("cookie", COOKIE)
                .header("content-type", "application/json")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();

    // 5. SetAgent
    let (s_ag, r_ag) = f
        .action(
            json!({
                "actionId": "act_m4_agent",
                "sessionId": SESSION_ID,
                "bindingToken": token,
                "operation": { "kind": "set_agent", "agent": "plan" }
            }),
            Some(&cap),
            None,
            None,
        )
        .await;
    assert_eq!(s_ag, StatusCode::OK, "set_agent failed: {r_ag}");
    assert_eq!(f.peer.current_agent(), "plan");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mock_device_revoked_and_service_pid_mismatch_rejected_with_zero_writes() {
    let f = MatrixFixture::with_h02_fixture().await;
    let (_, view) = f.view().await;
    let token = view["bindingToken"].as_str().unwrap().to_owned();
    let cap = view["capabilityRevision"].as_str().unwrap().to_owned();

    // 单服务模拟 /api/info 自报另一 PID。真实双服务归属另由物理链验证。
    f.peer.set_info_pid(9999);
    let writes_before = f.peer.writes();
    let (s_sb, r_sb) = f
        .action(
            send_body("act_m4_split_brain", &token, "must not send"),
            Some(&cap),
            None,
            None,
        )
        .await;
    assert_blocked(s_sb, &r_sb, "OC_GENERATION_MISMATCH");
    assert_eq!(f.peer.writes(), writes_before);

    // 恢复正常 PID，再撤权设备 → 403 且零写入。
    f.peer.set_info_pid(PEER_PID);
    f.store.with(|c| {
        revoke_device(c, DEV_ID).unwrap();
    });
    let (s_rev, _) = f
        .action(
            send_body("act_m4_dev_revoked", &token, "must not send"),
            Some(&cap),
            None,
            None,
        )
        .await;
    assert_eq!(s_rev, StatusCode::FORBIDDEN);
    assert_eq!(f.peer.writes(), writes_before);
    assert_eq!(f.peer.prompt_count(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mock_d25_unconfirmed_abandon_across_refresh_unlocks_next_action() {
    let f = MatrixFixture::with_h02_fixture().await;
    let (_, view) = f.view().await;
    let token = view["bindingToken"].as_str().unwrap().to_owned();
    let cap = view["capabilityRevision"].as_str().unwrap().to_owned();

    // 注入 upstream 409 使首次发送进入 unconfirmed。
    f.peer.shared.prompt_refuse.store(true, Ordering::SeqCst);
    let (s1, r1) = f
        .action(
            send_body("act_m4_d25_fail", &token, "will-unconfirm"),
            Some(&cap),
            None,
            None,
        )
        .await;
    assert_eq!(s1, StatusCode::OK, "{r1}");
    assert_eq!(r1["state"], "unconfirmed", "{r1}");

    // 模拟 F5 刷新后经真实路由执行 abandon-unconfirmed，再验证下一次操作成功。
    let (s_ab, _r_ab) = f
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/m/api/v1/opencode/actions/act_m4_d25_fail/abandon-unconfirmed")
                .header("cookie", COOKIE)
                .header("content-type", "application/json")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap()
        .into_parts();
    assert!(
        s_ab.status.is_success(),
        "abandon must succeed across refresh: {:?}",
        s_ab.status
    );
    f.peer.shared.prompt_refuse.store(false, Ordering::SeqCst);
    let (s2, r2) = f
        .action(
            send_body("act_m4_d25_next", &token, "after-unlock"),
            Some(&cap),
            None,
            None,
        )
        .await;
    assert_eq!(s2, StatusCode::OK, "next action after unlock failed: {r2}");
    assert_eq!(r2["state"], "confirmed", "{r2}");
    assert_eq!(f.peer.prompt_count(), 1);
}

// ============================================================================
// 第二部分：v4.2 §5.1 全部 8 项强制能力自适应契约变异矩阵（同一构建产物）
// ============================================================================

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn adaptive_matrix_item1_version_change_compatible_contract_sends() {
    let f = MatrixFixture::with_h02_fixture().await;
    f.set_service_version("9.9.9-future");
    let (st, view) = f.view().await;
    assert_eq!(st, StatusCode::OK, "{view}");
    assert_eq!(view["capabilities"]["send"]["allowed"], true);
    let token = view["bindingToken"].as_str().unwrap().to_owned();
    let cap = view["capabilityRevision"].as_str().unwrap().to_owned();
    let (s, r) = f
        .action(
            send_body("act_mx_1", &token, "v9.9.9"),
            Some(&cap),
            None,
            None,
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{r}");
    assert_eq!(r["state"], "confirmed");
    assert_eq!(f.peer.prompt_count(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn adaptive_matrix_item2_cosmetic_description_and_optional_field_sends() {
    let f = MatrixFixture::with_h02_fixture().await;
    let mut doc = load_full_contract();
    doc["info"]["description"] = json!("new release prose");
    doc["paths"]["/api/session/{sessionID}/prompt"]["post"]["description"] =
        json!("cosmetic update");
    doc["paths"]["/api/session/{sessionID}/prompt"]["post"]["requestBody"]["content"]
        ["application/json"]["schema"]["properties"]["futureOptional"] =
        json!({ "type": "string" });
    f.peer.set_contract(doc);
    let (st, view) = f.view().await;
    assert_eq!(st, StatusCode::OK);
    let token = view["bindingToken"].as_str().unwrap().to_owned();
    let cap = view["capabilityRevision"].as_str().unwrap().to_owned();
    let (s, r) = f
        .action(
            send_body("act_mx_2", &token, "cosmetic-ok"),
            Some(&cap),
            None,
            None,
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{r}");
    assert_eq!(r["state"], "confirmed");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn adaptive_matrix_item3_missing_steer_keeps_send_and_local_queue() {
    let f = MatrixFixture::with_h02_fixture().await;
    let mut doc = load_full_contract();
    doc["components"]["schemas"]["Session.Inbox.Delivery"]["enum"] = json!(["queue"]);
    doc["paths"]["/api/session/{sessionID}/prompt"]["post"]["requestBody"]["content"]
        ["application/json"]["schema"]["properties"]["delivery"]["enum"] = json!(["queue"]);
    f.peer.set_contract(doc);
    let (_, view) = f.view().await;
    assert_eq!(view["capabilities"]["send"]["allowed"], true);
    assert_eq!(view["capabilities"]["promote_inbox"]["allowed"], false);
    assert_eq!(view["operationDecisions"]["steer"]["allowed"], false);
    let token = view["bindingToken"].as_str().unwrap().to_owned();
    let cap = view["capabilityRevision"].as_str().unwrap().to_owned();
    let (s, r) = f
        .action(
            send_body("act_mx_3", &token, "no-steer-ok"),
            Some(&cap),
            None,
            None,
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{r}");
    assert_eq!(r["state"], "confirmed");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn adaptive_matrix_item4_missing_files_allows_text_hides_attachments() {
    let f = MatrixFixture::with_h02_fixture().await;
    let mut doc = load_full_contract();
    doc["paths"]["/api/session/{sessionID}/prompt"]["post"]["requestBody"]["content"]
        ["application/json"]["schema"]["properties"]
        .as_object_mut()
        .unwrap()
        .remove("files");
    f.peer.set_contract(doc);
    let (_, view) = f.view().await;
    assert_eq!(view["capabilities"]["send"]["allowed"], true);
    assert_eq!(
        view["operationDecisions"]["attachments"]["allowed"], false,
        "files 字段缺失时 attachments 必须关闭: {view}"
    );
    let token = view["bindingToken"].as_str().unwrap().to_owned();
    let cap = view["capabilityRevision"].as_str().unwrap().to_owned();
    let (s, r) = f
        .action(
            send_body("act_mx_4", &token, "text-only-ok"),
            Some(&cap),
            None,
            None,
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{r}");
    assert_eq!(r["state"], "confirmed");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn adaptive_matrix_item5_missing_permission_saved_disables_only_always() {
    let f = MatrixFixture::with_h02_fixture().await;
    let mut doc = load_full_contract();
    doc["paths"]
        .as_object_mut()
        .unwrap()
        .remove("/api/permission/saved");
    f.peer.set_contract(doc);
    let (_, view) = f.view().await;
    assert_eq!(view["capabilities"]["send"]["allowed"], true);
    assert_eq!(view["capabilities"]["permission_once"]["allowed"], true);
    assert_eq!(view["capabilities"]["permission_reject"]["allowed"], true);
    assert_eq!(view["capabilities"]["permission_always"]["allowed"], false);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn adaptive_matrix_item6_missing_id_correlation_blocks_send() {
    let f = MatrixFixture::with_h02_fixture().await;
    let mut doc = load_full_contract();
    doc["paths"]["/api/session/{sessionID}/prompt"]["post"]["responses"]["200"]["content"]
        ["application/json"]["schema"] = json!({
        "type": "object",
        "properties": { "sessionID": { "type": "string" } }
    });
    f.peer.set_contract(doc);
    let (_, view) = f.view().await;
    assert_eq!(view["capabilities"]["send"]["allowed"], false);
    let code = "OC_CONTRACT_ID_UNSUPPORTED";
    assert_eq!(view["capabilities"]["send"]["reasonCode"], code);
    let token = view["bindingToken"].as_str().unwrap().to_owned();
    let cap = view["capabilityRevision"].as_str().unwrap().to_owned();
    let (s, receipt) = f
        .action(
            send_body("act_mx_6", &token, "must-block"),
            Some(&cap),
            None,
            None,
        )
        .await;
    assert_blocked(s, &receipt, code);
    f.peer.assert_only_echo_probe();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn adaptive_matrix_item7_service_version_mismatch_rejects_stale_click() {
    // 保留原版本与契约同时变化的场景，对照契约不变的结果。两者都先在版本核验
    // 被拒，单独改变契约的旧点击见 r3_operation_evidence_physical_contract_refresh。
    for change_contract in [false, true] {
        let f = MatrixFixture::with_h02_fixture().await;
        let (before, view_before) = f.view().await;
        assert_eq!(before, StatusCode::OK);
        assert_eq!(view_before["capabilities"]["send"]["allowed"], true);
        let token = view_before["bindingToken"].as_str().unwrap().to_owned();
        let stale_cap = view_before["capabilityRevision"]
            .as_str()
            .unwrap()
            .to_owned();

        if change_contract {
            let mut changed = load_full_contract();
            assert!(changed["paths"]
                .as_object_mut()
                .unwrap()
                .remove("/api/permission/saved")
                .is_some());
            f.peer.set_contract(changed);
        }
        f.peer.set_version("2.6.7-contract-drift");
        std::fs::write(
            &f.state_file,
            json!({
                "id": "svc-m4-matrix-v2",
                "version": "2.6.7-contract-drift",
                "url": f.peer.endpoint,
                "pid": PEER_PID,
                "password": "pw-matrix",
            })
            .to_string(),
        )
        .unwrap();
        let (st_after, view_after) = f.view().await;
        assert_eq!(st_after, StatusCode::CONFLICT);
        assert_eq!(view_after["reasonCode"], "OC_VERSION_MISMATCH");

        let (s, r) = f
            .action(
                send_body("act_mx_7_stale", &token, "stale-click"),
                Some(&stale_cap),
                None,
                None,
            )
            .await;
        assert_blocked(s, &r, "OC_VERSION_MISMATCH");
        assert_eq!(f.peer.writes(), 0);
        assert_eq!(f.peer.prompt_count(), 0);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn adaptive_matrix_item8_legacy_queued_item_refuses_auto_dispatch_on_new_gen() {
    let f = MatrixFixture::with_h02_fixture().await;
    let directory = f.dir.to_string_lossy().into_owned();
    let (_, view) = f.view().await;
    let token = view["bindingToken"].as_str().unwrap().to_owned();
    let cap = view["capabilityRevision"].as_str().unwrap().to_owned();

    // 暂停后入队 1 条，再抹除三列回合证据模拟升级前遗留冻结队列项。
    let (sp, rp) = f
        .action(
            json!({
                "actionId": "act_mx_8_pause",
                "sessionId": SESSION_ID,
                "bindingToken": token,
                "operation": { "kind": "set_outbox_paused", "paused": true, "expectedRevision": 0 }
            }),
            None,
            None,
            None,
        )
        .await;
    assert_eq!(sp, StatusCode::OK, "{rp}");
    let (sq, rq) = f
        .action(
            send_body("act_mx_8_legacy_q", &token, "legacy-frozen"),
            Some(&cap),
            None,
            None,
        )
        .await;
    assert_eq!(sq, StatusCode::OK, "{rq}");
    f.store.with(|c| {
        c.execute(
            "UPDATE opencode_outbox SET previous_turn_id=NULL, started_turn_id=NULL, turn_terminal_evidence=NULL WHERE action_id='act_mx_8_legacy_q'",
            [],
        )
        .unwrap();
        c.execute(
            "UPDATE opencode_outbox_targets SET paused=0 WHERE session_id=?1 AND directory=?2",
            rusqlite::params![SESSION_ID, directory],
        )
        .unwrap();
    });
    f.set_service_version("9.9.9-upgraded");
    f.state
        .opencode_native
        .flush_outbox(&f.session())
        .await
        .unwrap();
    let st: String = f.store.with(|c| {
        c.query_row(
            "SELECT state FROM opencode_native_actions WHERE action_id='act_mx_8_legacy_q'",
            [],
            |r| r.get(0),
        )
        .unwrap()
    });
    assert_eq!(st, "queued", "遗留队列项不得自动借用新代资格投递");
    assert_eq!(f.peer.prompt_count(), 0);
}

#[test]
fn adaptive_matrix_operation_id_coverage_sanity() {
    assert_eq!(NativeOperationId::ALL.len(), 13);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn adaptive_matrix_h02_fixture_contract_missing_and_partial_s6_stages() {
    use multi_agents_manager_lib::services::opencode_native::connectivity;
    use multi_agents_manager_lib::services::opencode_native::types::codes;

    // 1. 缺失消息回读端点（GET /api/session/{sessionID}/message）→ 拒绝 Send，
    //    S6 映射为 fail(OC_CONTRACT_MISSING)，绝不误放行或误报 S5 桥故障。
    let f_missing = MatrixFixture::with_h02_fixture().await;
    let mut no_readback = load_full_contract();
    no_readback["paths"]
        .as_object_mut()
        .unwrap()
        .remove("/api/session/{sessionID}/message");
    f_missing.peer.set_contract(no_readback);
    let (st_missing, v_missing) = f_missing.view().await;
    let stages_missing = v_missing["connectivityStages"]
        .as_array()
        .expect("connectivityStages must exist");
    assert_eq!(stages_missing.len(), 8);
    assert_eq!(st_missing, StatusCode::OK);
    assert_eq!(v_missing["capabilities"]["send"]["allowed"], false);
    assert_eq!(
        v_missing["capabilities"]["send"]["reasonCode"],
        codes::OC_CONTRACT_MISSING
    );
    assert_eq!(stages_missing[5]["id"], "S6");
    assert_eq!(stages_missing[5]["status"], "fail");
    assert_eq!(stages_missing[5]["reasonCode"], codes::OC_CONTRACT_MISSING);
    let tok = v_missing["bindingToken"].as_str().unwrap();
    let cap = v_missing["capabilityRevision"].as_str().unwrap();
    assert!(!tok.is_empty() && !cap.is_empty());
    let (s_blk, receipt) = f_missing
        .action(
            send_body("act_mx_p2_missing", tok, "must-block"),
            Some(cap),
            None,
            None,
        )
        .await;
    assert_blocked(s_blk, &receipt, codes::OC_CONTRACT_MISSING);
    f_missing.peer.assert_only_echo_probe();

    // 2. 同时缺失 files 与 /api/permission/saved → 保留纯文本 Send 与 S6=ok(ready)，
    //    精准关闭 attachments 与 permission_always（部分能力不误准入、不全盘误杀）。
    let f_partial = MatrixFixture::with_h02_fixture().await;
    let mut partial = load_full_contract();
    partial["paths"]["/api/session/{sessionID}/prompt"]["post"]["requestBody"]["content"]
        ["application/json"]["schema"]["properties"]
        .as_object_mut()
        .unwrap()
        .remove("files");
    partial["paths"]
        .as_object_mut()
        .unwrap()
        .remove("/api/permission/saved");
    f_partial.peer.set_contract(partial);
    let (st_partial, v_partial) = f_partial.view().await;
    assert_eq!(st_partial, StatusCode::OK, "{v_partial}");
    assert_eq!(v_partial["capabilities"]["send"]["allowed"], true);
    assert_eq!(
        v_partial["operationDecisions"]["attachments"]["allowed"],
        false
    );
    assert_eq!(
        v_partial["capabilities"]["permission_always"]["allowed"],
        false
    );
    assert_eq!(
        v_partial["capabilities"]["permission_once"]["allowed"],
        true
    );
    let stages_partial = v_partial["connectivityStages"]
        .as_array()
        .expect("connectivityStages on partial view");
    assert_eq!(stages_partial.len(), 8);
    assert_eq!(stages_partial[5]["id"], "S6");
    assert_eq!(stages_partial[5]["status"], "ok");
    assert_eq!(stages_partial[5]["reasonCode"], "ready");

    // 3. 契约缺失错误直映射至 S6，且 S5 保持 skipped。
    let err_stages = connectivity::build_stages_for_error(codes::OC_CONTRACT_MISSING, None, None);
    assert_eq!(err_stages.len(), 8);
    assert_eq!(err_stages[4].id, "S5");
    assert_eq!(err_stages[4].status, "skipped");
    assert_eq!(err_stages[5].id, "S6");
    assert_eq!(err_stages[5].status, "fail");
    assert_eq!(err_stages[5].reason_code, Some(codes::OC_CONTRACT_MISSING));
}
