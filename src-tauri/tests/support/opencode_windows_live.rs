//! Windows OpenCode 正路径夹具：真实回环服务 + 真实观察者 + 真实 `opencode.exe` 窗口。
//!
//! 只被 `tests/opencode_native_windows.rs` 的 `live` 模块消费（Windows +
//! `opencode-coordinator-tests`）。两个服务 listener 与每扇窗口的 health/current
//! observer 全部驻留在**测试进程**里：
//!
//! * 窗口子进程连接 listener 后，Win32 TCP 表的反向元组就是真实的
//!   「窗口 PID → 测试进程 PID」ESTABLISHED 记录，`windows_target` 的归属核对没有
//!   任何注入旁路；
//! * A 登记文件的 `pid` 是 listener 的属主（测试进程）真实 PID，`process_fact`
//!   用 sysinfo 真实启动时间；
//! * 窗口子进程发布生产契约同形的 `~/.tuvis/opencode-tui/<pid>.json`
//!   （pid + boot + observer port），由调用方选择的真实观察采集入口采集。
//! * `/api/event` 是可控的空 SSE 流：测试推进代数即断开当前连接，生产客户端
//!   重连后拿到新代数并保持打开，用于验证「一侧断流不污染另一侧」。
//!
//! 窗口可执行文件由运行时 `rustc` 编译成 `<temp>/opencode.exe`：生产发现只认
//! 可执行文件 stem = `opencode`，且 B1 窗口必须在真实 argv 里带 `--server <url>`
//! （复制测试二进制会被 libtest 拒绝未知参数，也无法满足 stem 要求）。子进程只做
//! 三件事：连目标 listener、写 self-registration、保持连接存活；不启动 TUI、不读
//! 日常数据。

#![allow(dead_code)]

use std::ffi::OsString;
use std::path::{Path as StdPath, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex as StdMutex, OnceLock};
use std::time::{Duration, Instant};

use axum::extract::{Path, State};
use axum::http::{Method, StatusCode};
use axum::response::IntoResponse as _;
use axum::routing::get;
use axum::{Json, Router};
use base64::Engine as _;
use serde_json::{json, Value};

/// 仓库内真实 OpenAPI 契约夹具（与 macOS 既有回环 peer 同一份）。
const OPENAPI_CONTRACT: &str = include_str!("../fixtures/opencode-native/openapi.contract.json");
/// `/api/info` 自报版本：登记文件与服务两侧必须逐字一致。
pub(super) const SERVICE_VERSION: &str = "2.0.22";
/// 隔离夹具使用不同的认证，串用另一来源的凭据必须失败。
pub(super) const FAKE_EXPLICIT_PASSWORD: &str = "fixture-window-password";
pub(super) const FAKE_REGISTERED_PASSWORD: &str = "service-a-password";

// ============================================================
// 回环服务 A / B：契约 + /api/info + 会话读，带线上请求计数
// ============================================================

struct ServiceState {
    endpoint: String,
    pid: u32,
    auth: String,
    directory: String,
    /// 正式消息页（`/api/session/{id}/message` 的 `data` 数组）。
    ///
    /// 可变：断流重连用例需要在连接断开后追加一条记录，让重连补读能观察到
    /// 「内容确实变了」，而不是只靠心跳空转；正文/工具结果用例也在这里追加
    /// assistant 记录。
    messages: StdMutex<Vec<Value>>,
    /// 待处理表单（`/api/session/{id}/form` 的 `data` 数组）。
    forms: StdMutex<Vec<Value>>,
    /// 待处理审批（`/api/session/{id}/permission` 的 `data` 数组）。
    permissions: StdMutex<Vec<Value>>,
    /// 每轮 `/api/event` 订阅一个代数：`disconnect_event_stream` 递增即让
    /// **当前**连接结束；重连拿到新代数后保持打开。用 watch 而不是广播，
    /// 保证晚到的重连不会被上一轮断开信号误伤。
    events: tokio::sync::watch::Sender<u64>,
    event_connects: AtomicUsize,
    contract: Value,
    requests: AtomicUsize,
    writes: AtomicUsize,
    paths: StdMutex<Vec<String>>,
}

