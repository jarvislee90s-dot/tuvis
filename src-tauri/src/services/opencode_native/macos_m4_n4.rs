//! R2-WP6 隔离真机裸命令 `opencode v2.6.6` N4 全操作验收（A0–A10，零测试准入注入、零假绿）。
//!
//! 严格纪律：
//! - 仅在 `/tmp/oc_m4_n4_*` 下通过 `env -i` 完整隔离执行（`opencode debug paths` 全路径
//!   realpath 核验、`autoupdate: false`、`share: "disabled"`、`model: "none/disabled-model"`、
//!   `NO_PROXY=127.0.0.1,localhost`、零模型调用）；
//! - 零测试准入注入（不使用 `set_windows_operation_evidence_for_tests`，不修改
//!   `attribution_evidence.rs`，不绕过真实 `BridgeRuntime` v2 / SQLite 退役表 /
//!   `VerifiedHttpConnection::verify_acceptor` / `remote::server::router`）；
//! - 结束后经 `CleanupGuard`（Drop）全量清理 `/tmp/oc_m4_n4_*` 与本轮拉起的隔离 `tmux`/进程；
//! - 显式运行命令（切勿运行仓库其他 `--ignored`）：
//!   `cargo test --manifest-path src-tauri/Cargo.toml --lib services::opencode_native::macos_m4_n4::live_isolated_bare_opencode_m4_n4_acceptance -- --ignored --exact --nocapture --test-threads=1`

use std::collections::HashMap;
use std::io::{BufRead as _, BufReader as StdBufReader, Write as _};
use std::net::SocketAddr;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::http::{Request, StatusCode};
use base64::Engine as _;
use rusqlite::Connection;
use serde_json::{json, Value};
use sha2::{Digest as _, Sha256};
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::net::UnixStream;
use tower::ServiceExt as _;

use super::actions::client_message_id_of;
use super::binding_key_macos;
use super::bridge::{BridgePaths, BridgeRuntime, PeerBridgeStatus};
use super::bridge_core::{
    native_creation_state_for_pid, RetiredIncarnationStore, BRIDGE_INCARNATION_RETIRED,
};
use super::bridge_install::BridgeInstall;
use super::discovery::discover;
use super::macos_process::process_creation;
use super::macos_tcp_table::established_service_peer_detailed;
use super::peer_target::{PeerRejectReason, PeerSelectionOutcome, VerifiedPeer};
use super::projection::NativeHub;
use super::types::DiscoveryInput;
use crate::database::dao::opencode_bridge_retired;
use crate::database::dao::opencode_upload_objects;
use crate::inject::engine::Injector;
use crate::monitor::opencode_observation::{self, ResolvedObservation};
use crate::remote::pairing::{persist_device, DeviceStore, NewDevice};
use crate::remote::server::{router, CreateTaskHub, RemoteState, SseRegistry};
use crate::session::{AgentType, ProcessForm, Session, SessionStatus, SessionsResponse};

const TUI_OBSERVER_SRC: &str = include_str!("../../monitor/opencode_tui_route.mjs");
const BASIC_USER: &str = "opencode";
const DEV_ID: &str = "dev-m4";
const COOKIE: &str = "mam_device=dev-m4";
const HOST_ID: &str = "m4-host";

/// 最小 1×1 PNG 合法字节（无隐私、确定性 SHA-256）。
const TINY_PNG: &[u8] = &[
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f, 0x15, 0xc4,
    0x89, 0x00, 0x00, 0x00, 0x0a, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0x00, 0x01, 0x00, 0x00,
    0x05, 0x00, 0x01, 0x0d, 0x0a, 0x2d, 0xb4, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae,
    0x42, 0x60, 0x82,
];

/// A10 专用只读测试 TUI 插件：未设 `TUVIS_TEST_PROXY_PORT` 时完全惰性；
/// 仅在 A10 中持有到本机 `python3` 代理端口的纯回环 TCP 连接（零 HTTP / 零模型调用）。
const PROXY_SOCKET_TEST_PLUGIN: &str = r#"import net from "node:net";

export default {
  id: "tuvis-proxy-socket-test",
  setup() {
    const port = Number(process.env.TUVIS_TEST_PROXY_PORT || "0");
    if (!Number.isInteger(port) || port <= 0) {
      return () => {};
    }
    const socket = net.createConnection({ host: "127.0.0.1", port });
    socket.setNoDelay(true);
    socket.on("error", () => {});
    return () => {
      try {
        socket.destroy();
      } catch {}
    };
  },
};
"#;

/// A10 专用非 OpenCode 本机代理服务（纯回环监听 + 控制端口按需建立/关闭到服务 B 的出向连接）。
const PY_PROXY_SCRIPT: &str = r#"import select, socket, sys, threading

clients = []
outgoing = []
lock = threading.Lock()
stop = threading.Event()

def accept_proxy(srv):
    srv.settimeout(0.2)
    while not stop.is_set():
        try:
            conn, _ = srv.accept()
            conn.setblocking(False)
            with lock:
                clients.append(conn)
        except socket.timeout:
            continue
        except OSError:
            break

def prune_clients():
    with lock:
        alive = []
        for c in clients:
            try:
                r, _, _ = select.select([c], [], [], 0)
                if r:
                    data = c.recv(1, socket.MSG_PEEK)
                    if not data:
                        c.close()
                        continue
                alive.append(c)
            except OSError:
                try:
                    c.close()
                except OSError:
                    pass
        clients[:] = alive
        return len(clients)

def close_outgoing():
    with lock:
        for s in outgoing:
            try:
                s.close()
            except OSError:
                pass
        outgoing.clear()

proxy_srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
proxy_srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
proxy_srv.bind(("127.0.0.1", 0))
proxy_srv.listen(16)
proxy_port = proxy_srv.getsockname()[1]

ctrl_srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
ctrl_srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
ctrl_srv.bind(("127.0.0.1", 0))
ctrl_srv.listen(8)
ctrl_srv.settimeout(0.2)
ctrl_port = ctrl_srv.getsockname()[1]

t = threading.Thread(target=accept_proxy, args=(proxy_srv,), daemon=True)
t.start()

print(f"READY {proxy_port} {ctrl_port}", flush=True)

try:
    while not stop.is_set():
        try:
            conn, _ = ctrl_srv.accept()
        except socket.timeout:
            continue
        except OSError:
            break
        with conn:
            f = conn.makefile("rwb")
            line = f.readline().decode("utf-8", errors="ignore").strip()
            if line == "CLIENTS":
                n = prune_clients()
                f.write(f"{n}\n".encode("utf-8"))
                f.flush()
            elif line.startswith("CONNECT "):
                parts = line.split()
                if len(parts) != 3:
                    f.write(b"ERR bad_args\n")
                else:
                    try:
                        host, port = parts[1], int(parts[2])
                        out = socket.create_connection((host, port), timeout=5)
                        with lock:
                            outgoing.append(out)
                        f.write(b"OK\n")
                    except Exception as e:
                        f.write(f"ERR {e}\n".encode("utf-8"))
                f.flush()
            elif line == "CLOSE":
                close_outgoing()
                f.write(b"OK\n")
                f.flush()
            elif line == "SHUTDOWN":
                stop.set()
                f.write(b"OK\n")
                f.flush()
            else:
                f.write(b"ERR unknown\n")
                f.flush()
finally:
    stop.set()
    close_outgoing()
    with lock:
        for c in clients:
            try:
                c.close()
            except OSError:
                pass
        clients.clear()
    proxy_srv.close()
    ctrl_srv.close()
"#;

#[derive(Default)]
struct NoopInjector;

impl Injector for NoopInjector {
    fn name(&self) -> &'static str {
        "m4-noop"
    }

    fn locate_and_inject(&self, _pid: u32, _text: &str) -> Result<(), String> {
        Err("m4 native acceptance forbids terminal injection".into())
    }

    fn locate_and_send_key_inner(&self, _pid: u32, _key: &str) -> Result<(), String> {
        Err("m4 native acceptance forbids terminal key injection".into())
    }
}

struct CleanupGuard {
    root: PathBuf,
    tmux_labels: Vec<String>,
    pids: Vec<u32>,
    observed_pids: Vec<u32>,
    children: Vec<Child>,
}

impl CleanupGuard {
    fn track_pid(&mut self, pid: u32) {
        if !self.pids.contains(&pid) {
            self.pids.push(pid);
        }
    }

    fn track_observed(&mut self, pid: u32) {
        if !self.observed_pids.contains(&pid) {
            self.observed_pids.push(pid);
        }
    }

    fn track_child(&mut self, child: Child) {
        self.track_pid(child.id());
        self.children.push(child);
    }
}