pub(super) struct ServicePeer {
    port: u16,
    endpoint: String,
    state: Arc<ServiceState>,
    task: tokio::task::JoinHandle<()>,
}

impl ServicePeer {
    pub(super) async fn start(tag: &str, directory: &str, message: &str) -> Self {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("bind 回环服务 listener");
        let port = listener.local_addr().expect("回环服务地址").port();
        let endpoint = format!("http://127.0.0.1:{port}");
        let contract: Value =
            serde_json::from_str(OPENAPI_CONTRACT).expect("OpenAPI 契约夹具必须是合法 JSON");
        let state = Arc::new(ServiceState {
            endpoint: endpoint.clone(),
            // 监听器驻留本测试进程：登记文件里的服务 pid 必须与此一致。
            pid: std::process::id(),
            auth: format!(
                "Basic {}",
                base64::engine::general_purpose::STANDARD.encode(format!(
                    "opencode:{}",
                    if tag == "a" {
                        FAKE_REGISTERED_PASSWORD
                    } else {
                        FAKE_EXPLICIT_PASSWORD
                    }
                ))
            ),
            directory: directory.to_string(),
            messages: StdMutex::new(vec![json!({
                "type": "user",
                "id": format!("msg-{tag}-1"),
                "text": message,
                "time": { "created": 1 },
            })]),
            forms: StdMutex::new(Vec::new()),
            permissions: StdMutex::new(Vec::new()),
            events: tokio::sync::watch::channel(0).0,
            event_connects: AtomicUsize::new(0),
            contract,
            requests: AtomicUsize::new(0),
            writes: AtomicUsize::new(0),
            paths: StdMutex::new(Vec::new()),
        });
        let app = service_router(Arc::clone(&state));
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Self {
            port,
            endpoint,
            state,
            task,
        }
    }

    pub(super) fn endpoint(&self) -> &str {
        &self.endpoint
    }

    pub(super) fn port(&self) -> u16 {
        self.port
    }

    /// 收到的 HTTP 请求总数（含 fixture 子进程 keep-alive 连接后续的读）。
    pub(super) fn requests(&self) -> usize {
        self.state.requests.load(Ordering::SeqCst)
    }

    /// 非 GET 请求数——Windows 只读视图的「零业务写」线上事实。
    pub(super) fn writes(&self) -> usize {
        self.state.writes.load(Ordering::SeqCst)
    }

    /// `"METHOD /path"` 记录：用于断言每扇窗口只读自己的服务/会话。
    pub(super) fn paths(&self) -> Vec<String> {
        self.state.paths.lock().unwrap().clone()
    }

    /// 已建立的 `/api/event` SSE 连接数——断流重连的线上事实。
    pub(super) fn event_connects(&self) -> usize {
        self.state.event_connects.load(Ordering::SeqCst)
    }

    /// 结束**当前** `/api/event` 连接（等价于上游事件流断开，listener 仍在）。
    ///
    /// 递增代数而不是发一次性信号：生产客户端会在 1s 后重连，重连拿到新代数后
    /// 保持打开；本次调用不会连带掐断后续连接。
    pub(super) fn disconnect_event_stream(&self) {
        self.state
            .events
            .send_modify(|generation| *generation = generation.wrapping_add(1));
    }

    /// 向正式消息页追加一条用户记录：模拟断流期间会话内容增长，供重连补读。
    pub(super) fn append_user_message(&self, id: &str, text: &str) {
        let mut messages = self.state.messages.lock().unwrap();
        let created = messages.len() as i64 + 1;
        messages.push(json!({
            "type": "user",
            "id": id,
            "text": text,
            "time": { "created": created },
        }));
    }

    /// 追加一条 assistant 记录：模型正文 + 终态工具调用。
    ///
    /// 生产投影会把这条记录拆成三条可见消息：`assistant`（模型正文）、
    /// `tool-call`（工具名/入参）与 `tool-result`（终态 output）。审批与题卡分别
    /// 由 [`Self::add_permission_request`] / [`Self::add_form`] 提供。
    #[allow(clippy::too_many_arguments)]
    pub(super) fn append_assistant_turn(
        &self,
        message_id: &str,
        model_text: &str,
        tool_call_id: &str,
        tool_name: &str,
        tool_input: Value,
        tool_output: &str,
    ) {
        let mut messages = self.state.messages.lock().unwrap();
        let created = messages.len() as i64 + 1;
        messages.push(json!({
            "type": "assistant",
            "id": message_id,
            "time": { "created": created },
            "content": [
                { "type": "text", "text": model_text },
                {
                    "type": "tool",
                    "id": tool_call_id,
                    "name": tool_name,
                    "state": {
                        "status": "completed",
                        "input": tool_input,
                        "output": tool_output,
                    },
                },
            ],
        }));
    }