impl Drop for CleanupGuard {
    fn drop(&mut self) {
        for label in &self.tmux_labels {
            let _ = Command::new("tmux")
                .args(["-L", label, "kill-server"])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
        for &pid in self.pids.iter().rev() {
            let _ = Command::new("kill")
                .args(["-TERM", &pid.to_string()])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if self.pids.iter().all(|&p| process_creation(p).is_none()) {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        for &pid in &self.pids {
            if process_creation(pid).is_some() {
                let _ = Command::new("kill")
                    .args(["-KILL", &pid.to_string()])
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
            }
        }
        for child in &mut self.children {
            let _ = child.kill();
            let _ = child.wait();
        }
        for &pid in &self.observed_pids {
            opencode_observation::remove_observation_for_pid_for_tests(pid);
        }
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

struct ObsAbort(tokio::task::AbortHandle);

impl Drop for ObsAbort {
    fn drop(&mut self) {
        self.0.abort();
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn resolve_opencode_bin() -> PathBuf {
    if let Ok(path) = std::env::var("OPENCODE_BIN") {
        let trimmed = path.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        let candidate = PathBuf::from(home).join(".opencode/bin/opencode");
        if candidate.exists() {
            return candidate;
        }
    }
    PathBuf::from("opencode")
}

fn env_base(root: &Path, bridge_config: Option<&Path>) -> Vec<(String, String)> {
    let opencode_dir = resolve_opencode_bin()
        .parent()
        .map(|p| p.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty());
    let path_val = match opencode_dir {
        Some(dir) => format!("/usr/bin:/bin:/usr/sbin:/sbin:/opt/homebrew/bin:{dir}"),
        None => "/usr/bin:/bin:/usr/sbin:/sbin:/opt/homebrew/bin".into(),
    };
    let mut envs = vec![
        (
            "HOME".into(),
            root.join("home").to_string_lossy().into_owned(),
        ),
        ("PATH".into(), path_val),
        ("TERM".into(), "xterm-256color".into()),
        ("LANG".into(), "C.UTF-8".into()),
        (
            "XDG_DATA_HOME".into(),
            root.join("data").to_string_lossy().into_owned(),
        ),
        (
            "XDG_CONFIG_HOME".into(),
            root.join("config").to_string_lossy().into_owned(),
        ),
        (
            "XDG_STATE_HOME".into(),
            root.join("state").to_string_lossy().into_owned(),
        ),
        (
            "XDG_CACHE_HOME".into(),
            root.join("cache").to_string_lossy().into_owned(),
        ),
        (
            "TMPDIR".into(),
            root.join("tmp").to_string_lossy().into_owned(),
        ),
        ("NO_PROXY".into(), "127.0.0.1,localhost".into()),
        ("no_proxy".into(), "127.0.0.1,localhost".into()),
        ("OPENCODE_DISABLE_AUTOUPDATE".into(), "1".into()),
    ];
    if let Some(cfg) = bridge_config {
        envs.push((
            "TUVIS_OPENCODE_BRIDGE_CONFIG".into(),
            cfg.to_string_lossy().into_owned(),
        ));
    }
    envs
}

fn run_env_i(
    bin: &Path,
    cwd: &Path,
    envs: &[(String, String)],
    args: &[&str],
) -> std::process::Output {
    let mut cmd = Command::new("/usr/bin/env");
    cmd.arg("-i");
    for (k, v) in envs {
        cmd.arg(format!("{k}={v}"));
    }
    cmd.arg(bin)
        .args(args)
        .current_dir(cwd)
        .output()
        .expect("exec env -i opencode")
}

fn process_start_ms_sysinfo(pid: u32) -> Option<i64> {
    let spid = sysinfo::Pid::from_u32(pid);
    let mut sys = sysinfo::System::new();
    sys.refresh_processes(sysinfo::ProcessesToUpdate::Some(&[spid]), true);
    let secs = i64::try_from(sys.process(spid)?.start_time()).ok()?;
    (secs > 0).then(|| secs * 1000)
}

fn endpoint_socket_addr(endpoint: &reqwest::Url) -> SocketAddr {
    let host = endpoint.host_str().expect("endpoint host");
    let ip: std::net::IpAddr = host.trim_matches(['[', ']']).parse().expect("endpoint ip");
    let port = endpoint.port_or_known_default().expect("endpoint port");
    SocketAddr::new(ip, port)
}

fn make_session(id: &str, dir: &Path, pid: u32) -> Session {
    Session {
        turn_termination: crate::session::TurnTermination::Unknown,
        dsh_instance_id: None,
        dsh_subagent: None,
        id: id.to_owned(),
        agent_type: AgentType::OpenCode,
        project_name: "m4".to_owned(),
        project_path: dir.to_string_lossy().into_owned(),
        title: None,
        git_branch: None,
        github_url: None,
        status: SessionStatus::Waiting,
        last_message: None,
        last_message_role: None,
        last_message_subagent_report: false,
        flap_from_subagent_activity: false,
        last_activity_at: String::new(),
        pid,
        cpu_usage: 0.0,
        active_subagent_count: 0,
        form: ProcessForm::Cli,
        jump_supported: false,
        unread: false,
        unread_turned_green_at_ms: None,
    }
}

async fn body_str(resp: axum::response::Response) -> String {
    let bytes = axum::body::to_bytes(resp.into_body(), 16 * 1024 * 1024)
        .await
        .expect("read response body");
    String::from_utf8(bytes.to_vec()).expect("utf8 body")
}

async fn get_json(app: &axum::Router, uri: &str) -> (StatusCode, Value) {
    let req = Request::builder()
        .method("GET")
        .uri(uri)
        .header("cookie", COOKIE)
        .body(Body::empty())
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let text = body_str(resp).await;
    let val = serde_json::from_str(&text).unwrap_or_else(|_| json!({ "_raw": text }));
    (status, val)
}

async fn get_json_with_binding(app: &axum::Router, uri: &str, token: &str) -> (StatusCode, Value) {
    let req = Request::builder()
        .method("GET")
        .uri(uri)
        .header("cookie", COOKIE)
        .header("x-opencode-expected-binding", token)
        .body(Body::empty())
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let text = body_str(resp).await;
    let val = serde_json::from_str(&text).unwrap_or_else(|_| json!({ "_raw": text }));
    (status, val)
}

fn send_payload(
    action_id: &str,
    session_id: &str,
    binding_token: &str,
    text: &str,
    delivery: &str,
    attachment_paths: Vec<String>,
) -> Value {
    json!({
        "actionId": action_id,
        "sessionId": session_id,
        "bindingToken": binding_token,
        "operation": {
            "kind": "send",
            "text": text,
            "delivery": delivery,
            "attachmentPaths": attachment_paths,
            "clientMessageId": client_message_id_of(action_id),
        }
    })
}

async fn post_action(
    app: &axum::Router,
    window_identity: Option<&str>,
    body: Value,
    cap_rev: Option<&str>,
    obj_rev: Option<&str>,
    row_rev: Option<&str>,
) -> (StatusCode, Value) {
    let uri = match window_identity {
        Some(wid) => format!("/m/api/v1/opencode/actions?windowIdentity={wid}"),
        None => "/m/api/v1/opencode/actions".to_owned(),
    };
    let mut b = Request::builder()
        .method("POST")
        .uri(uri)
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
    let resp = app
        .clone()
        .oneshot(b.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let text = body_str(resp).await;
    let val = serde_json::from_str(&text).unwrap_or_else(|_| json!({ "_raw": text }));
    (status, val)
}

async fn upload_native_attachment(
    app: &axum::Router,
    session_id: &str,
    window_identity: Option<&str>,
    name: &str,
    bytes: &[u8],
    binding_token: &str,
    cap_rev: &str,
) -> (StatusCode, Value) {
    let mut uri = format!(
        "/m/api/v1/session-attachment?expected_host_id={HOST_ID}&agent_type=opencode&session_id={session_id}&name={name}&interaction_route=opencode_native"
    );
    if let Some(wid) = window_identity {
        uri.push_str(&format!("&windowIdentity={wid}"));
    }
    let req = Request::builder()
        .method("POST")
        .uri(uri)
        .header("cookie", COOKIE)
        .header("x-opencode-expected-binding", binding_token)
        .header("x-opencode-capability-revision", cap_rev)
        .body(Body::from(bytes.to_vec()))
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let text = body_str(resp).await;
    let val = serde_json::from_str(&text).unwrap_or_else(|_| json!({ "_raw": text }));
    (status, val)
}

fn assert_stages_shape(body: &Value) -> &Vec<Value> {
    let stages = body["connectivityStages"]
        .as_array()
        .unwrap_or_else(|| panic!("connectivityStages missing: {body}"));
    assert_eq!(stages.len(), 8, "must contain exactly S1..S8: {stages:?}");
    let ids: Vec<&str> = stages
        .iter()
        .map(|s| s["id"].as_str().unwrap_or(""))
        .collect();
    assert_eq!(ids, vec!["S1", "S2", "S3", "S4", "S5", "S6", "S7", "S8"]);
    stages
}

fn stage_state(body: &Value, id: &str) -> (String, Option<String>) {
    let stages = assert_stages_shape(body);
    let stage = stages
        .iter()
        .find(|s| s["id"].as_str() == Some(id))
        .unwrap_or_else(|| panic!("stage {id} missing"));
    (
        stage["status"].as_str().unwrap_or("").to_owned(),
        stage["reasonCode"].as_str().map(str::to_owned),
    )
}

fn assert_all_writes_disallowed(view: &Value, context: &str, expect_empty_token: bool) {
    if expect_empty_token {
        assert_eq!(
            view["bindingToken"].as_str().unwrap_or("non-empty"),
            "",
            "{context}: C3 fallback readonly view must clear bindingToken"
        );
    }
    assert_eq!(
        view["bindingRequired"], true,
        "{context}: readonly view must keep bindingRequired=true"
    );
    for op in [
        "send",
        "stop_session",
        "answer",
        "permission_once",
        "permission_reject",
        "permission_always",
        "retract",
        "set_agent",
        "promote_inbox",
    ] {
        if let Some(cap) = view["capabilities"].get(op) {
            assert_eq!(
                cap["allowed"], false,
                "{context}: write capability {op} must be false: {view}"
            );
        }
    }
}

fn summarize_messages(body: &Value) -> (usize, usize, Vec<String>) {
    let Some(items) = body.get("data").and_then(Value::as_array) else {
        return (0, 0, Vec::new());
    };
    let mut users = 0usize;
    let mut summary = Vec::with_capacity(items.len());
    for item in items {
        let id = item.get("id").and_then(Value::as_str).unwrap_or("?");
        let kind = item
            .get("type")
            .or_else(|| item.get("role"))
            .and_then(Value::as_str)
            .unwrap_or("?");
        if kind == "user" {
            users += 1;
        }
        summary.push(format!("{id}:{kind}"));
    }
    (items.len(), users, summary)
}

fn message_text_matches(body: &Value, client_message_id: &str, expected_text: &str) -> bool {
    let Some(items) = body.get("data").and_then(Value::as_array) else {
        return false;
    };
    items.iter().any(|item| {
        if item.get("id").and_then(Value::as_str) != Some(client_message_id) {
            return false;
        }
        if item.get("text").and_then(Value::as_str) == Some(expected_text) {
            return true;
        }
        if let Some(parts) = item
            .get("content")
            .or_else(|| item.get("parts"))
            .and_then(Value::as_array)
        {
            let joined: String = parts
                .iter()
                .filter(|p| p.get("type").and_then(Value::as_str) == Some("text"))
                .filter_map(|p| p.get("text").and_then(Value::as_str))
                .collect();
            return joined == expected_text;
        }
        false
    })
}

async fn fetch_messages(
    http: &reqwest::Client,
    endpoint: &reqwest::Url,
    password: &str,
    session_id: &str,
) -> (usize, usize, Vec<String>, Value) {
    let resp = http
        .get(format!(
            "{}/api/session/{session_id}/message",
            endpoint.as_str().trim_end_matches('/')
        ))
        .basic_auth(BASIC_USER, Some(password))
        .send()
        .await
        .expect("GET /message");
    assert!(
        resp.status().is_success(),
        "GET /message status={}",
        resp.status()
    );
    let body: Value = resp.json().await.expect("parse /message");
    let (len, users, summary) = summarize_messages(&body);
    (len, users, summary, body)
}

async fn wait_for_idle_settle(
    http: &reqwest::Client,
    endpoint: &reqwest::Url,
    password: &str,
    session_id: &str,
    expected_users: usize,
) -> (usize, usize, Vec<String>) {
    let start = Instant::now();
    let mut last = Vec::new();
    let mut stable_since = Instant::now();
    loop {
        let (len, users, summary, _) = fetch_messages(http, endpoint, password, session_id).await;
        if summary != last {
            last = summary.clone();
            stable_since = Instant::now();
        }
        let saw_idle = summary.last().is_some_and(|e| e.ends_with(":idle"))
            && summary.iter().filter(|e| e.ends_with(":idle")).count() >= expected_users;
        if users >= expected_users
            && ((saw_idle && stable_since.elapsed() >= Duration::from_millis(800))
                || start.elapsed() >= Duration::from_secs(12))
        {
            return (len, users, summary);
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
}

async fn wait_for_service_idle_timestamps(
    http: &reqwest::Client,
    endpoint: &reqwest::Url,
    password: &str,
    session_id: &str,
) {
    let idle_wait = Instant::now();
    while idle_wait.elapsed() < Duration::from_secs(15) {
        if let Ok(resp) = http
            .get(format!(
                "{}/api/session/{session_id}",
                endpoint.as_str().trim_end_matches('/')
            ))
            .basic_auth(BASIC_USER, Some(password))
            .send()
            .await
        {
            if let Ok(body) = resp.json::<Value>().await {
                let busy = body["data"]["time"]["busy"].as_i64();
                let idle = body["data"]["time"]["idle"].as_i64();
                if matches!((busy, idle), (Some(b), Some(i)) if i >= b) {
                    break;
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

async fn wait_for_view_idle(
    app: &axum::Router,
    http: &reqwest::Client,
    endpoint: &reqwest::Url,
    password: &str,
    session_id: &str,
    window_identity: &str,
) {
    wait_for_service_idle_timestamps(http, endpoint, password, session_id).await;
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(15) {
        let (st, v) = get_json(
            app,
            &format!(
                "/m/api/v1/opencode/view?session_id={session_id}&windowIdentity={window_identity}"
            ),
        )
        .await;
        if st == StatusCode::OK {
            let rs = v["runtimeState"].as_str().unwrap_or("");
            if rs != "running" && v["objectRevision"].is_null() {
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

fn spawn_bare_opencode_tmux(
    label: &str,
    session_name: &str,
    project: &Path,
    envs: &[(String, String)],
    opencode_bin: &Path,
    extra_args: &[&str],
) {
    let mut launch = format!("cd '{}' && exec /usr/bin/env -i", project.display());
    for (k, v) in envs {
        launch.push(' ');
        launch.push_str(&format!("{k}='{v}'"));
    }
    launch.push_str(&format!(" '{}'", opencode_bin.display()));
    for arg in extra_args {
        launch.push(' ');
        launch.push_str(&format!("'{arg}'"));
    }
    let st = Command::new("tmux")
        .args([
            "-L",
            label,
            "new-session",
            "-d",
            "-x",
            "120",
            "-y",
            "40",
            "-s",
            session_name,
            &launch,
        ])
        .status()
        .expect("spawn tmux bare opencode");
    assert!(st.success(), "tmux new-session failed for {session_name}");
}

async fn wait_for_new_tui_pid(
    tui_reg_dir: &Path,
    exclude: &[u32],
    guard: &mut CleanupGuard,
) -> u32 {
    let wait = Instant::now();
    while wait.elapsed() < Duration::from_secs(25) {
        if let Ok(entries) = std::fs::read_dir(tui_reg_dir) {
            for entry in entries.flatten() {
                if entry.path().extension().and_then(|e| e.to_str()) == Some("json") {
                    if let Ok(bytes) = std::fs::read(entry.path()) {
                        if let Some(reg) = opencode_observation::parse_registration(&bytes) {
                            if !exclude.contains(&reg.pid) && process_creation(reg.pid).is_some() {
                                guard.track_pid(reg.pid);
                                guard.track_observed(reg.pid);
                                return reg.pid;
                            }
                        }
                    }
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    panic!("timeout waiting for new TUI registration");
}

async fn wait_for_opened_session(
    label: &str,
    tmux_session: &str,
    home: &Path,
    tui_pid: u32,
    tui_creation: u64,
    session_id: &str,
    already_passed_session_flag: bool,
) -> bool {
    if !already_passed_session_flag {
        let _ = Command::new("tmux")
            .args([
                "-L",
                label,
                "send-keys",
                "-t",
                tmux_session,
                "/sessions",
                "Enter",
            ])
            .status();
        tokio::time::sleep(Duration::from_millis(800)).await;
        let _ = Command::new("tmux")
            .args(["-L", label, "send-keys", "-t", tmux_session, "Enter"])
            .status();
    }
    let start = Instant::now();
    let mut retried = false;
    while start.elapsed() < Duration::from_secs(25) {
        opencode_observation::collect_once_in_for_tests(home).await;
        if let Some(obs) = opencode_observation::observation_for_pid_for_tests(tui_pid) {
            if matches!(
                obs.route,
                ResolvedObservation::Opened { session_id: ref sid, .. } if sid == session_id
            ) {
                assert_eq!(obs.process_creation, Some(tui_creation));
                return true;
            }
        }
        if !already_passed_session_flag && !retried && start.elapsed() > Duration::from_secs(4) {
            retried = true;
            let _ = Command::new("tmux")
                .args(["-L", label, "send-keys", "-t", tmux_session, "C-x", "l"])
                .status();
            tokio::time::sleep(Duration::from_millis(600)).await;
            let _ = Command::new("tmux")
                .args(["-L", label, "send-keys", "-t", tmux_session, "Enter"])
                .status();
        }
        tokio::time::sleep(Duration::from_millis(400)).await;
    }
    false
}

async fn session_cards_for(app: &axum::Router, session_id: &str) -> Vec<Value> {
    let (st, body) = get_json(app, "/m/api/v1/sessions").await;
    assert_eq!(st, StatusCode::OK, "GET /m/api/v1/sessions failed: {body}");
    body["sessions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|s| s["id"].as_str() == Some(session_id))
        .cloned()
        .collect()
}

fn proxy_ctrl(ctrl_port: u16, cmd: &str) -> String {
    let mut stream =
        std::net::TcpStream::connect(("127.0.0.1", ctrl_port)).expect("connect proxy ctrl");
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .expect("set ctrl read timeout");
    stream
        .write_all(format!("{cmd}\n").as_bytes())
        .expect("write ctrl cmd");
    stream.flush().expect("flush ctrl cmd");
    let mut reader = StdBufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line).expect("read ctrl reply");
    line.trim().to_owned()
}

fn verify_c7_retry_read_on_isolated_store() {
    let conn = Connection::open_in_memory().expect("open c7 memory sqlite");
    crate::database::schema::init(&conn).expect("c7 schema init");
    crate::database::migration::migrate(&conn).expect("c7 migrate");
    let store = DeviceStore::Owned(Arc::new(StdMutex::new(conn)));

    // 1) 全新库：无已发布密钥，显式只读重试必须报错且绝不写入临时密钥行。
    assert_eq!(
        binding_key_macos::has_published_macos_binding_key(&store),
        Ok(false)
    );
    let err_pristine = binding_key_macos::retry_read_macos_binding_key(&store)
        .expect_err("pristine store must not synthesize key on retry");
    let table_exists: bool = store
        .with(|c| {
            c.query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='opencode_install_key_registry')",
                [],
                |r| r.get(0),
            )
        })
        .unwrap();
    if table_exists {
        let count: i64 = store
            .with(|c| {
                c.query_row(
                    "SELECT COUNT(*) FROM opencode_install_key_registry",
                    [],
                    |r| r.get(0),
                )
            })
            .unwrap();
        assert_eq!(count, 0, "C7 retry must not write registry row");
    }

    // 2) 已发布但钥匙串缺失：fail-closed 返回 Err，绝不静默生成替代密钥。
    store
        .with(|c| {
            c.execute_batch(
                "CREATE TABLE IF NOT EXISTS opencode_install_key_registry (
                    singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
                    vault_namespace TEXT NOT NULL,
                    key_id TEXT,
                    created_at_ms INTEGER NOT NULL
                );
                INSERT OR REPLACE INTO opencode_install_key_registry
                    (singleton, vault_namespace, key_id, created_at_ms)
                VALUES (1, 'macos-debug-isolated', 'missing-key-id-r2-wp6', 1000);",
            )
        })
        .unwrap();
    let err_missing = binding_key_macos::retry_read_macos_binding_key(&store)
        .expect_err("published missing key must fail closed");
    println!("M4_C7_RETRY_KEY_OK pristine_err={err_pristine} missing_err={err_missing}");
}

/// 隔离真机裸命令 `opencode v2.6.6` R2-WP6 N4 全操作验收（A0–A10，零测试准入注入、零假绿）。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "live isolated opencode v2.6.6 R2-WP6 N4 acceptance (A0-A10)"]
async fn live_isolated_bare_opencode_m4_n4_acceptance() {
    let opencode_bin = resolve_opencode_bin();
    assert!(
        opencode_bin.is_file(),
        "N4 requires a local opencode executable"
    );

    let rand_id: u64 = rand::random();
    let label = format!("oc_m4_n4_{rand_id:08x}");
    let root = PathBuf::from(format!("/tmp/{label}"));
    for sub in [
        "home",
        "data",
        "config/opencode",
        "state",
        "cache",
        "tmp",
        "project",
        "bridge",
    ] {
        std::fs::create_dir_all(root.join(sub)).expect("mkdir isolated sub");
    }
    let _ = std::fs::set_permissions(root.join("tmp"), std::fs::Permissions::from_mode(0o700));
    let root_real = root.canonicalize().expect("root realpath");
    let project = root_real.join("project");

    let mut guard = CleanupGuard {
        root: root_real.clone(),
        tmux_labels: vec![label.clone()],
        pids: Vec::new(),
        observed_pids: Vec::new(),
        children: Vec::new(),
    };

    // 1. 隔离 opencode.json + 真实 BridgeInstall v2 + 真实只读路由观察器 + A10 惰性测试插件。
    let config_path = root_real.join("config/opencode/opencode.json");
    std::fs::write(
        &config_path,
        serde_json::to_vec_pretty(&json!({
            "autoupdate": false,
            "share": "disabled",
            "model": "none/disabled-model"
        }))
        .unwrap(),
    )
    .expect("write isolated opencode.json");
    let bridge_paths = BridgePaths::in_dir(root_real.join("bridge"));
    let installer = BridgeInstall::new(bridge_paths.clone(), config_path.clone());
    let install_status = installer.install().expect("BridgeInstall v2");
    assert!(
        install_status.is_current(),
        "bridge plugin not current: {install_status:?}"
    );

    let observer_dir = root_real.join("config/opencode/plugins/tuvis-route-observer");
    std::fs::create_dir_all(&observer_dir).expect("mkdir observer");
    std::fs::write(observer_dir.join("tui.mjs"), TUI_OBSERVER_SRC).expect("write observer");

    let proxy_plugin_dir = root_real.join("config/opencode/plugins/tuvis-proxy-socket-test");
    std::fs::create_dir_all(&proxy_plugin_dir).expect("mkdir proxy test plugin");
    std::fs::write(proxy_plugin_dir.join("tui.mjs"), PROXY_SOCKET_TEST_PLUGIN)
        .expect("write proxy test plugin");

    // 2. env -i + `opencode debug paths` 全路径 realpath 核验。
    let envs = env_base(&root_real, Some(&bridge_paths.config));
    let debug_out = run_env_i(&opencode_bin, &project, &envs, &["debug", "paths"]);
    assert!(debug_out.status.success(), "debug paths failed");
    let debug_text = String::from_utf8_lossy(&debug_out.stdout);
    let mut checked_paths = 0usize;
    for line in debug_text.lines() {
        let raw_path = line
            .trim()
            .split_once(char::is_whitespace)
            .map(|(_, rest)| rest.trim())
            .unwrap_or(line.trim());
        if raw_path.starts_with('/') {
            let resolved = Path::new(raw_path)
                .canonicalize()
                .unwrap_or_else(|_| PathBuf::from(raw_path));
            assert!(
                resolved.starts_with(&root_real),
                "隔离路径越界: {resolved:?}"
            );
            checked_paths += 1;
        }
    }
    assert!(checked_paths >= 3, "debug paths rows too few: {debug_text}");
    println!("M4_ISOLATION_OK checked_paths={checked_paths}");

    // 3. 分配空闲回环端口并预置隔离 service hostname/port。
    let port = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").expect("bind free port");
        l.local_addr().unwrap().port()
    };
    assert!(run_env_i(
        &opencode_bin,
        &project,
        &envs,
        &["service", "set", "hostname", "127.0.0.1"]
    )
    .status
    .success());
    assert!(run_env_i(
        &opencode_bin,
        &project,
        &envs,
        &["service", "set", "port", &port.to_string()]
    )
    .status
    .success());

    // 4. 构建真实 SQLite（schema + migration + 设备 + 开关）+ 真实 NativeHub + 真实 Axum router。
    let conn = Connection::open_in_memory().expect("open memory sqlite");
    crate::database::schema::init(&conn).expect("schema init");
    crate::database::migration::migrate(&conn).expect("migrate");
    let shared_conn = Arc::new(StdMutex::new(conn));
    let store = DeviceStore::Owned(shared_conn.clone());
    store.with(|c| {
        persist_device(
            c,
            &NewDevice {
                id: DEV_ID.into(),
                name: "m4-device".into(),
                ua: "ua-m4".into(),
                origin_ip: "127.0.0.1#m4".into(),
                via: "lan".into(),
                paired_at: chrono::Utc::now().timestamp_millis(),
            },
        )
        .expect("seed device");
        c.execute(
            "INSERT OR REPLACE INTO settings (key, value) VALUES ('remote.opencode_native_enabled', 'true')",
            [],
        )
        .expect("enable native");
        c.execute(
            "INSERT OR REPLACE INTO settings (key, value) VALUES ('remote.opencode_interaction_policy', 'legacy_compatible')",
            [],
        )
        .expect("set policy");
    });

    // C7：独立内存库核验只读重试钥匙串行为（绝不扰动主隔离库）。
    verify_c7_retry_read_on_isolated_store();

    let input = DiscoveryInput {
        state_file: root_real.join("state/opencode/service.json"),
        home: root_real.join("home"),
    };
    let fact_fn: Arc<dyn Fn(u32) -> Option<i64> + Send + Sync> = Arc::new(process_start_ms_sysinfo);
    let mut built_hub = NativeHub::with_sources(
        store.clone(),
        input.clone(),
        Arc::clone(&fact_fn),
        Some(Arc::new(|_dir: &Path| false)),
        None,
    );
    let obs_store = opencode_observation::production_store();
    let gate_home = root_real.join("gate-home");
    std::fs::create_dir_all(&gate_home).expect("mkdir gate home");
    built_hub.arm_binding_gate_for_tests(
        Arc::new(move |sid| obs_store.find_opened_window(sid, None, false)),
        Arc::new(opencode_observation::production_process_fact),
        Arc::new(super::macos_process::process_executable_sha256),
        Arc::new(super::macos_process::process_executable_sha256),
        10_000,
        250,
        gate_home,
    );
    built_hub.set_binary_creation_for_tests(Arc::new(super::platform_target::process_creation));
    let hub = Arc::new(built_hub);
    hub.start_bridge_with(bridge_paths.clone(), input.clone(), Arc::clone(&fact_fn))
        .await
        .expect("start real Unix bridge v2");

    // 5. 启动裸 opencode（无预启服务、无 --server、无 --session）。
    spawn_bare_opencode_tmux(&label, "tui1", &project, &envs, &opencode_bin, &[]);

    let tui_reg_dir = opencode_observation::registration_dir_for(&input.home);
    let wait = Instant::now();
    let mut descriptor_opt = None;
    let mut tui1_pid_opt = None;
    while wait.elapsed() < Duration::from_secs(30) {
        if descriptor_opt.is_none() {
            if let Ok(d) = discover(
                &input,
                &|p| {
                    std::fs::read(p).map_err(|_| {
                        super::types::NativeError::new(
                            super::types::codes::OC_SERVICE_NOT_REGISTERED,
                            "missing",
                        )
                    })
                },
                &*fact_fn,
            ) {
                guard.track_pid(d.runtime.pid);
                descriptor_opt = Some(d);
            }
        }
        if tui1_pid_opt.is_none() {
            if let Ok(entries) = std::fs::read_dir(&tui_reg_dir) {
                for entry in entries.flatten() {
                    if entry.path().extension().and_then(|e| e.to_str()) == Some("json") {
                        if let Ok(bytes) = std::fs::read(entry.path()) {
                            if let Some(reg) = opencode_observation::parse_registration(&bytes) {
                                guard.track_pid(reg.pid);
                                guard.track_observed(reg.pid);
                                tui1_pid_opt = Some(reg.pid);
                                break;
                            }
                        }
                    }
                }
            }
        }
        if descriptor_opt.is_some() && tui1_pid_opt.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    let descriptor = descriptor_opt.expect("service.json ready");
    let tui1_pid = tui1_pid_opt.expect("tui1 registration ready");
    let tui1_creation = process_creation(tui1_pid).expect("tui1 microsecond creation");
    let srv1_pid = descriptor.runtime.pid;
    let srv1_creation = process_creation(srv1_pid).expect("srv1 microsecond creation");
    let srv1_addr = endpoint_socket_addr(&descriptor.endpoint);
    let srv1_peer = VerifiedPeer {
        address: srv1_addr,
        pid: srv1_pid,
        creation: srv1_creation,
    };

    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let created = http
        .post(format!(
            "{}/api/session",
            descriptor.endpoint.as_str().trim_end_matches('/')
        ))
        .basic_auth(BASIC_USER, Some(&descriptor.password))
        .json(&json!({
            "title": "m4-n4-synthetic",
            "location": { "directory": project },
        }))
        .send()
        .await
        .expect("create blank session");
    assert!(created.status().is_success());
    let created_json: Value = created.json().await.unwrap();
    let session_id = created_json["data"]["id"]
        .as_str()
        .or_else(|| created_json["id"].as_str())
        .expect("session_id")
        .to_owned();

    // 等待真实 Unix v2 桥完成握手。
    let bw = Instant::now();
    loop {
        let peer_ok = hub
            .bridge_runtime()
            .is_some_and(|rt| rt.peer_status(srv1_peer) == PeerBridgeStatus::ConfirmedV2);
        if let Some(st) = hub.bridge_status().await {
            if st.attested && peer_ok {
                assert!(!st.v1_upgrade_required, "must be bridge v2");
                println!(
                    "M4_A0_BRIDGE_V2_OK peers={} attested={} peer_status=ConfirmedV2",
                    st.live_peer_count, st.attested
                );
                break;
            }
        }
        assert!(bw.elapsed() < Duration::from_secs(20), "bridge v2 timeout");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }

    // 切入合成会话，并启动与生产同频（2s）的隔离观察器采集任务。
    let opened = wait_for_opened_session(
        &label,
        "tui1",
        &input.home,
        tui1_pid,
        tui1_creation,
        &session_id,
        false,
    )
    .await;
    assert!(opened, "tui1 failed to open synthetic session");
    let obs_home = input.home.clone();
    let obs_task = tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(2)).await;
            opencode_observation::collect_once_in_for_tests(&obs_home).await;
        }
    });
    let _obs_guard = ObsAbort(obs_task.abort_handle());

    let sessions_slot: Arc<StdMutex<Vec<Session>>> = Arc::new(StdMutex::new(vec![make_session(
        &session_id,
        &project,
        tui1_pid,
    )]));
    let ss1 = Arc::clone(&sessions_slot);
    let ss2 = Arc::clone(&sessions_slot);
    let board_hub = hub.clone();
    let version = std::sync::atomic::AtomicU64::new(1);
    let state = Arc::new(RemoteState {
        confirm_source: Box::new(|_, _, _| Err("unused".into())),
        board_snapshot_source: Some(Box::new(move || {
            board_hub.board_snapshot_for_tests(
                version.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            )
        })),
        dsh_control: crate::services::dsh_control::disabled_arc(),
        dsh_auto_adapt_source: Arc::new(|| true),
        dsh_console_mount: None,
        dsh_console_upstream_source: None,
        ui_config_source: Box::new(|| None),
        subagent_source: HashMap::new(),
        subagent_message_source: HashMap::new(),
        capability_table: crate::inject::capability::new_table(),
        session_source: Box::new(move || {
            let list = ss1.lock().unwrap().clone();
            let total = list.len();
            SessionsResponse {
                sessions: list,
                total_count: total,
                waiting_count: 0,
            }
        }),
        fresh_session_snapshot: Box::new(move |_| {
            let list = ss2.lock().unwrap().clone();
            let total = list.len();
            crate::adapter::scan_bus::FreshSnapshot {
                data: SessionsResponse {
                    sessions: list,
                    total_count: total,
                    waiting_count: 0,
                },
                window_creations: Default::default(),
                version: 1,
                epoch: 1,
                degraded: false,
                scanned_at: Instant::now(),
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
        pin_limiter: StdMutex::new(crate::remote::pin::PinRateLimiter::new()),
        global_pin_limiter: StdMutex::new(crate::remote::pin::PinRateLimiter::global()),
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
        codex_control: crate::remote::codex_ipc::CodexControlHub::disabled_arc(),
        desktop_language: Default::default(),
        opencode_native: Arc::clone(&hub),
    });
    let app = router(state.clone());

    // 与生产 `remote::mod::run_server_task` 同路径发布本代监听令牌与 outbox worker，
    // 使 `windows_bound_ready()` 如实反映就绪态（退出时自动停 worker 并撤令牌）。
    let listener_token = hub.reserve_http_bound_token();
    assert!(
        hub.publish_http_listener_once(listener_token),
        "publish macOS listener token"
    );
    struct MacosListenerGuard {
        hub: Arc<NativeHub>,
        token: u64,
    }
    impl Drop for MacosListenerGuard {
        fn drop(&mut self) {
            if self.token != 0 {
                self.hub.stop_outbox_for_listener(self.token);
                self.hub.revoke_http_bound_token(self.token);
            }
        }
    }
    let _listener_guard = MacosListenerGuard {
        hub: Arc::clone(&hub),
        token: listener_token,
    };
    hub.start_outbox_for_listener(Arc::new(Vec::new), listener_token);
    let ready_wait = Instant::now();
    while !hub.windows_bound_ready_for_tests() {
        assert!(
            ready_wait.elapsed() < Duration::from_secs(5),
            "outbox worker ready_token timeout"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // 通过真实 /m/api/v1/sessions 获取 W1 合成逐窗卡与 windowIdentity。
    let cards1 = session_cards_for(&app, &session_id).await;
    assert_eq!(cards1.len(), 1, "expected 1 card for W1: {cards1:?}");
    let w1_id = cards1[0]["windowIdentity"]
        .as_str()
        .expect("W1 windowIdentity")
        .to_owned();

    // ------------------------------------------------------------------------
    // A0：初始视图 + S1–S8 全阶段核验（S1–S7=ok, S8=idle）
    // ------------------------------------------------------------------------
    let (view_status, view) = get_json(
        &app,
        &format!("/m/api/v1/opencode/view?session_id={session_id}&windowIdentity={w1_id}"),
    )
    .await;
    assert_eq!(view_status, StatusCode::OK, "view failed: {view}");
    assert_eq!(view["attributionTrack"], "physical_v2", "view={view}");
    for sid in ["S1", "S2", "S3", "S4", "S5", "S6", "S7"] {
        let (st, reason) = stage_state(&view, sid);
        assert_eq!(
            st, "ok",
            "initial stage {sid} must be ok, got {st} ({reason:?}): {view}"
        );
    }
    assert_eq!(stage_state(&view, "S8"), ("idle".to_owned(), None));
    let w1_token = view["bindingToken"]
        .as_str()
        .expect("W1 bindingToken")
        .to_owned();
    let w1_cap_rev = view["capabilityRevision"]
        .as_str()
        .unwrap_or_else(|| panic!("capRev missing! view={view}"))
        .to_owned();
    assert_eq!(
        view["operationDecisions"]["send"]["allowed"], true,
        "send must be allowed; send_decision={} routeReason={:?} admissionEvidence={}",
        view["operationDecisions"]["send"], view["routeReasonCode"], view["admissionEvidence"]
    );
    assert_eq!(
        view["operationDecisions"]["promote_inbox"]["allowed"],
        false
    );
    assert_eq!(
        view["operationDecisions"]["promote_inbox"]["reasonCode"],
        "OC_GATE_SEMANTICS_UNPROVEN"
    );
    println!(
        "M4_A0_VIEW_OK track={} bridge={} ownership={} s1_s7=ok s8=idle send_allowed=true promote_allowed=false",
        view["attributionTrack"],
        view["admissionEvidence"]["bridge"],
        view["admissionEvidence"]["ownership"]
    );

    // ------------------------------------------------------------------------
    // A1：空闲纯文本 Send + 同 actionId 重放幂等 + S8=ok(confirmed)
    // ------------------------------------------------------------------------
    let (b_len, b_users, _, _) = fetch_messages(
        &http,
        &descriptor.endpoint,
        &descriptor.password,
        &session_id,
    )
    .await;
    assert_eq!(b_len, 0);
    assert_eq!(b_users, 0);

    let act_send = format!("act_m4_send_{rand_id:08x}");
    let mid_send = client_message_id_of(&act_send);
    let send_body = send_payload(
        &act_send,
        &session_id,
        &w1_token,
        "M4_N4_PLAIN_TEXT_CHECK",
        "queue",
        vec![],
    );
    let (s_send, r_send) = tokio::time::timeout(
        Duration::from_secs(25),
        post_action(
            &app,
            Some(&w1_id),
            send_body.clone(),
            Some(&w1_cap_rev),
            None,
            None,
        ),
    )
    .await
    .expect("A1 post_action timed out after 25s");
    assert_eq!(s_send, StatusCode::OK, "plain send failed: {r_send}");
    assert_eq!(r_send["state"], "confirmed", "{r_send}");
    assert_eq!(r_send["nativeId"], mid_send, "{r_send}");
    let (_, u1, _, body1) = fetch_messages(
        &http,
        &descriptor.endpoint,
        &descriptor.password,
        &session_id,
    )
    .await;
    assert_eq!(u1, 1);
    assert!(message_text_matches(
        &body1,
        &mid_send,
        "M4_N4_PLAIN_TEXT_CHECK"
    ));
    let (_, view_after_send) = get_json(
        &app,
        &format!("/m/api/v1/opencode/view?session_id={session_id}&windowIdentity={w1_id}"),
    )
    .await;
    assert_eq!(
        stage_state(&view_after_send, "S8"),
        ("ok".to_owned(), Some("confirmed".to_owned())),
        "S8 must become ok(confirmed) after real send: {view_after_send}"
    );
    // 首次发送建立 route_version=1 后刷新当前窗口 capabilityRevision。
    let w1_cap_rev = view_after_send["capabilityRevision"]
        .as_str()
        .unwrap_or(&w1_cap_rev)
        .to_owned();
    let (pre_rep_len, pre_rep_u, _) = wait_for_idle_settle(
        &http,
        &descriptor.endpoint,
        &descriptor.password,
        &session_id,
        1,
    )
    .await;
    let (s_rep, r_rep) =
        post_action(&app, Some(&w1_id), send_body, Some(&w1_cap_rev), None, None).await;
    assert_eq!(s_rep, StatusCode::OK, "replay failed: {r_rep}");
    assert_eq!(r_rep["state"], "confirmed");
    let (post_rep_len, post_rep_u, _, _) = fetch_messages(
        &http,
        &descriptor.endpoint,
        &descriptor.password,
        &session_id,
    )
    .await;
    assert_eq!(post_rep_u, pre_rep_u);
    assert_eq!(post_rep_len, pre_rep_len);
    println!(
        "M4_A1_SEND_OK users=0->1 len={pre_rep_len}->{post_rep_len} replay=confirmed s8=ok(confirmed)"
    );

    // ------------------------------------------------------------------------
    // A2：data: URI 附件上传 (0o400 + opencode_upload_objects) + 带附件发送
    // ------------------------------------------------------------------------
    let txt_bytes = b"M4_N4_UTF8_ATTACHMENT_\xe4\xb8\xad\xe6\x96\x87\n";
    let png_sha = sha256_hex(TINY_PNG);
    let txt_sha = sha256_hex(txt_bytes);
    let (up_png_st, up_png) = upload_native_attachment(
        &app,
        &session_id,
        Some(&w1_id),
        "pixel.png",
        TINY_PNG,
        &w1_token,
        &w1_cap_rev,
    )
    .await;
    assert_eq!(up_png_st, StatusCode::OK, "png upload failed: {up_png}");
    let (up_txt_st, up_txt) = upload_native_attachment(
        &app,
        &session_id,
        Some(&w1_id),
        "note.txt",
        txt_bytes,
        &w1_token,
        &w1_cap_rev,
    )
    .await;
    assert_eq!(up_txt_st, StatusCode::OK, "txt upload failed: {up_txt}");
    let png_oid = up_png["objectId"]
        .as_str()
        .unwrap_or_else(|| panic!("png objectId missing: {up_png}"))
        .to_owned();
    let txt_oid = up_txt["objectId"]
        .as_str()
        .unwrap_or_else(|| panic!("txt objectId missing: {up_txt}"))
        .to_owned();
    for (label_f, oid, expected_sha) in [("png", &png_oid, &png_sha), ("txt", &txt_oid, &txt_sha)] {
        let rec = store
            .with(|c| opencode_upload_objects::get_object_readonly(c, oid))
            .expect("query upload obj")
            .expect("upload object must exist");
        assert_eq!(rec.sha256, *expected_sha, "{label_f} upload sha mismatch");
        let canon = Path::new(&rec.copy_path)
            .canonicalize()
            .expect("canon attachment");
        let mode = std::fs::metadata(&canon).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o400, "{label_f} must be 0o400, got {mode:o}");
    }

    let act_att = format!("act_m4_att_{rand_id:08x}");
    let mid_att = client_message_id_of(&act_att);
    let (s_att, r_att) = post_action(
        &app,
        Some(&w1_id),
        send_payload(
            &act_att,
            &session_id,
            &w1_token,
            "M4_N4_WITH_ATTACHMENTS",
            "queue",
            vec![png_oid, txt_oid],
        ),
        Some(&w1_cap_rev),
        None,
        None,
    )
    .await;
    assert_eq!(s_att, StatusCode::OK, "attachment send failed: {r_att}");
    assert_eq!(r_att["state"], "confirmed", "{r_att}");
    let (_, u_att, _, body_att) = fetch_messages(
        &http,
        &descriptor.endpoint,
        &descriptor.password,
        &session_id,
    )
    .await;
    assert_eq!(u_att, 2);
    let att_msg = body_att["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m.get("id").and_then(Value::as_str) == Some(mid_att.as_str()))
        .expect("attachment msg in readback");
    let att_files = att_msg.get("files").and_then(Value::as_array);
    let mut inline_verified = 0usize;
    if let Some(files) = att_files {
        for f in files {
            let src_type = f["source"]["type"].as_str().unwrap_or("");
            let b64 = f["data"].as_str().unwrap_or("");
            let decoded = base64::engine::general_purpose::STANDARD
                .decode(b64)
                .expect("decode readback file");
            let d_sha = sha256_hex(&decoded);
            if src_type == "inline" && (d_sha == png_sha || d_sha == txt_sha) {
                inline_verified += 1;
            }
        }
    }
    assert_eq!(
        inline_verified, 2,
        "must verify both inline PNG and UTF-8 SHA-256"
    );
    println!(
        "M4_A2_ATTACHMENT_OK users=1->2 files_len={} inline_sha_verified={inline_verified}",
        att_files.map(|a| a.len()).unwrap_or(0)
    );
    wait_for_idle_settle(
        &http,
        &descriptor.endpoint,
        &descriptor.password,
        &session_id,
        2,
    )
    .await;

    // ------------------------------------------------------------------------
    // A3：ReadInbox 只读查询零副作用
    // ------------------------------------------------------------------------
    let (pre_ib_len, pre_ib_u, _, _) = fetch_messages(
        &http,
        &descriptor.endpoint,
        &descriptor.password,
        &session_id,
    )
    .await;
    let ib_resp = http
        .get(format!(
            "{}/api/session/{session_id}/inbox",
            descriptor.endpoint.as_str().trim_end_matches('/')
        ))
        .basic_auth(BASIC_USER, Some(&descriptor.password))
        .send()
        .await
        .expect("GET inbox");
    assert!(ib_resp.status().is_success());
    let ib_json: Value = ib_resp.json().await.unwrap();
    let (_, v_ib) = get_json(
        &app,
        &format!("/m/api/v1/opencode/view?session_id={session_id}&windowIdentity={w1_id}"),
    )
    .await;
    assert!(v_ib["inbox"].is_array());
    let (post_ib_len, post_ib_u, _, post_ib_body) = fetch_messages(
        &http,
        &descriptor.endpoint,
        &descriptor.password,
        &session_id,
    )
    .await;
    assert_eq!(post_ib_u, pre_ib_u, "ReadInbox 不得新增 user 消息");
    let user_ids_after: usize = post_ib_body["data"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|m| {
            m.get("id")
                .and_then(Value::as_str)
                .is_some_and(|id| id.starts_with("msg_act_"))
        })
        .count();
    assert_eq!(
        user_ids_after, pre_ib_u,
        "ReadInbox 不得新增 msg_act_* 记录"
    );
    println!(
        "M4_A3_READ_INBOX_OK api_items={} view_items={} user_delta=0 total_len={pre_ib_len}->{post_ib_len}",
        ib_json["data"].as_array().map(|a| a.len()).unwrap_or(0),
        v_ib["inbox"].as_array().map(|a| a.len()).unwrap_or(0)
    );

    // ------------------------------------------------------------------------
    // A4：SetAgent (Build <-> Plan) 空闲态切换与回读
    // ------------------------------------------------------------------------
    wait_for_view_idle(
        &app,
        &http,
        &descriptor.endpoint,
        &descriptor.password,
        &session_id,
        &w1_id,
    )
    .await;
    let (ag_st, ag_view) = get_json_with_binding(
        &app,
        &format!("/m/api/v1/opencode/agents?session_id={session_id}&windowIdentity={w1_id}"),
        &w1_token,
    )
    .await;
    let current_agent = ag_view["current"].as_str().unwrap_or("").to_owned();
    let agents: Vec<String> = ag_view["agents"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|a| a["id"].as_str().map(str::to_owned))
        .collect();
    let target_agent = agents
        .iter()
        .find(|id| id.as_str() != current_agent.as_str())
        .cloned()
        .unwrap_or_else(|| "plan".to_owned());
    let act_ag1 = format!("act_m4_agent1_{rand_id:08x}");
    let (s_ag1, r_ag1) = post_action(
        &app,
        Some(&w1_id),
        json!({
            "actionId": act_ag1,
            "sessionId": session_id,
            "bindingToken": w1_token,
            "operation": { "kind": "set_agent", "agent": target_agent }
        }),
        Some(&w1_cap_rev),
        None,
        None,
    )
    .await;
    let (_, ag_after1) = get_json_with_binding(
        &app,
        &format!("/m/api/v1/opencode/agents?session_id={session_id}&windowIdentity={w1_id}"),
        &w1_token,
    )
    .await;
    assert_eq!(s_ag1, StatusCode::OK, "A4 SetAgent 必须返回 200: {r_ag1}");
    assert_eq!(
        r_ag1["state"], "settled",
        "A4 SetAgent 必须 settled: {r_ag1}"
    );
    assert_eq!(
        ag_after1["current"].as_str(),
        Some(target_agent.as_str()),
        "A4 SetAgent must read back the target agent as current"
    );
    if !current_agent.is_empty() && current_agent != target_agent {
        let act_ag2 = format!("act_m4_agent2_{rand_id:08x}");
        let (s_ag2, r_ag2) = post_action(
            &app,
            Some(&w1_id),
            json!({
                "actionId": act_ag2,
                "sessionId": session_id,
                "bindingToken": w1_token,
                "operation": { "kind": "set_agent", "agent": current_agent }
            }),
            Some(&w1_cap_rev),
            None,
            None,
        )
        .await;
        assert_eq!(s_ag2, StatusCode::OK, "restore agent failed: {r_ag2}");
    }
    println!("M4_A4_SET_AGENT_OK get_status={ag_st} switched=true readback_matched=true");

    // ------------------------------------------------------------------------
    // A5：本地队列控制（暂停 / 入队 / 核验 legacyItems=[] / 撤回 / rebind / 空闲立即发送）
    // ------------------------------------------------------------------------
    let (_, ob_init) = get_json_with_binding(
        &app,
        &format!("/m/api/v1/opencode/outbox?session_id={session_id}&windowIdentity={w1_id}"),
        &w1_token,
    )
    .await;
    assert_eq!(
        ob_init["legacyItems"]
            .as_array()
            .map(|a| a.len())
            .unwrap_or(0),
        0,
        "initial legacyItems must be empty: {ob_init}"
    );
    let init_rev = ob_init["revision"].as_u64().unwrap_or(0);
    let (s_q_pause, r_q_pause) = post_action(
        &app,
        Some(&w1_id),
        json!({
            "actionId": format!("act_m4_q_pause_{rand_id:08x}"),
            "sessionId": session_id,
            "bindingToken": w1_token,
            "operation": { "kind": "set_outbox_paused", "paused": true, "expectedRevision": init_rev }
        }),
        None,
        None,
        None,
    )
    .await;
    assert_eq!(s_q_pause, StatusCode::OK, "pause failed: {r_q_pause}");
    assert_eq!(r_q_pause["state"], "settled", "{r_q_pause}");

    let act_q1 = format!("act_m4_q1_{rand_id:08x}");
    let (s_q1, r_q1) = post_action(
        &app,
        Some(&w1_id),
        send_payload(
            &act_q1,
            &session_id,
            &w1_token,
            "M4_QUEUED_TO_RETRACT",
            "queue",
            vec![],
        ),
        Some(&w1_cap_rev),
        None,
        None,
    )
    .await;
    assert_eq!(s_q1, StatusCode::OK, "enqueue q1 failed: {r_q1}");
    assert_eq!(r_q1["state"], "queued", "{r_q1}");
    let (_, ob1) = get_json_with_binding(
        &app,
        &format!("/m/api/v1/opencode/outbox?session_id={session_id}&windowIdentity={w1_id}"),
        &w1_token,
    )
    .await;
    assert_eq!(
        ob1["legacyItems"].as_array().map(|a| a.len()).unwrap_or(0),
        0,
        "C4: normal queued item must stay in items, legacyItems must be empty: {ob1}"
    );
    let q1_row_rev = ob1["items"]
        .as_array()
        .and_then(|arr| arr.iter().find(|i| i["actionId"] == act_q1))
        .and_then(|i| i["rowRevision"].as_str())
        .expect("q1 rowRevision")
        .to_owned();
    let (s_q1_ret, r_q1_ret) = post_action(
        &app,
        Some(&w1_id),
        json!({
            "actionId": format!("act_m4_q1_ret_{rand_id:08x}"),
            "sessionId": session_id,
            "bindingToken": w1_token,
            "operation": { "kind": "retract_outbox", "targetActionId": act_q1 }
        }),
        None,
        None,
        Some(&q1_row_rev),
    )
    .await;
    assert_eq!(s_q1_ret, StatusCode::OK, "retract q1 failed: {r_q1_ret}");

    let act_q2 = format!("act_m4_q2_{rand_id:08x}");
    let (s_q2, r_q2) = post_action(
        &app,
        Some(&w1_id),
        send_payload(
            &act_q2,
            &session_id,
            &w1_token,
            "M4_QUEUED_SEND_NOW",
            "queue",
            vec![],
        ),
        Some(&w1_cap_rev),
        None,
        None,
    )
    .await;
    assert_eq!(s_q2, StatusCode::OK, "enqueue q2 failed: {r_q2}");
    let (_, ob2) = get_json_with_binding(
        &app,
        &format!("/m/api/v1/opencode/outbox?session_id={session_id}&windowIdentity={w1_id}"),
        &w1_token,
    )
    .await;
    let q2_row_rev = ob2["items"]
        .as_array()
        .and_then(|arr| arr.iter().find(|i| i["actionId"] == act_q2))
        .and_then(|i| i["rowRevision"].as_str())
        .expect("q2 rowRevision")
        .to_owned();
    let (s_rebind, r_rebind) = post_action(
        &app,
        Some(&w1_id),
        json!({
            "actionId": format!("act_m4_rebind_{rand_id:08x}"),
            "sessionId": session_id,
            "bindingToken": w1_token,
            "operation": { "kind": "rebind_outbox", "targetActionId": act_q2 }
        }),
        Some(&w1_cap_rev),
        None,
        Some(&q2_row_rev),
    )
    .await;
    assert_eq!(s_rebind, StatusCode::OK, "A5 rebind failed: {r_rebind}");
    assert_eq!(r_rebind["state"], "queued", "{r_rebind}");

    let (_, ob_after_rebind) = get_json_with_binding(
        &app,
        &format!("/m/api/v1/opencode/outbox?session_id={session_id}&windowIdentity={w1_id}"),
        &w1_token,
    )
    .await;
    let cur_q2_id = ob_after_rebind["items"]
        .as_array()
        .and_then(|arr| arr.iter().rev().find(|i| i["state"] == "queued"))
        .and_then(|i| i["actionId"].as_str())
        .unwrap_or(&act_q2)
        .to_owned();
    let cur_q2_rev = ob_after_rebind["items"]
        .as_array()
        .and_then(|arr| arr.iter().find(|i| i["actionId"] == cur_q2_id))
        .and_then(|i| i["rowRevision"].as_str())
        .unwrap_or(&q2_row_rev)
        .to_owned();
    let cur_paused_rev = ob_after_rebind["revision"].as_i64().unwrap_or(1);

    // 先在暂停态等会话落定空闲，再 unpause 并立即发起 PrioritizeOutbox(Idle)；
    // 在多线程运行时下若 1s 后台 outbox worker 恰好抢先自动续派 cur_q2_id，
    // 仍严格核验 cur_q2_id 已为 confirmed 且用户消息增量恰为 +1（绝不重复投递）。
    wait_for_view_idle(
        &app,
        &http,
        &descriptor.endpoint,
        &descriptor.password,
        &session_id,
        &w1_id,
    )
    .await;
    let (_, pre_idle_u, _, _) = fetch_messages(
        &http,
        &descriptor.endpoint,
        &descriptor.password,
        &session_id,
    )
    .await;
    let (s_unpause, r_unpause) = post_action(
        &app,
        Some(&w1_id),
        json!({
            "actionId": format!("act_m4_q_unpause_{rand_id:08x}"),
            "sessionId": session_id,
            "bindingToken": w1_token,
            "operation": { "kind": "set_outbox_paused", "paused": false, "expectedRevision": cur_paused_rev }
        }),
        Some(&w1_cap_rev),
        None,
        None,
    )
    .await;
    assert_eq!(s_unpause, StatusCode::OK, "unpause failed: {r_unpause}");
    let (s_prio_idle, r_prio_idle) = post_action(
        &app,
        Some(&w1_id),
        json!({
            "actionId": format!("act_m4_q2_send_now_{rand_id:08x}"),
            "sessionId": session_id,
            "bindingToken": w1_token,
            "operation": {
                "kind": "prioritize_outbox",
                "targetActionId": cur_q2_id,
                "expectedState": "idle"
            }
        }),
        Some(&w1_cap_rev),
        None,
        Some(&cur_q2_rev),
    )
    .await;
    let idle_dispatch_mode = if s_prio_idle == StatusCode::OK {
        "prioritize_outbox"
    } else if s_prio_idle == StatusCode::BAD_REQUEST
        && r_prio_idle["reasonCode"] == "OC_ACTION_INVALID"
    {
        let (_, ob_check) = get_json_with_binding(
            &app,
            &format!("/m/api/v1/opencode/outbox?session_id={session_id}&windowIdentity={w1_id}"),
            &w1_token,
        )
        .await;
        let drained = ob_check["items"]
            .as_array()
            .and_then(|arr| arr.iter().find(|i| i["actionId"] == cur_q2_id))
            .is_some_and(|i| i["state"] == "confirmed");
        assert!(
            drained,
            "idle prioritize returned 400 and worker did not confirm {cur_q2_id}: {r_prio_idle} / {ob_check}"
        );
        "worker_auto_drain"
    } else {
        panic!("idle prioritize failed unexpectedly: {s_prio_idle} {r_prio_idle}");
    };
    let (_, post_idle_u, _, _) = fetch_messages(
        &http,
        &descriptor.endpoint,
        &descriptor.password,
        &session_id,
    )
    .await;
    assert_eq!(post_idle_u, pre_idle_u + 1);
    println!(
        "M4_A5_QUEUE_OK legacy_items=0 retract={s_q1_ret} rebind={s_rebind} idle_dispatch={idle_dispatch_mode}({s_prio_idle}) users={pre_idle_u}->{post_idle_u}"
    );
    wait_for_idle_settle(
        &http,
        &descriptor.endpoint,
        &descriptor.password,
        &session_id,
        post_idle_u,
    )
    .await;

    // ------------------------------------------------------------------------
    // A6–A8：D24 拒绝路径（PromoteInbox / Send(Steer) / 非空闲 PrioritizeOutbox）+ S8=fail(d24_blocked)
    // ------------------------------------------------------------------------
    let (pre_d24_len, pre_d24_u, _, _) = fetch_messages(
        &http,
        &descriptor.endpoint,
        &descriptor.password,
        &session_id,
    )
    .await;
    let (s_d24_prom, r_d24_prom) = post_action(
        &app,
        Some(&w1_id),
        json!({
            "actionId": format!("act_m4_d24_prom_{rand_id:08x}"),
            "sessionId": session_id,
            "bindingToken": w1_token,
            "operation": { "kind": "promote_inbox", "itemId": "msg_nonexistent" }
        }),
        Some(&w1_cap_rev),
        None,
        None,
    )
    .await;
    // HTTP 层缺少修订号头时由 enforce_action_revisions 先返回 409 OC_BINDING_STALE；
    // 随后直调真实 macOS 逐窗执行入口 execute_windows_native_action_with_revisions，
    // 独立验证 D24 守卫硬返回 OC_GATE_SEMANTICS_UNPROVEN（零动作行、零上游写）。
    assert_eq!(s_d24_prom, StatusCode::CONFLICT, "{r_d24_prom}");
    assert_eq!(
        r_d24_prom["reasonCode"], "OC_BINDING_STALE",
        "HTTP missing revision pre-check for promote_inbox: {r_d24_prom}"
    );
    let d24_actor = super::types::NativeActor {
        device_id: DEV_ID.into(),
        device_name: "m4-device".into(),
        signature_enabled: false,
    };
    let prom_cmd = super::types::NativeCommand {
        action_id: format!("act_m4_d24_prom_guard_{rand_id:08x}"),
        session_id: session_id.clone(),
        binding_token: w1_token.clone(),
        operation: super::types::NativeOperation::PromoteInbox(super::types::RetractPayload {
            item_id: "msg_nonexistent".into(),
        }),
    };
    let prom_guard_err = hub
        .execute_windows_native_action_with_revisions(&d24_actor, prom_cmd, None)
        .await
        .expect_err("windowed executor must reject promote_inbox");
    assert_eq!(prom_guard_err.code, "OC_GATE_SEMANTICS_UNPROVEN");

    let (s_d24_prio_busy, r_d24_prio_busy) = post_action(
        &app,
        Some(&w1_id),
        json!({
            "actionId": format!("act_m4_d24_prio_busy_{rand_id:08x}"),
            "sessionId": session_id,
            "bindingToken": w1_token,
            "operation": { "kind": "prioritize_outbox", "targetActionId": cur_q2_id, "expectedState": "busy" }
        }),
        Some(&w1_cap_rev),
        None,
        None,
    )
    .await;
    assert_eq!(s_d24_prio_busy, StatusCode::CONFLICT, "{r_d24_prio_busy}");
    assert_eq!(
        r_d24_prio_busy["reasonCode"], "OC_BINDING_STALE",
        "HTTP missing revision pre-check for busy prioritize_outbox: {r_d24_prio_busy}"
    );
    let prio_guard_cmd = super::types::NativeCommand {
        action_id: format!("act_m4_d24_prio_guard_{rand_id:08x}"),
        session_id: session_id.clone(),
        binding_token: w1_token.clone(),
        operation: super::types::NativeOperation::PrioritizeOutbox(
            super::types::OutboxPrioritizePayload {
                target_action_id: cur_q2_id.clone(),
                expected_state: Some(super::types::OutboxPrioritizeState::Busy),
            },
        ),
    };
    let prio_guard_err = hub
        .execute_windows_native_action_with_revisions(&d24_actor, prio_guard_cmd, None)
        .await
        .expect_err("windowed executor must reject busy prioritize_outbox");
    assert_eq!(prio_guard_err.code, "OC_GATE_SEMANTICS_UNPROVEN");

    // 放在最后执行 Send(Steer) 以确保 S8 记录为最新 d24_blocked。
    let act_steer = format!("act_m4_d24_steer_{rand_id:08x}");
    let (s_d24_steer, r_d24_steer) = post_action(
        &app,
        Some(&w1_id),
        send_payload(
            &act_steer,
            &session_id,
            &w1_token,
            "MUST_REJECT",
            "steer",
            vec![],
        ),
        Some(&w1_cap_rev),
        None,
        None,
    )
    .await;
    assert_eq!(s_d24_steer, StatusCode::CONFLICT, "{r_d24_steer}");
    assert_eq!(r_d24_steer["reasonCode"], "OC_GATE_SEMANTICS_UNPROVEN");
    assert_eq!(
        stage_state(&r_d24_steer, "S8"),
        ("fail".to_owned(), Some("d24_blocked".to_owned())),
        "D24 steer reject must report S8=fail(d24_blocked): {r_d24_steer}"
    );
    let (_, view_after_d24) = get_json(
        &app,
        &format!("/m/api/v1/opencode/view?session_id={session_id}&windowIdentity={w1_id}"),
    )
    .await;
    assert_eq!(
        stage_state(&view_after_d24, "S8"),
        ("fail".to_owned(), Some("d24_blocked".to_owned())),
        "view S8 must reflect d24_blocked: {view_after_d24}"
    );
    let (post_d24_len, post_d24_u, _, _) = fetch_messages(
        &http,
        &descriptor.endpoint,
        &descriptor.password,
        &session_id,
    )
    .await;
    assert_eq!(post_d24_u, pre_d24_u, "D24 拒绝路径不得新增 user 消息");
    println!(
        "M4_A6_A8_D24_REJECT_OK promote=409({}/guard:{}) steer=409({}) prio_busy=409({}/guard:{}) s8=fail(d24_blocked) user_delta=0 total_len={pre_d24_len}->{post_d24_len}",
        r_d24_prom["reasonCode"],
        prom_guard_err.code,
        r_d24_steer["reasonCode"],
        r_d24_prio_busy["reasonCode"],
        prio_guard_err.code
    );

    // ------------------------------------------------------------------------
    // A9a (7B)：断桥只读降级（C3: 200 OK, S5=fail(bridge_not_started), S4/S7=ok）+ 409 拒写 → 重启桥并等真实插件自动重连 ConfirmedV2
    // ------------------------------------------------------------------------
    let old_incarnation = hub
        .bridge_status()
        .await
        .and_then(|s| s.incarnation)
        .expect("current bridge v2 incarnation");
    hub.stop_bridge().await;

    let (s_nb_view, v_nb) = get_json(
        &app,
        &format!("/m/api/v1/opencode/view?session_id={session_id}&windowIdentity={w1_id}"),
    )
    .await;
    assert_eq!(
        s_nb_view,
        StatusCode::OK,
        "A9a C3: stopped bridge must still return 200 readonly view: {v_nb}"
    );
    // 断桥态下窗口/TCP 对端仍可核验，保留 bindingToken 以支持离线本地队列操作；
    // 所有远端写能力必须全部禁用且 bindingRequired=true。
    assert_all_writes_disallowed(&v_nb, "A9a bridge stopped", false);
    assert_eq!(
        stage_state(&v_nb, "S5"),
        ("fail".to_owned(), Some("bridge_not_started".to_owned())),
        "A9a S5 must be fail(bridge_not_started): {v_nb}"
    );
    assert_eq!(
        stage_state(&v_nb, "S4").0,
        "ok",
        "A9a S4 must be ok: {v_nb}"
    );
    assert_eq!(
        stage_state(&v_nb, "S7").0,
        "ok",
        "A9a S7 must be ok: {v_nb}"
    );
    assert_eq!(
        v_nb["capabilities"]["send"]["reasonCode"], "OC_INSTANCE_OWNERSHIP_UNVERIFIED",
        "A9a view send reasonCode: {v_nb}"
    );

    let act_nb = format!("act_m4_nobridge_{rand_id:08x}");
    let (s_nobridge, r_nobridge) = post_action(
        &app,
        Some(&w1_id),
        send_payload(
            &act_nb,
            &session_id,
            &w1_token,
            "NO_BRIDGE_REJECT",
            "queue",
            vec![],
        ),
        Some(&w1_cap_rev),
        None,
        None,
    )
    .await;
    assert_eq!(
        s_nobridge,
        StatusCode::CONFLICT,
        "A9a no bridge write must 409: {r_nobridge}"
    );
    // 共享逐窗链路（windows_projection）在桥缺失/未确认时由 `unproven_error()` 拒绝（409）。
    assert_eq!(
        r_nobridge["reasonCode"], "OC_GATE_SEMANTICS_UNPROVEN",
        "A9a no bridge action reasonCode: {r_nobridge}"
    );
    let (_, after_nb_u, _, _) = fetch_messages(
        &http,
        &descriptor.endpoint,
        &descriptor.password,
        &session_id,
    )
    .await;
    assert_eq!(after_nb_u, post_d24_u);
    println!(
        "M4_A9A_NO_BRIDGE_OK view=200_readonly s4=ok s5=fail(bridge_not_started) s7=ok action={s_nobridge}({}) user_delta=0",
        r_nobridge["reasonCode"]
    );

    // 重启同一 bridge_paths，等待真实 srv1 插件自动重连并恢复 ConfirmedV2。
    hub.start_bridge_with(bridge_paths.clone(), input.clone(), Arc::clone(&fact_fn))
        .await
        .expect("restart bridge on same bridge_paths");
    let rec_wait = Instant::now();
    let mut reconnected_inc = None;
    while rec_wait.elapsed() < Duration::from_secs(25) {
        let peer_ok = hub
            .bridge_runtime()
            .is_some_and(|rt| rt.peer_status(srv1_peer) == PeerBridgeStatus::ConfirmedV2);
        if let Some(st) = hub.bridge_status().await {
            if st.attested && st.live_peer_count >= 1 && !st.v1_upgrade_required && peer_ok {
                reconnected_inc = st.incarnation;
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    let live_inc_after_restart = reconnected_inc
        .expect("real opencode plugin must auto-reconnect as ConfirmedV2 after bridge restart");
    println!(
        "M4_A9A_BRIDGE_RECONNECTED_OK peer_status=ConfirmedV2 same_incarnation={}",
        live_inc_after_restart == old_incarnation
    );

    // ------------------------------------------------------------------------
    // A9c (7A)：D26 同会话双窗隔离（桥在线 ConfirmedV2，W1/W2 独立卡 + items/legacyItems + 关 W1 不串 W2 + C8 撤回与重放）
    // ------------------------------------------------------------------------
    spawn_bare_opencode_tmux(
        &label,
        "tui2",
        &project,
        &envs,
        &opencode_bin,
        &["--session", &session_id],
    );
    let tui2_pid = wait_for_new_tui_pid(&tui_reg_dir, &[tui1_pid], &mut guard).await;
    let tui2_creation = process_creation(tui2_pid).expect("tui2 microsecond creation");
    let w2_opened = wait_for_opened_session(
        &label,
        "tui2",
        &input.home,
        tui2_pid,
        tui2_creation,
        &session_id,
        true,
    )
    .await;
    assert!(w2_opened, "tui2 failed to open synthetic session");

    let cards2 = session_cards_for(&app, &session_id).await;
    assert_eq!(
        cards2.len(),
        2,
        "[D26] expected 2 independent cards: {cards2:?}"
    );
    let w1_card = cards2
        .iter()
        .find(|c| c["pid"].as_u64() == Some(u64::from(tui1_pid)))
        .expect("W1 card");
    let w2_card = cards2
        .iter()
        .find(|c| c["pid"].as_u64() == Some(u64::from(tui2_pid)))
        .expect("W2 card");
    let w1_id_live = w1_card["windowIdentity"].as_str().unwrap().to_owned();
    let w2_id = w2_card["windowIdentity"].as_str().unwrap().to_owned();
    assert_ne!(w1_id_live, w2_id, "W1 and W2 windowIdentity must differ");
    assert_eq!(w1_id_live, w1_id);

    let (sw1_v, vw1) = get_json(
        &app,
        &format!("/m/api/v1/opencode/view?session_id={session_id}&windowIdentity={w1_id}"),
    )
    .await;
    let (sw2_v, vw2) = get_json(
        &app,
        &format!("/m/api/v1/opencode/view?session_id={session_id}&windowIdentity={w2_id}"),
    )
    .await;
    assert_eq!(sw1_v, StatusCode::OK, "W1 view failed: {vw1}");
    assert_eq!(sw2_v, StatusCode::OK, "W2 view failed: {vw2}");
    for sid in ["S1", "S2", "S3", "S4", "S5", "S6", "S7"] {
        assert_eq!(stage_state(&vw1, sid).0, "ok", "W1 {sid} must be ok: {vw1}");
        assert_eq!(stage_state(&vw2, sid).0, "ok", "W2 {sid} must be ok: {vw2}");
    }
    let w1_tok_live = vw1["bindingToken"].as_str().unwrap().to_owned();
    let w1_cap_live = vw1["capabilityRevision"].as_str().unwrap().to_owned();
    let w2_token = vw2["bindingToken"].as_str().unwrap().to_owned();
    let w2_cap = vw2["capabilityRevision"].as_str().unwrap().to_owned();
    assert!(!w1_tok_live.is_empty() && !w2_token.is_empty());
    assert_ne!(w1_tok_live, w2_token, "W1 and W2 bindingToken must differ");

    // W1 完成 1 条纯文本发送（供 C8 关闭后同 actionId 重放核验）。
    wait_for_view_idle(
        &app,
        &http,
        &descriptor.endpoint,
        &descriptor.password,
        &session_id,
        &w1_id,
    )
    .await;
    let (_, pre_w1_done_u, _, _) = fetch_messages(
        &http,
        &descriptor.endpoint,
        &descriptor.password,
        &session_id,
    )
    .await;
    let act_w1_done = format!("act_m4_w1_done_{rand_id:08x}");
    let mid_w1_done = client_message_id_of(&act_w1_done);
    let (s_w1_done, r_w1_done) = post_action(
        &app,
        Some(&w1_id),
        send_payload(
            &act_w1_done,
            &session_id,
            &w1_tok_live,
            "M4_W1_COMPLETED_FOR_REPLAY",
            "queue",
            vec![],
        ),
        Some(&w1_cap_live),
        None,
        None,
    )
    .await;
    assert_eq!(
        s_w1_done,
        StatusCode::OK,
        "W1 done send failed: {r_w1_done}"
    );
    assert_eq!(r_w1_done["state"], "confirmed", "{r_w1_done}");
    wait_for_idle_settle(
        &http,
        &descriptor.endpoint,
        &descriptor.password,
        &session_id,
        pre_w1_done_u + 1,
    )
    .await;

    // 暂停 W1 队列并入队 1 条本地消息：核验 W1 items 有值、legacyItems=[]、W2 items=[]。
    let (_, w1_ob0) = get_json_with_binding(
        &app,
        &format!("/m/api/v1/opencode/outbox?session_id={session_id}&windowIdentity={w1_id}"),
        &w1_tok_live,
    )
    .await;
    let w1_rev0 = w1_ob0["revision"].as_u64().unwrap_or(0);
    let (s_w1_p, r_w1_p) = post_action(
        &app,
        Some(&w1_id),
        json!({
            "actionId": format!("act_m4_w1_pause_{rand_id:08x}"),
            "sessionId": session_id,
            "bindingToken": w1_tok_live,
            "operation": { "kind": "set_outbox_paused", "paused": true, "expectedRevision": w1_rev0 }
        }),
        None,
        None,
        None,
    )
    .await;
    assert_eq!(s_w1_p, StatusCode::OK, "W1 pause failed: {r_w1_p}");
    let act_w1_q = format!("act_m4_w1_q_{rand_id:08x}");
    let (s_w1_q, r_w1_q) = post_action(
        &app,
        Some(&w1_id),
        send_payload(
            &act_w1_q,
            &session_id,
            &w1_tok_live,
            "M4_W1_LOCAL_QUEUED_ITEM",
            "queue",
            vec![],
        ),
        Some(&w1_cap_live),
        None,
        None,
    )
    .await;
    assert_eq!(s_w1_q, StatusCode::OK, "W1 enqueue failed: {r_w1_q}");
    assert_eq!(r_w1_q["state"], "queued", "{r_w1_q}");

    let (_, w1_ob1) = get_json_with_binding(
        &app,
        &format!("/m/api/v1/opencode/outbox?session_id={session_id}&windowIdentity={w1_id}"),
        &w1_tok_live,
    )
    .await;
    let w1_items = w1_ob1["items"].as_array().expect("W1 outbox items");
    assert!(
        w1_items.iter().any(|i| i["actionId"] == act_w1_q),
        "W1 outbox items must contain {act_w1_q}: {w1_ob1}"
    );
    let w1_q_row_rev = w1_items
        .iter()
        .find(|i| i["actionId"] == act_w1_q)
        .and_then(|i| i["rowRevision"].as_str())
        .expect("W1 queued rowRevision")
        .to_owned();
    assert_eq!(
        w1_ob1["legacyItems"]
            .as_array()
            .map(|a| a.len())
            .unwrap_or(0),
        0,
        "C4: W1 legacyItems must be EMPTY: {w1_ob1}"
    );
    let (_, w2_ob0) = get_json_with_binding(
        &app,
        &format!("/m/api/v1/opencode/outbox?session_id={session_id}&windowIdentity={w2_id}"),
        &w2_token,
    )
    .await;
    assert_eq!(
        w2_ob0["items"].as_array().map(|a| a.len()).unwrap_or(0),
        0,
        "[D26] W2 outbox items must stay empty (no cross-window bleed): {w2_ob0}"
    );
    assert_eq!(
        w2_ob0["legacyItems"]
            .as_array()
            .map(|a| a.len())
            .unwrap_or(0),
        0,
        "C4: W2 legacyItems must be empty: {w2_ob0}"
    );

    // 关闭 W1（保持 W2 存活且桥在线 ConfirmedV2）！
    let _ = Command::new("tmux")
        .args(["-L", &label, "kill-session", "-t", "tui1"])
        .status();
    let w1_exit = Instant::now();
    while w1_exit.elapsed() < Duration::from_secs(8) && process_creation(tui1_pid).is_some() {
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
    assert!(process_creation(tui1_pid).is_none(), "W1 must exit");
    opencode_observation::collect_once_in_for_tests(&input.home).await;
    assert!(
        hub.bridge_runtime()
            .is_some_and(|rt| rt.peer_status(srv1_peer) == PeerBridgeStatus::ConfirmedV2),
        "bridge must remain ConfirmedV2 while closing W1"
    );

    let (_, pre_dead_w1_u, _, _) = fetch_messages(
        &http,
        &descriptor.endpoint,
        &descriptor.password,
        &session_id,
    )
    .await;
    // 1) 向已关 W1 发新消息 → 必拒写，绝不切换至 W2。
    let (s_w1_dead, r_w1_dead) = post_action(
        &app,
        Some(&w1_id),
        send_payload(
            &format!("act_m4_w1_dead_{rand_id:08x}"),
            &session_id,
            &w1_tok_live,
            "MUST_NOT_ROUTE_TO_W2",
            "queue",
            vec![],
        ),
        Some(&w1_cap_live),
        None,
        None,
    )
    .await;
    assert_ne!(
        s_w1_dead,
        StatusCode::OK,
        "closed W1 send must be rejected: {r_w1_dead}"
    );
    let (_, after_dead_w1_u, _, _) = fetch_messages(
        &http,
        &descriptor.endpoint,
        &descriptor.password,
        &session_id,
    )
    .await;
    assert_eq!(
        after_dead_w1_u, pre_dead_w1_u,
        "closed W1 must write 0 msgs"
    );

    // 2) C8：W1 已关闭仍可撤回本地队列项。
    let (s_w1_ret, r_w1_ret) = post_action(
        &app,
        Some(&w1_id),
        json!({
            "actionId": format!("act_m4_w1_dead_ret_{rand_id:08x}"),
            "sessionId": session_id,
            "bindingToken": w1_tok_live,
            "operation": { "kind": "retract_outbox", "targetActionId": act_w1_q }
        }),
        None,
        None,
        Some(&w1_q_row_rev),
    )
    .await;
    assert_eq!(
        s_w1_ret,
        StatusCode::OK,
        "C8: RetractOutbox on closed W1 must succeed: {r_w1_ret}"
    );
    let (_, w1_ob_after_ret) = get_json_with_binding(
        &app,
        &format!("/m/api/v1/opencode/outbox?session_id={session_id}&windowIdentity={w1_id}"),
        &w1_tok_live,
    )
    .await;
    let w1_after_items = w1_ob_after_ret["items"]
        .as_array()
        .expect("W1 outbox items after retract");
    assert_eq!(
        w1_ob_after_ret["legacyItems"]
            .as_array()
            .map(|a| a.len())
            .unwrap_or(0),
        0,
        "C4: W1 legacyItems must remain empty after RetractOutbox: {w1_ob_after_ret}"
    );
    let retracted_row = w1_after_items
        .iter()
        .find(|i| i["actionId"] == act_w1_q)
        .expect("retracted item row must stay visible as audit history");
    assert_eq!(
        retracted_row["state"], "not_sent",
        "retracted item must become not_sent: {retracted_row}"
    );
    assert_eq!(
        retracted_row["reasonCode"], "outbox_retracted",
        "retracted item reasonCode must be outbox_retracted: {retracted_row}"
    );
    assert!(
        w1_after_items.iter().all(|i| i["state"] != "queued"),
        "W1 must have zero queued items left after RetractOutbox: {w1_ob_after_ret}"
    );

    // 3) C8：W1 已关闭仍可同 actionId 重放已完成的 ActionView，零新增写入。
    let (s_w1_rep, r_w1_rep) = post_action(
        &app,
        Some(&w1_id),
        send_payload(
            &act_w1_done,
            &session_id,
            &w1_tok_live,
            "M4_W1_COMPLETED_FOR_REPLAY",
            "queue",
            vec![],
        ),
        Some(&w1_cap_live),
        None,
        None,
    )
    .await;
    assert_eq!(
        s_w1_rep,
        StatusCode::OK,
        "C8: replay on closed W1 must return original ActionView: {r_w1_rep}"
    );
    assert_eq!(r_w1_rep["state"], "confirmed", "{r_w1_rep}");
    assert_eq!(r_w1_rep["nativeId"], mid_w1_done, "{r_w1_rep}");
    let (_, after_rep_w1_u, _, _) = fetch_messages(
        &http,
        &descriptor.endpoint,
        &descriptor.password,
        &session_id,
    )
    .await;
    assert_eq!(after_rep_w1_u, pre_dead_w1_u, "replay must write 0 msgs");

    // 4) D26：W2 独立纯文本发送成功（+1 用户消息、S8=ok(confirmed)）。
    wait_for_view_idle(
        &app,
        &http,
        &descriptor.endpoint,
        &descriptor.password,
        &session_id,
        &w2_id,
    )
    .await;
    let act_w2_send = format!("act_m4_w2_send_{rand_id:08x}");
    let (s_w2_send, r_w2_send) = post_action(
        &app,
        Some(&w2_id),
        send_payload(
            &act_w2_send,
            &session_id,
            &w2_token,
            "M4_W2_INDEPENDENT_SEND",
            "queue",
            vec![],
        ),
        Some(&w2_cap),
        None,
        None,
    )
    .await;
    assert_eq!(s_w2_send, StatusCode::OK, "W2 send failed: {r_w2_send}");
    assert_eq!(r_w2_send["state"], "confirmed", "{r_w2_send}");
    let (_, after_w2_u, _, _) = fetch_messages(
        &http,
        &descriptor.endpoint,
        &descriptor.password,
        &session_id,
    )
    .await;
    assert_eq!(after_w2_u, pre_dead_w1_u + 1);
    let (_, vw2_after) = get_json(
        &app,
        &format!("/m/api/v1/opencode/view?session_id={session_id}&windowIdentity={w2_id}"),
    )
    .await;
    assert_eq!(
        stage_state(&vw2_after, "S8"),
        ("ok".to_owned(), Some("confirmed".to_owned())),
        "W2 S8 must be ok(confirmed): {vw2_after}"
    );
    println!(
        "M4_A9C_DUAL_WINDOW_LIVE_OK cards=2 w1_legacy_empty=true w2_isolated=true w1_closed_reject={s_w1_dead}({}) w1_retract=200 w1_replay=200 w2_send=200 users={pre_dead_w1_u}->{after_w2_u}",
        r_w1_dead["reasonCode"]
    );
    wait_for_idle_settle(
        &http,
        &descriptor.endpoint,
        &descriptor.password,
        &session_id,
        after_w2_u,
    )
    .await;

    // ------------------------------------------------------------------------
    // A10：真机本机代理正/反例（真实内核 ESTABLISHED 套接字，零模型调用）
    // ------------------------------------------------------------------------
    let mut proxy_child = Command::new("/usr/bin/python3")
        .args(["-u", "-c", PY_PROXY_SCRIPT])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn python3 local proxy");
    let proxy_stdout = proxy_child.stdout.take().expect("proxy stdout");
    let mut proxy_reader = StdBufReader::new(proxy_stdout);
    let mut ready_line = String::new();
    proxy_reader
        .read_line(&mut ready_line)
        .expect("read proxy READY");
    let ready_parts: Vec<&str> = ready_line.split_whitespace().collect();
    assert_eq!(
        ready_parts.len(),
        3,
        "unexpected proxy READY line: {ready_line:?}"
    );
    assert_eq!(ready_parts[0], "READY");
    let proxy_port: u16 = ready_parts[1].parse().expect("proxy port");
    let ctrl_port: u16 = ready_parts[2].parse().expect("ctrl port");
    let proxy_pid = proxy_child.id();
    guard.track_child(proxy_child);

    // 步骤 1：先诚实探测仅设 HTTP_PROXY/HTTPS_PROXY（不启用测试 socket 插件）是否会保持回环 ESTABLISHED。
    let mut probe_envs = envs.clone();
    probe_envs.push((
        "HTTP_PROXY".into(),
        format!("http://127.0.0.1:{proxy_port}"),
    ));
    probe_envs.push((
        "HTTPS_PROXY".into(),
        format!("http://127.0.0.1:{proxy_port}"),
    ));
    spawn_bare_opencode_tmux(
        &label,
        "tui_proxy_probe",
        &project,
        &probe_envs,
        &opencode_bin,
        &["--session", &session_id],
    );
    let probe_pid = wait_for_new_tui_pid(&tui_reg_dir, &[tui1_pid, tui2_pid], &mut guard).await;
    let mut env_proxy_held = false;
    let probe_wait = Instant::now();
    while probe_wait.elapsed() < Duration::from_secs(3) {
        if proxy_ctrl(ctrl_port, "CLIENTS")
            .parse::<usize>()
            .unwrap_or(0)
            >= 1
        {
            env_proxy_held = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    println!("M4_A10_ENV_ONLY_PROXY_SOCKET_HELD={env_proxy_held}");
    if !env_proxy_held {
        let _ = Command::new("tmux")
            .args(["-L", &label, "kill-session", "-t", "tui_proxy_probe"])
            .status();
        let p_exit = Instant::now();
        while p_exit.elapsed() < Duration::from_secs(5) && process_creation(probe_pid).is_some() {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        opencode_observation::collect_once_in_for_tests(&input.home).await;
    }

    let tui3_pid = if env_proxy_held {
        probe_pid
    } else {
        // 步骤 2：在隔离 TUI 内启用惰性回环 socket 插件，确保真实 opencode TUI 进程同时持有 srv1 与 python3 两条 ESTABLISHED 连接。
        let mut p3_envs = probe_envs.clone();
        p3_envs.push(("TUVIS_TEST_PROXY_PORT".into(), proxy_port.to_string()));
        spawn_bare_opencode_tmux(
            &label,
            "tui3",
            &project,
            &p3_envs,
            &opencode_bin,
            &["--session", &session_id],
        );
        wait_for_new_tui_pid(&tui_reg_dir, &[tui1_pid, tui2_pid, probe_pid], &mut guard).await
    };
    let tui3_tmux = if env_proxy_held {
        "tui_proxy_probe"
    } else {
        "tui3"
    };
    let tui3_creation = process_creation(tui3_pid).expect("tui3 creation");
    let w3_opened = wait_for_opened_session(
        &label,
        tui3_tmux,
        &input.home,
        tui3_pid,
        tui3_creation,
        &session_id,
        true,
    )
    .await;
    assert!(w3_opened, "tui3 failed to open synthetic session");

    let sock_wait = Instant::now();
    while sock_wait.elapsed() < Duration::from_secs(10) {
        if proxy_ctrl(ctrl_port, "CLIENTS")
            .parse::<usize>()
            .unwrap_or(0)
            >= 1
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    let client_count: usize = proxy_ctrl(ctrl_port, "CLIENTS").parse().unwrap_or(0);
    assert!(
        client_count >= 1,
        "python3 proxy must hold real ESTABLISHED socket from tui3"
    );

    let pos_peer = established_service_peer_detailed(
        tui3_pid,
        &[srv1_pid, proxy_pid],
        Some((srv1_addr, srv1_pid)),
        None,
    );
    assert!(
        matches!(
            pos_peer,
            PeerSelectionOutcome::Unique {
                peer,
                proxy_exempted: true,
            } if peer.pid == srv1_pid
        ),
        "A10-Positive kernel peer check must exempt clean python3 proxy: {pos_peer:?}"
    );

    let cards3 = session_cards_for(&app, &session_id).await;
    let w3_card = cards3
        .iter()
        .find(|c| c["pid"].as_u64() == Some(u64::from(tui3_pid)))
        .expect("W3 card");
    let w3_id = w3_card["windowIdentity"].as_str().unwrap().to_owned();

    // A10-Positive：干净代理豁免 → 200 OK，S3=ok(peer_matched_with_proxy_exempt)，真实纯文本 Send 成功。
    opencode_observation::collect_once_in_for_tests(&input.home).await;
    let (sw3_pos, vw3_pos) = get_json(
        &app,
        &format!("/m/api/v1/opencode/view?session_id={session_id}&windowIdentity={w3_id}"),
    )
    .await;
    assert_eq!(
        sw3_pos,
        StatusCode::OK,
        "A10-Positive view failed: {vw3_pos}"
    );
    assert_eq!(
        stage_state(&vw3_pos, "S3"),
        (
            "ok".to_owned(),
            Some("peer_matched_with_proxy_exempt".to_owned())
        ),
        "A10-Positive S3 must be peer_matched_with_proxy_exempt: {vw3_pos}"
    );
    for sid in ["S1", "S2", "S4", "S5", "S6", "S7"] {
        assert_eq!(
            stage_state(&vw3_pos, sid).0,
            "ok",
            "A10-Pos {sid}: {vw3_pos}"
        );
    }
    let w3_token = vw3_pos["bindingToken"].as_str().unwrap().to_owned();
    let w3_cap = vw3_pos["capabilityRevision"].as_str().unwrap().to_owned();
    wait_for_view_idle(
        &app,
        &http,
        &descriptor.endpoint,
        &descriptor.password,
        &session_id,
        &w3_id,
    )
    .await;
    opencode_observation::collect_once_in_for_tests(&input.home).await;
    let (_, pre_a10_u, _, _) = fetch_messages(
        &http,
        &descriptor.endpoint,
        &descriptor.password,
        &session_id,
    )
    .await;
    let (s_a10_send, r_a10_send) = post_action(
        &app,
        Some(&w3_id),
        send_payload(
            &format!("act_m4_a10_pos_{rand_id:08x}"),
            &session_id,
            &w3_token,
            "M4_A10_CLEAN_PROXY_SEND",
            "queue",
            vec![],
        ),
        Some(&w3_cap),
        None,
        None,
    )
    .await;
    assert_eq!(
        s_a10_send,
        StatusCode::OK,
        "A10-Positive send failed: {r_a10_send}"
    );
    assert_eq!(r_a10_send["state"], "confirmed", "{r_a10_send}");
    let (_, after_a10_pos_u, _, _) = fetch_messages(
        &http,
        &descriptor.endpoint,
        &descriptor.password,
        &session_id,
    )
    .await;
    assert_eq!(after_a10_pos_u, pre_a10_u + 1);
    let (_, vw3_after_send) = get_json(
        &app,
        &format!("/m/api/v1/opencode/view?session_id={session_id}&windowIdentity={w3_id}"),
    )
    .await;
    assert_eq!(
        stage_state(&vw3_after_send, "S8"),
        ("ok".to_owned(), Some("confirmed".to_owned()))
    );
    println!(
        "M4_A10_POSITIVE_OK env_only_held={env_proxy_held} s3=ok(peer_matched_with_proxy_exempt) send=200 users={pre_a10_u}->{after_a10_pos_u} s8=ok(confirmed)"
    );
    wait_for_idle_settle(
        &http,
        &descriptor.endpoint,
        &descriptor.password,
        &session_id,
        after_a10_pos_u,
    )
    .await;

    // A10-Negative：启动第二个隔离 OpenCode 服务 B，并让 python3 代理建立到 B 端口的真实出向 TCP 连接。
    let root_b = root_real.join("b");
    for sub in [
        "home",
        "data",
        "config/opencode",
        "state",
        "cache",
        "tmp",
        "project",
    ] {
        std::fs::create_dir_all(root_b.join(sub)).expect("mkdir B sub");
    }
    let _ = std::fs::set_permissions(root_b.join("tmp"), std::fs::Permissions::from_mode(0o700));
    std::fs::write(
        root_b.join("config/opencode/opencode.json"),
        serde_json::to_vec_pretty(&json!({
            "autoupdate": false,
            "share": "disabled",
            "model": "none/disabled-model"
        }))
        .unwrap(),
    )
    .expect("write B config");
    let envs_b = env_base(&root_b, None);
    let port_b = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").expect("bind free port B");
        l.local_addr().unwrap().port()
    };
    let proj_b = root_b.join("project");
    assert!(run_env_i(
        &opencode_bin,
        &proj_b,
        &envs_b,
        &["service", "set", "hostname", "127.0.0.1"]
    )
    .status
    .success());
    assert!(run_env_i(
        &opencode_bin,
        &proj_b,
        &envs_b,
        &["service", "set", "port", &port_b.to_string()]
    )
    .status
    .success());
    let mut b_cmd = Command::new("/usr/bin/env");
    b_cmd.arg("-i");
    for (k, v) in &envs_b {
        b_cmd.arg(format!("{k}={v}"));
    }
    let b_child = b_cmd
        .arg(&opencode_bin)
        .args(["serve", "--service"])
        .current_dir(&proj_b)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn isolated opencode B");
    let b_pid = b_child.id();
    guard.track_child(b_child);

    let input_b = DiscoveryInput {
        state_file: root_b.join("state/opencode/service.json"),
        home: root_b.join("home"),
    };
    let wait_b = Instant::now();
    let mut desc_b_opt = None;
    while wait_b.elapsed() < Duration::from_secs(20) {
        if let Ok(d) = discover(
            &input_b,
            &|p| {
                std::fs::read(p).map_err(|_| {
                    super::types::NativeError::new(
                        super::types::codes::OC_SERVICE_NOT_REGISTERED,
                        "missing",
                    )
                })
            },
            &*fact_fn,
        ) {
            guard.track_pid(d.runtime.pid);
            desc_b_opt = Some(d);
            break;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    let desc_b = desc_b_opt.expect("service B ready");
    let b_port_live = endpoint_socket_addr(&desc_b.endpoint).port();
    let b_sessions_before: Value = http
        .get(format!(
            "{}/api/session",
            desc_b.endpoint.as_str().trim_end_matches('/')
        ))
        .basic_auth(BASIC_USER, Some(&desc_b.password))
        .send()
        .await
        .expect("GET B /api/session")
        .json()
        .await
        .expect("parse B /api/session");
    let b_count_before = b_sessions_before["data"]
        .as_array()
        .map(|a| a.len())
        .unwrap_or(0);

    let conn_reply = proxy_ctrl(ctrl_port, &format!("CONNECT 127.0.0.1 {b_port_live}"));
    assert_eq!(conn_reply, "OK", "proxy CONNECT to B failed: {conn_reply}");
    tokio::time::sleep(Duration::from_millis(200)).await;
    opencode_observation::collect_once_in_for_tests(&input.home).await;

    let neg_peer = established_service_peer_detailed(
        tui3_pid,
        &[srv1_pid, proxy_pid, b_pid, desc_b.runtime.pid],
        Some((srv1_addr, srv1_pid)),
        None,
    );
    assert_eq!(
        neg_peer,
        PeerSelectionOutcome::Rejected(PeerRejectReason::ProxyForwardsToOpenCode),
        "A10-Negative kernel peer check must detect forwarding proxy: {neg_peer:?}"
    );

    let (sw3_neg, vw3_neg) = get_json(
        &app,
        &format!("/m/api/v1/opencode/view?session_id={session_id}&windowIdentity={w3_id}"),
    )
    .await;
    assert_eq!(
        sw3_neg,
        StatusCode::OK,
        "A10-Negative C3: forwarding proxy must degrade to 200 readonly view: {vw3_neg}"
    );
    assert_all_writes_disallowed(&vw3_neg, "A10-Negative forwarding proxy", true);
    assert_eq!(
        stage_state(&vw3_neg, "S3"),
        (
            "fail".to_owned(),
            Some("proxy_forwards_to_opencode".to_owned())
        ),
        "A10-Negative S3 must be fail(proxy_forwards_to_opencode): {vw3_neg}"
    );
    assert_eq!(stage_state(&vw3_neg, "S4").0, "ok", "A10-Neg S4: {vw3_neg}");
    assert_eq!(stage_state(&vw3_neg, "S7").0, "ok", "A10-Neg S7: {vw3_neg}");

    let (s_a10_neg, r_a10_neg) = post_action(
        &app,
        Some(&w3_id),
        send_payload(
            &format!("act_m4_a10_neg_{rand_id:08x}"),
            &session_id,
            &w3_token,
            "MUST_REJECT_FORWARDING_PROXY",
            "queue",
            vec![],
        ),
        Some(&w3_cap),
        None,
        None,
    )
    .await;
    assert_eq!(
        s_a10_neg,
        StatusCode::CONFLICT,
        "A10-Negative write must return 409: {r_a10_neg}"
    );
    let (_, after_a10_neg_u, _, _) = fetch_messages(
        &http,
        &descriptor.endpoint,
        &descriptor.password,
        &session_id,
    )
    .await;
    assert_eq!(
        after_a10_neg_u, after_a10_pos_u,
        "A10-Neg must write 0 to srv1"
    );
    let b_sessions_after: Value = http
        .get(format!(
            "{}/api/session",
            desc_b.endpoint.as_str().trim_end_matches('/')
        ))
        .basic_auth(BASIC_USER, Some(&desc_b.password))
        .send()
        .await
        .expect("GET B /api/session after")
        .json()
        .await
        .expect("parse B /api/session after");
    let b_count_after = b_sessions_after["data"]
        .as_array()
        .map(|a| a.len())
        .unwrap_or(0);
    assert_eq!(b_count_after, b_count_before, "A10-Neg must write 0 to B");
    println!(
        "M4_A10_NEGATIVE_OK view=200_readonly s3=fail(proxy_forwards_to_opencode) s4=ok s7=ok write={s_a10_neg}({}) srv1_delta=0 b_delta=0",
        r_a10_neg["reasonCode"]
    );

    // 清理 A10 进程（python3 代理、服务 B、tui3）。
    let _ = proxy_ctrl(ctrl_port, "CLOSE");
    let _ = proxy_ctrl(ctrl_port, "SHUTDOWN");
    let _ = Command::new("tmux")
        .args(["-L", &label, "kill-session", "-t", tui3_tmux])
        .status();
    let _ = Command::new("kill")
        .args(["-TERM", &desc_b.runtime.pid.to_string()])
        .status();
    let _ = Command::new("kill")
        .args(["-TERM", &proxy_pid.to_string()])
        .status();
    let clean_a10 = Instant::now();
    while clean_a10.elapsed() < Duration::from_secs(5)
        && (process_creation(tui3_pid).is_some()
            || process_creation(desc_b.runtime.pid).is_some()
            || process_creation(proxy_pid).is_some())
    {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    // ------------------------------------------------------------------------
    // A9b (7C)：Tuvis 重启旧代零复活（携带真实 bridge.json token，显式断言 BRIDGE_INCARNATION_RETIRED + 未退役对照）
    // ------------------------------------------------------------------------
    let live_inc_before_retire = hub
        .bridge_status()
        .await
        .and_then(|s| s.incarnation)
        .unwrap_or(live_inc_after_restart);
    hub.stop_bridge().await;

    let retired_store = RetiredIncarnationStore::from_device_store(store.clone());
    let now_ts = chrono::Utc::now().timestamp_millis();
    retired_store
        .retire_tx(srv1_pid, srv1_creation, &live_inc_before_retire, now_ts)
        .expect("persist srv1 retired incarnation");
    let self_pid = std::process::id();
    let self_creation = process_creation(self_pid).expect("self microsecond creation");
    let retired_probe_inc = format!("inc_retired_probe_{rand_id:08x}");
    let fresh_probe_inc = format!("inc_fresh_probe_{rand_id:08x}");
    retired_store
        .retire_tx(self_pid, self_creation, &retired_probe_inc, now_ts)
        .expect("persist runner retired incarnation");

    let restarted_bridge = BridgeRuntime::start_for_test_with_retired(
        bridge_paths.clone(),
        input.clone(),
        Arc::clone(&fact_fn),
        retired_store.clone(),
        Arc::new(native_creation_state_for_pid),
    )
    .await
    .expect("restart bridge runtime with retired store");

    let cfg_bytes: Value =
        serde_json::from_slice(&std::fs::read(&bridge_paths.config).unwrap()).unwrap();
    let sock_path = cfg_bytes["socket"].as_str().expect("unix socket path");
    let real_token = cfg_bytes["token"].as_str().expect("real bridge token");
    assert!(real_token.len() >= 32, "real bridge token must be valid");

    let mut stream = UnixStream::connect(sock_path)
        .await
        .expect("connect restarted bridge");
    let hello = json!({
        "type": "hello",
        "token": real_token,
        "protocol": 2,
        "serviceId": descriptor.runtime.service_id,
        "pid": srv1_pid,
        "startedAtMs": descriptor.runtime.started_at_ms,
        "incarnation": retired_probe_inc,
        "location": project,
    });
    stream
        .write_all(format!("{hello}\n").as_bytes())
        .await
        .expect("send retired hello with real token");
    let mut line = String::new();
    let read_res = tokio::time::timeout(
        Duration::from_secs(3),
        BufReader::new(stream).read_line(&mut line),
    )
    .await;
    assert!(
        matches!(read_res, Ok(Ok(0))),
        "retired incarnation must be closed with EOF (no ack); read_res={read_res:?} line={line:?}"
    );
    let last_err = restarted_bridge
        .status()
        .await
        .last_error
        .expect("last_error must record BRIDGE_INCARNATION_RETIRED");
    assert!(
        last_err.contains(BRIDGE_INCARNATION_RETIRED),
        "expected exact {BRIDGE_INCARNATION_RETIRED}, got: {last_err}"
    );

    // 正向对照：同一真实 token、同一 hello 形状、仅替换为未退役 incarnation → 必须收到 prepare(nonce)。
    let mut fresh_stream = UnixStream::connect(sock_path)
        .await
        .expect("connect restarted bridge for fresh control");
    let fresh_hello = json!({
        "type": "hello",
        "token": real_token,
        "protocol": 2,
        "serviceId": descriptor.runtime.service_id,
        "pid": srv1_pid,
        "startedAtMs": descriptor.runtime.started_at_ms,
        "incarnation": fresh_probe_inc,
        "location": project,
    });
    fresh_stream
        .write_all(format!("{fresh_hello}\n").as_bytes())
        .await
        .expect("send fresh hello control");
    let mut fresh_line = String::new();
    let fresh_read = tokio::time::timeout(
        Duration::from_secs(3),
        BufReader::new(fresh_stream).read_line(&mut fresh_line),
    )
    .await
    .expect("fresh hello timeout")
    .expect("fresh hello read");
    assert!(fresh_read > 0, "fresh incarnation must receive prepare");
    let fresh_frame: Value = serde_json::from_str(&fresh_line).expect("parse prepare frame");
    assert_eq!(fresh_frame["type"], "prepare", "{fresh_frame}");
    assert!(
        fresh_frame["nonce"].as_str().is_some_and(|n| !n.is_empty()),
        "prepare frame must carry nonce: {fresh_frame}"
    );

    let srv1_persisted = store
        .with(|c| {
            opencode_bridge_retired::is_incarnation_retired(
                c,
                srv1_pid,
                srv1_creation,
                &live_inc_before_retire,
            )
        })
        .unwrap();
    let probe_persisted = store
        .with(|c| {
            opencode_bridge_retired::is_incarnation_retired(
                c,
                self_pid,
                self_creation,
                &retired_probe_inc,
            )
        })
        .unwrap();
    assert!(srv1_persisted && probe_persisted);
    restarted_bridge.shutdown().await;
    println!(
        "M4_A9B_RETIRED_ACROSS_RESTART_OK real_token=true error_code=BRIDGE_INCARNATION_RETIRED fresh_control=prepare persisted=true"
    );

    // ------------------------------------------------------------------------
    // A9d (7D)：同端口重启换代（旧代际拒写且零写）
    // ------------------------------------------------------------------------
    let _ = Command::new("kill")
        .args(["-TERM", &srv1_pid.to_string()])
        .status();
    let kill_wait = Instant::now();
    while kill_wait.elapsed() < Duration::from_secs(8) && process_creation(srv1_pid).is_some() {
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
    let mut srv2_cmd = Command::new("/usr/bin/env");
    srv2_cmd.arg("-i");
    for (k, v) in &envs {
        srv2_cmd.arg(format!("{k}={v}"));
    }
    let srv2_child = srv2_cmd
        .arg(&opencode_bin)
        .args(["serve", "--service"])
        .current_dir(&project)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn restarted serve --service");
    guard.track_child(srv2_child);

    let wait_srv2 = Instant::now();
    let mut srv2_desc_opt = None;
    while wait_srv2.elapsed() < Duration::from_secs(15) {
        if let Ok(d) = discover(
            &input,
            &|p| {
                std::fs::read(p).map_err(|_| {
                    super::types::NativeError::new(
                        super::types::codes::OC_SERVICE_NOT_REGISTERED,
                        "missing",
                    )
                })
            },
            &*fact_fn,
        ) {
            if let Some(c2) = process_creation(d.runtime.pid) {
                if d.runtime.pid != srv1_pid || c2 != srv1_creation {
                    guard.track_pid(d.runtime.pid);
                    srv2_desc_opt = Some((d, c2));
                    break;
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    let (srv2_desc, srv2_creation) = srv2_desc_opt.expect("restarted service.json ready");
    assert!(srv2_desc.runtime.pid != srv1_pid || srv2_creation != srv1_creation);

    let (s_gen, r_gen) = post_action(
        &app,
        Some(&w2_id),
        send_payload(
            &format!("act_m4_gen_mismatch_{rand_id:08x}"),
            &session_id,
            &w2_token,
            "GEN_MISMATCH_REJECT",
            "queue",
            vec![],
        ),
        Some(&w2_cap),
        None,
        None,
    )
    .await;
    assert_ne!(s_gen, StatusCode::OK, "old generation must reject: {r_gen}");
    let (_, after_gen_u, _, _) =
        fetch_messages(&http, &srv2_desc.endpoint, &srv2_desc.password, &session_id).await;
    assert_eq!(after_gen_u, after_a10_pos_u);
    println!(
        "M4_A9D_SAME_PORT_RESTART_OK status={s_gen} code={} msg_delta=0",
        r_gen["reasonCode"]
    );
    println!("M4_N4_ACCEPTANCE_ALL_PASSED");
}

// 只跑合成服务、PTY 和回环连接，不启动本机 OpenCode。
#[path = "macos_window_scope_tests.rs"]
mod window_scope_tests;