    /// 追加一条会话级待审批：`/api/session/{id}/permission` 的列表项。
    ///
    /// 生产投影的展示标题 = `action + " " + resources.join(", ")`；归属过滤要求
    /// `sessionID` 与目标会话逐字一致。
    pub(super) fn add_permission_request(
        &self,
        id: &str,
        session_id: &str,
        action: &str,
        resource: &str,
    ) {
        self.state.permissions.lock().unwrap().push(json!({
            "id": id,
            "sessionID": session_id,
            "action": action,
            "resources": [resource],
        }));
    }

    /// 追加一张会话级待答题卡：`/api/session/{id}/form` 的列表项。
    ///
    /// 形状与任务 0 实测一致：列表项只有 `id/sessionID/title/fields`，没有 `state`
    /// （权威状态只在 detail 读里）。
    #[allow(clippy::too_many_arguments)]
    pub(super) fn add_form(
        &self,
        id: &str,
        session_id: &str,
        title: &str,
        field_key: &str,
        field_title: &str,
        option_value: &str,
        option_label: &str,
    ) {
        self.state.forms.lock().unwrap().push(json!({
            "id": id,
            "sessionID": session_id,
            "title": title,
            "fields": [{
                "key": field_key,
                "title": field_title,
                "type": "string",
                "required": true,
                "options": [{
                    "value": option_value,
                    "label": option_label,
                }],
            }],
        }));
    }
}

impl Drop for ServicePeer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn service_router(state: Arc<ServiceState>) -> Router {
    let info_state = Arc::clone(&state);
    let openapi_state = Arc::clone(&state);
    let session_state = Arc::clone(&state);
    let messages_state = Arc::clone(&state);
    let forms_state = Arc::clone(&state);
    let permissions_state = Arc::clone(&state);
    let events_state = Arc::clone(&state);
    let meter = Arc::clone(&state);
    Router::new()
        .route(
            "/openapi.json",
            get(move || {
                let state = Arc::clone(&openapi_state);
                async move { Json(state.contract.clone()) }
            }),
        )
        .route(
            "/api/info",
            get(move || {
                let state = Arc::clone(&info_state);
                async move {
                    Json(json!({
                        "version": SERVICE_VERSION,
                        "pid": state.pid,
                        "urls": [state.endpoint.clone()],
                    }))
                }
            }),
        )
        .route(
            "/api/session/{session_id}",
            get(move |Path(session_id): Path<String>| {
                let state = Arc::clone(&session_state);
                async move {
                    // 目录必须与会话卡 project_path 逐字一致（Windows location 不
                    // 做额外 realpath 归一）；夹具两侧共用同一个 canonical 字符串。
                    Json(json!({
                        "data": {
                            "id": session_id,
                            "location": { "directory": state.directory.clone() },
                        }
                    }))
                }
            }),
        )
        .route(
            "/api/session/{session_id}/message",
            get(move || {
                let state = Arc::clone(&messages_state);
                async move {
                    Json(json!({
                        "data": state.messages.lock().unwrap().clone(),
                        // 文档尾页：`cursor: null` = 无下一页（投影 complete=true）。
                        "cursor": null,
                    }))
                }
            }),
        )
        // 生产 `NativeClient::read_events` 订阅的事件流；连接保持到
        // `disconnect_event_stream` 推进代数（或客户端主动断开）。
        .route(
            "/api/event",
            get(move || {
                let state = Arc::clone(&events_state);
                async move { service_events(state).await }
            }),
        )
        .route(
            "/api/session/{session_id}/form",
            get(move || {
                let state = Arc::clone(&forms_state);
                async move { Json(json!({ "data": state.forms.lock().unwrap().clone() })) }
            }),
        )
        .route(
            "/api/session/{session_id}/permission",
            get(move || {
                let state = Arc::clone(&permissions_state);
                async move { Json(json!({ "data": state.permissions.lock().unwrap().clone() })) }
            }),
        )
        .route("/api/session/{session_id}/inbox", get(empty_data))
        .fallback(not_found)
        // 计数层先于路由执行：即使错误方法/未知路径也记入非 GET 计数。
        .layer(axum::middleware::from_fn(
            move |request: axum::extract::Request, next: axum::middleware::Next| {
                let meter = Arc::clone(&meter);
                async move {
                    meter.requests.fetch_add(1, Ordering::SeqCst);
                    if request.method() != &Method::GET {
                        meter.writes.fetch_add(1, Ordering::SeqCst);
                    }
                    meter.paths.lock().unwrap().push(format!(
                        "{} {}",
                        request.method(),
                        request.uri().path()
                    ));
                    if request
                        .headers()
                        .get(axum::http::header::AUTHORIZATION)
                        .and_then(|value| value.to_str().ok())
                        != Some(meter.auth.as_str())
                    {
                        return StatusCode::UNAUTHORIZED.into_response();
                    }
                    next.run(request).await
                }
            },
        ))
}

async fn empty_data() -> Json<Value> {
    Json(json!({ "data": [] }))
}

/// 最小 `/api/event`：登录成功后保持一条打开的空 SSE 流。
///
/// 生产读取层在**建连成功**后即发一次「代际变化」信号并补读，所以夹具无需伪造
/// 业务事件；这里只提供「连接存在 / 连接被断开」两个事实。帧内容一律为空，
/// 真正的正文由 `/api/session/{id}/message` 补读。
async fn service_events(state: Arc<ServiceState>) -> axum::response::Response {
    // 先订阅再公开连接计数：测试看到 event_connects 增加后立刻调用
    // disconnect_event_stream；若先计数后 subscribe，推进代数可能落在两者之间，
    // 本次断开被新订阅漏掉（后续 wait_event_upstream 会假挂）。
    let mut generation = state.events.subscribe();
    state.event_connects.fetch_add(1, Ordering::SeqCst);
    // 保持连接直到代数推进；断开时先发一个空事件（无 `event:`/`data:` 行，
    // 客户端帧解析不计为业务事件）再结束流。
    let stream = futures::stream::once(async move {
        let _ = generation.changed().await;
        Ok::<_, std::convert::Infallible>(axum::response::sse::Event::default())
    });
    axum::response::sse::Sse::new(stream)
        .keep_alive(axum::response::sse::KeepAlive::default())
        .into_response()
}

async fn not_found() -> (StatusCode, Json<Value>) {
    (
        StatusCode::NOT_FOUND,
        Json(json!({ "error": "fixture route not found" })),
    )
}

// ============================================================
// 观察者：与 TUI 插件自述登记同形的 /health + /current
// ============================================================

struct ObserverState {
    pid: AtomicU32,
    boot: String,
    session_id: String,
    directory: String,
    health_reads: AtomicUsize,
    current_reads: AtomicUsize,
}

pub(super) struct Observer {
    port: u16,
    state: Arc<ObserverState>,
    task: tokio::task::JoinHandle<()>,
}

impl Observer {
    pub(super) async fn start(boot: &str, session_id: &str, directory: &str) -> Self {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("bind observer listener");
        let port = listener.local_addr().expect("observer 地址").port();
        let state = Arc::new(ObserverState {
            // 子进程 pid 在 spawn 之后才知道；采集一定发生在 set_pid 之后。
            pid: AtomicU32::new(0),
            boot: boot.to_string(),
            session_id: session_id.to_string(),
            directory: directory.to_string(),
            health_reads: AtomicUsize::new(0),
            current_reads: AtomicUsize::new(0),
        });
        let app = Router::new()
            .route("/health", get(observer_health))
            .route("/current", get(observer_current))
            .with_state(Arc::clone(&state));
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Self { port, state, task }
    }

    pub(super) fn set_pid(&self, pid: u32) {
        self.state.pid.store(pid, Ordering::SeqCst);
    }

    pub(super) fn port(&self) -> u16 {
        self.port
    }

    pub(super) fn health_reads(&self) -> usize {
        self.state.health_reads.load(Ordering::SeqCst)
    }

    pub(super) fn current_reads(&self) -> usize {
        self.state.current_reads.load(Ordering::SeqCst)
    }
}

impl Drop for Observer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn observer_health(State(state): State<Arc<ObserverState>>) -> Json<Value> {
    state.health_reads.fetch_add(1, Ordering::SeqCst);
    Json(json!({
        "pid": state.pid.load(Ordering::SeqCst),
        "boot": state.boot.clone(),
        "ok": true,
    }))
}

async fn observer_current(State(state): State<Arc<ObserverState>>) -> Json<Value> {
    state.current_reads.fetch_add(1, Ordering::SeqCst);
    Json(json!({
        "pid": state.pid.load(Ordering::SeqCst),
        "boot": state.boot.clone(),
        "route": {
            "type": "session",
            "sessionID": state.session_id.clone(),
            "directory": state.directory.clone(),
        },
    }))
}

// ============================================================
// 窗口子进程：<temp>/opencode.exe + self-registration
// ============================================================

/// 窗口目标形态：普通 A（只有登记）或 B1（真实 argv `--server` + 假凭据环境）。
pub(super) enum ServiceTarget {
    Ordinary {
        endpoint: String,
    },
    Explicit {
        endpoint: String,
        session_id: String,
    },
}

pub(super) struct WindowProcess {
    child: Child,
    pid: u32,
    boot: String,
    observer: Observer,
    argv: Vec<String>,
    on_exit: Option<Box<dyn FnOnce() + Send>>,
}

impl WindowProcess {
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn spawn(
        exe: &StdPath,
        home: &StdPath,
        boot: &str,
        session_id: &str,
        directory: &str,
        target: ServiceTarget,
    ) -> Self {
        Self::spawn_with_reconnect(exe, home, boot, session_id, directory, target, false).await
    }

    /// 同端口 listener 换代夹具：连接被对端关闭后按同一 argv 端点有界重连，
    /// 用于验证新 listener 进程接管后窗口仍保持真实 ESTABLISHED 连接。
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn spawn_reconnecting(
        exe: &StdPath,
        home: &StdPath,
        boot: &str,
        session_id: &str,
        directory: &str,
        target: ServiceTarget,
    ) -> Self {
        Self::spawn_with_reconnect(exe, home, boot, session_id, directory, target, true).await
    }

    #[allow(clippy::too_many_arguments)]
    async fn spawn_with_reconnect(
        exe: &StdPath,
        home: &StdPath,
        boot: &str,
        session_id: &str,
        directory: &str,
        target: ServiceTarget,
        reconnect: bool,
    ) -> Self {
        let observer = Observer::start(boot, session_id, directory).await;
        let mut command = Command::new(exe);
        command
            .arg("--tuvis-observer-port")
            .arg(observer.port().to_string())
            .arg("--tuvis-boot")
            .arg(boot)
            .arg("--tuvis-home")
            .arg(home)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if reconnect {
            command.arg("--tuvis-reconnect");
        }
        match target {
            ServiceTarget::Ordinary { endpoint } => {
                // 普通 A：只有登记端点，argv 不含 --server（生产判定 = 登记来源）。
                command.arg("--tuvis-connect").arg(endpoint);
            }
            ServiceTarget::Explicit {
                endpoint,
                session_id,
            } => {
                // B1：真实 --server argv + 客户端 OPENCODE_PASSWORD 环境。
                command
                    .arg("--server")
                    .arg(endpoint)
                    .arg("--session")
                    .arg(session_id)
                    .env("OPENCODE_PASSWORD", FAKE_EXPLICIT_PASSWORD);
            }
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt as _;
            // CREATE_NO_WINDOW：测试夹具不弹控制台窗口，不影响进程事实读取。
            command.creation_flags(0x0800_0000);
        }
        let argv = std::iter::once(command.get_program())
            .chain(command.get_args())
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        let child = command.spawn().expect("启动 opencode.exe fixture 子进程");
        let pid = child.id();
        observer.set_pid(pid);
        Self {
            child,
            pid,
            boot: boot.to_string(),
            observer,
            argv,
            on_exit: None,
        }
    }

    pub(super) fn argv(&self) -> &[String] {
        &self.argv
    }

    pub(super) fn on_exit(&mut self, callback: impl FnOnce() + Send + 'static) {
        assert!(self.on_exit.is_none());
        self.on_exit = Some(Box::new(callback));
    }

    pub(super) fn pid(&self) -> u32 {
        self.pid
    }

    /// 显式结束隔离子进程，构造服务离线后的本地控制场景。
    pub(super) fn kill(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(callback) = self.on_exit.take() {
            callback();
        }
    }

    pub(super) fn observer(&self) -> &Observer {
        &self.observer
    }

    /// 等子进程发布生产契约同形的 self-registration。
    ///
    /// 子进程先完成到服务 listener 的 TCP connect，再原子发布登记文件；因此文件
    /// 可读 = 窗口侧 ESTABLISHED 连接已存在。
    pub(super) async fn wait_registration(&self, home: &StdPath) {
        let path = home
            .join(".tuvis")
            .join("opencode-tui")
            .join(format!("{}.json", self.pid));
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Ok(bytes) = std::fs::read(&path) {
                if let Ok(value) = serde_json::from_slice::<Value>(&bytes) {
                    let matches = value.get("pid").and_then(Value::as_u64)
                        == Some(u64::from(self.pid))
                        && value.get("boot").and_then(Value::as_str) == Some(self.boot.as_str())
                        && value.get("port").and_then(Value::as_u64)
                            == Some(u64::from(self.observer.port()));
                    if matches {
                        return;
                    }
                }
            }
            if Instant::now() >= deadline {
                panic!(
                    "fixture 窗口 {} 未在 10s 内发布 self-registration：{}",
                    self.pid,
                    path.display()
                );
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }
}

impl Drop for WindowProcess {
    fn drop(&mut self) {
        self.kill();
    }
}

// ============================================================
// 运行时 rustc：最小 opencode.exe
// ============================================================

/// 运行时 `rustc` 编译 std-only fixture 源码；tempdir 泄漏保活（全测试二进制共享）。
///
/// 只用于测试夹具；`stem` 决定源码/产物文件名（窗口 fixture 必须保持 `opencode.exe`，
/// 生产发现只认该可执行文件 stem）。
pub(super) fn compile_fixture(source_text: &str, stem: &str) -> PathBuf {
    let temp = tempfile::tempdir().expect("创建 fixture 编译 tempdir");
    let directory = temp.path().to_path_buf();
    std::mem::forget(temp);
    let source = directory.join(format!("{stem}.rs"));
    std::fs::write(&source, source_text).expect("写入 fixture 源码");
    let exe = directory.join(format!("{stem}.exe"));
    let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| OsString::from("rustc"));
    let output = Command::new(&rustc)
        .arg("--edition")
        .arg("2021")
        .arg("-C")
        .arg("opt-level=1")
        .arg("-C")
        .arg("debuginfo=0")
        .arg("-o")
        .arg(&exe)
        .arg(&source)
        .output()
        .unwrap_or_else(|error| {
            panic!("无法执行 rustc（{:?}）编译 Windows fixture：{error}", rustc)
        });
    if !output.status.success() {
        panic!(
            "rustc 编译 Windows fixture 失败：\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
    }
    assert!(exe.is_file(), "rustc 未产出 {}", exe.display());
    exe
}

/// 编译一次、全测试二进制共享的 `opencode.exe`（泄漏 tempdir 保活）。
pub(super) fn fixture_executable() -> &'static StdPath {
    static EXE: OnceLock<PathBuf> = OnceLock::new();
    EXE.get_or_init(|| compile_fixture(FIXTURE_SOURCE, "opencode"))
        .as_path()
}

/// 最小 `opencode.exe`：连 listener → 写 self-registration → 保持进程与连接存活。
const FIXTURE_SOURCE: &str = r#"
use std::ffi::{OsStr, OsString};
use std::io::Read;
use std::net::TcpStream;
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

fn value(args: &[OsString], name: &str) -> Option<OsString> {
    let mut index = 1;
    while index < args.len() {
        if args[index].as_os_str() == OsStr::new(name) {
            return args.get(index + 1).cloned();
        }
        if let Some(text) = args[index].to_str() {
            if let Some(rest) = text.strip_prefix(name).and_then(|rest| rest.strip_prefix('=')) {
                return Some(OsString::from(rest));
            }
        }
        index += 1;
    }
    None
}

fn value_string(args: &[OsString], name: &str) -> Option<String> {
    value(args, name).map(|value| value.to_string_lossy().into_owned())
}

fn has_flag(args: &[OsString], name: &str) -> bool {
    args.iter().any(|arg| arg.as_os_str() == OsStr::new(name))
}

fn connect_loop(authority: &str) -> TcpStream {
    loop {
        match TcpStream::connect(authority) {
            Ok(stream) => return stream,
            Err(_) => std::thread::sleep(Duration::from_millis(25)),
        }
    }
}

fn is_timeout(error: &std::io::Error) -> bool {
    matches!(
        error.kind(),
        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
    )
}

fn main() {
    let args: Vec<OsString> = std::env::args_os().collect();
    let reconnect = has_flag(&args, "--tuvis-reconnect");
    let reconnect_trigger = PathBuf::from(value(&args, "--tuvis-home").expect("fixture: --tuvis-home"))
        .join(".tuvis")
        .join("reconnect-now");
    let observer_port: u16 = value_string(&args, "--tuvis-observer-port")
        .expect("fixture: --tuvis-observer-port")
        .parse()
        .expect("fixture: observer port");
    let boot = value_string(&args, "--tuvis-boot").expect("fixture: --tuvis-boot");
    let home = PathBuf::from(value(&args, "--tuvis-home").expect("fixture: --tuvis-home"));
    let target = value_string(&args, "--server")
        .or_else(|| value_string(&args, "--tuvis-connect"))
        .expect("fixture: --server or --tuvis-connect");
    let endpoint = target.trim_end_matches('/');
    let authority = endpoint.strip_prefix("http://").unwrap_or(endpoint);

    // 先建立真实 ESTABLISHED 连接；失败时给 listener 一点启动时间。
    let mut connected = None;
    for _ in 0..400 {
        match TcpStream::connect(authority) {
            Ok(stream) => {
                connected = Some(stream);
                break;
            }
            Err(_) => std::thread::sleep(Duration::from_millis(25)),
        }
    }
    let mut stream = connected.expect("fixture: connect service endpoint");

    // 生产契约：~/.tuvis/opencode-tui/<pid>.json { pid, boot, port, at }。
    let directory = home.join(".tuvis").join("opencode-tui");
    std::fs::create_dir_all(&directory).expect("fixture: create registration dir");
    let pid = std::process::id();
    let at = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis())
        .unwrap_or(0);
    let body = format!(
        "{{\"pid\":{pid},\"boot\":\"{boot}\",\"port\":{observer_port},\"at\":{at}}}"
    );
    let path = directory.join(format!("{pid}.json"));
    let temporary = directory.join(format!("{pid}.json.tmp"));
    std::fs::write(&temporary, body).expect("fixture: write registration");
    std::fs::rename(&temporary, &path).expect("fixture: publish registration");

    // 保持连接与进程存活；同端口 listener 换代用例可按同一 argv 端点重连。
    // 旧 listener 若仍由 accept 任务持有，窗口读不会得到 EOF；测试写
    // `<home>/.tuvis/reconnect-now` 触发显式关闭旧连接后重连（不产生 HTTP）。
    let mut buffer = [0u8; 64];
    if reconnect {
        let _ = stream.set_read_timeout(Some(Duration::from_millis(50)));
    }
    loop {
        match stream.read(&mut buffer) {
            Err(error) if reconnect && is_timeout(&error) => {
                if reconnect_trigger.exists() {
                    let _ = std::fs::remove_file(&reconnect_trigger);
                    let _ = stream.shutdown(std::net::Shutdown::Both);
                    stream = connect_loop(authority);
                    let _ = stream.set_read_timeout(Some(Duration::from_millis(50)));
                }
            }
            Ok(0) | Err(_) if reconnect => {
                let _ = stream.shutdown(std::net::Shutdown::Both);
                stream = connect_loop(authority);
                let _ = stream.set_read_timeout(Some(Duration::from_millis(50)));
            }
            Ok(0) | Err(_) => std::thread::sleep(Duration::from_millis(500)),
            Ok(_) => {}
        }
    }
}
"#;
